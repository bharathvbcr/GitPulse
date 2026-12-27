// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commands and skills a repository keeps for Claude Code, and the ones in
//! the home folder when the person asked for them, for the composer's `/` menu
//! before an agent has said what it offers.
//!
//! Read straight from `.claude/skills/<name>/SKILL.md` and
//! `.claude/commands/**/*.md`; nothing is run. The files are the repository's,
//! so nothing in them is trusted: a path that leads out of the repository is
//! skipped, names keep to letters, digits and `-_.:`, descriptions lose
//! control and invisible characters, and every count and size is bounded.

use crate::fs_entry::read_bounded_nofollow;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The most of one file read; a longer one is listed without a description.
const MAX_FILE_BYTES: usize = 64 * 1024;
/// The most commands and skills listed.
const MAX_LISTED: usize = 200;
/// The most directory entries looked at in one listing, over every directory:
/// links inside the repository can lead to the same large one again and again.
const MAX_ENTRIES: usize = 4_000;
/// How many directories below `.claude/commands` are read.
const MAX_DEPTH: usize = 3;
/// The longest name, and the longest description, in characters.
const MAX_NAME_CHARS: usize = 80;
const MAX_DESCRIPTION_CHARS: usize = 200;

/// One command or skill, as the menu shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaviProjectCommand {
    /// What is typed after the slash.
    pub name: String,
    /// The file's own words; empty when it has none.
    pub description: String,
    pub skill: bool,
    /// Where it is kept: `"repo"` or `"user"`.
    pub source: String,
}

/// The home folder, whose `.claude` holds a person's own commands and skills.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// What `root` keeps, and `home` when one is given, skills first, each name
/// once.
///
/// Only the folders Claude Code runs these from under these names. It runs a
/// skill before a command of the same name, and a person's own before the
/// repository's, so that one's description is the one shown.
pub(crate) fn list(root: &Path, home: Option<&Path>) -> Vec<MaviProjectCommand> {
    let mut found = home.map(|home| kept_in(home, "user")).unwrap_or_default();
    found.extend(kept_in(root, "repo"));
    found.sort_by_key(|entry| !entry.skill);
    let mut seen = HashSet::new();
    found.retain(|entry| seen.insert(entry.name.clone()));
    found
}

/// The skills and commands under `root`'s `.claude`, with bounds of its own,
/// so that a full folder in one place never hides another's.
fn kept_in(root: &Path, source: &str) -> Vec<MaviProjectCommand> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let Ok(root) = std::fs::canonicalize(root) else {
        return found;
    };
    let claude = root.join(".claude");
    let mut left = MAX_ENTRIES;
    for (name, dir) in entries(&root, &claude.join("skills"), &mut left) {
        let Some(file) = inside(&root, &dir.join("SKILL.md")) else {
            continue;
        };
        add(&mut found, &mut seen, name, &file, true, source);
    }
    commands_in(
        &root,
        &claude.join("commands"),
        "",
        MAX_DEPTH,
        source,
        &mut left,
        &mut found,
        &mut seen,
    );
    found
}

#[allow(clippy::too_many_arguments)]
fn commands_in(
    root: &Path,
    dir: &Path,
    prefix: &str,
    depth: usize,
    source: &str,
    left: &mut usize,
    found: &mut Vec<MaviProjectCommand>,
    seen: &mut HashSet<String>,
) {
    for (entry, path) in entries(root, dir, left) {
        if found.len() >= MAX_LISTED {
            return;
        }
        if path.is_dir() {
            if depth > 0 {
                commands_in(
                    root,
                    &path,
                    &format!("{prefix}{entry}:"),
                    depth - 1,
                    source,
                    left,
                    found,
                    seen,
                );
            }
        } else if let Some(stem) = entry.strip_suffix(".md") {
            add(found, seen, format!("{prefix}{stem}"), &path, false, source);
        }
    }
}

fn add(
    found: &mut Vec<MaviProjectCommand>,
    seen: &mut HashSet<String>,
    name: String,
    file: &Path,
    skill: bool,
    source: &str,
) {
    if found.len() >= MAX_LISTED || !valid_name(&name) || !file.is_file() {
        return;
    }
    let text = read_bounded_nofollow(file, MAX_FILE_BYTES)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let about = about(&text);
    if about.hidden || !seen.insert(name.clone()) {
        return;
    }
    found.push(MaviProjectCommand {
        name,
        description: about.description,
        skill,
        source: source.to_owned(),
    });
}

/// `path` with its links resolved, unless that leads out of `root`.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path)
        .ok()
        .filter(|real| real.starts_with(root))
}

/// A directory's entries by name, in order, each resolved and inside `root`.
/// What is looked at comes off `left`.
fn entries(root: &Path, dir: &Path, left: &mut usize) -> Vec<(String, PathBuf)> {
    if *left == 0 {
        return Vec::new();
    }
    let Some(dir) = inside(root, dir) else {
        return Vec::new();
    };
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = read
        .take(*left)
        .inspect(|_| *left -= 1)
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name, inside(root, &entry.path())?))
        })
        .collect();
    out.sort();
    out
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().count() <= MAX_NAME_CHARS
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

#[derive(Default)]
struct About {
    description: String,
    /// `user-invocable: false`: Claude Code leaves it out of its own menu.
    hidden: bool,
}

/// The front matter's `description`, or the first line of the text.
fn about(text: &str) -> About {
    let text = text.trim_start_matches('\u{feff}');
    let mut out = About::default();
    let mut body = text;
    if let Some((block, rest)) = front_matter(text) {
        body = rest;
        out.hidden = field(block, "user-invocable").eq_ignore_ascii_case("false");
        out.description = shown(&field(block, "description"));
    }
    if out.description.is_empty() {
        let first = body.lines().map(str::trim).find(|line| !line.is_empty());
        out.description = shown(first.unwrap_or_default().trim_start_matches('#'));
    }
    out
}

/// The block between the opening `---` line and the next one, and what follows.
fn front_matter(text: &str) -> Option<(&str, &str)> {
    let (first, rest) = text.split_once('\n')?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..at], &rest[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

/// A top-level scalar, with the indented lines that continue it; empty when
/// the block has none.
fn field(block: &str, key: &str) -> String {
    let mut lines = block.lines();
    let Some(value) = lines.by_ref().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name == key).then(|| value.trim())
    }) else {
        return String::new();
    };
    // `|` and `>` (with `-`, `+` or an indent) say only how the lines join.
    let folded = value.starts_with(['|', '>']);
    let mut out = if folded {
        String::new()
    } else {
        value.to_owned()
    };
    for line in lines.take_while(|line| line.trim().is_empty() || line.starts_with([' ', '\t'])) {
        out.push(' ');
        out.push_str(line.trim());
    }
    let out = out.trim();
    let quoted = |quote: char| {
        out.strip_prefix(quote)
            .and_then(|inner| inner.strip_suffix(quote))
    };
    if folded {
        out.to_owned()
    } else if let Some(inner) = quoted('"') {
        inner.replace("\\\"", "\"")
    } else if let Some(inner) = quoted('\'') {
        inner.replace("''", "'")
    } else {
        out.to_owned()
    }
}

/// `text` on one line, without control, reordering or invisible characters.
fn shown(text: &str) -> String {
    let plain: String = text
        .chars()
        .map(|c| {
            let hides = c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
            if hides {
                ' '
            } else {
                c
            }
        })
        .collect();
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn names(root: &Path) -> Vec<String> {
        list(root, None).into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn lists_skills_then_commands_with_their_descriptions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(list(root, None).is_empty(), "a repository with no .claude");
        write(
            root,
            ".claude/skills/deploy/SKILL.md",
            "---\nname: Deploy it\ndescription: \"Ship to \\\"staging\\\"\"\n---\nbody\n",
        );
        write(
            root,
            ".claude/skills/background/SKILL.md",
            "---\ndescription: Known only to the agent\nuser-invocable: false\n---\n",
        );
        write(root, ".claude/skills/empty/notes.txt", "no SKILL.md here");
        write(
            root,
            ".claude/commands/ops/rollback.md",
            "---\r\ndescription: >-\r\n  Roll back\r\n  the release\r\nmodel: opus\r\n---\r\nGo.\r\n",
        );
        write(
            root,
            ".claude/commands/plain.md",
            "\n# Check the tree\nmore\n",
        );
        write(root, ".claude/commands/deploy.md", "the skill wins\n");
        write(root, ".claude/commands/readme.txt", "not a command");
        write(root, ".claude/commands/two words.md", "not a name");
        assert_eq!(
            list(root, None),
            [
                MaviProjectCommand {
                    name: "deploy".into(),
                    description: "Ship to \"staging\"".into(),
                    skill: true,
                    source: "repo".into(),
                },
                MaviProjectCommand {
                    name: "ops:rollback".into(),
                    description: "Roll back the release".into(),
                    skill: false,
                    source: "repo".into(),
                },
                MaviProjectCommand {
                    name: "plain".into(),
                    description: "Check the tree".into(),
                    skill: false,
                    source: "repo".into(),
                },
            ]
        );
    }

    #[test]
    fn descriptions_are_one_bounded_line_of_visible_text() {
        assert_eq!(
            about("---\ndescription: a\u{202e}b\u{200b}\tc\u{1b}[31m\n---\n").description,
            "a b c [31m"
        );
        let long = about(&"x".repeat(5_000)).description;
        assert_eq!(long.chars().count(), MAX_DESCRIPTION_CHARS + 1);
        assert!(long.ends_with('…'));
        // An unclosed block is not front matter, and quotes need a partner.
        assert_eq!(about("---\ndescription: x\n").description, "---");
        assert_eq!(field("description: \"", "description"), "\"");
        assert_eq!(field("description: it''s", "description"), "it''s");
        assert_eq!(field("description: 'it''s'", "description"), "it's");
        assert_eq!(field("other: 1", "description"), "");
    }

    #[test]
    fn a_file_too_large_to_read_is_listed_without_a_description() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_FILE_BYTES + 1);
        write(dir.path(), ".claude/commands/big.md", &big);
        let found = list(dir.path(), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "big");
        assert_eq!(found[0].description, "");
    }

    #[test]
    fn how_many_and_how_deep_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".claude/commands/a/b/c/in.md", "in");
        write(dir.path(), ".claude/commands/a/b/c/d/out.md", "out");
        assert_eq!(names(dir.path()), ["a:b:c:in"]);
        for n in 0..MAX_LISTED + 5 {
            write(dir.path(), &format!(".claude/commands/z{n}.md"), "z");
        }
        assert_eq!(names(dir.path()).len(), MAX_LISTED);
    }

    #[test]
    fn entries_looked_at_are_bounded_over_every_directory() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            write(dir.path(), &format!("a/{n}.txt"), "");
            write(dir.path(), &format!("b/{n}.txt"), "");
        }
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let mut left = 7;
        assert_eq!(entries(&root, &root.join("a"), &mut left).len(), 5);
        assert_eq!(entries(&root, &root.join("b"), &mut left).len(), 2);
        assert_eq!(left, 0);
        assert!(entries(&root, &root.join("a"), &mut left).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_back_into_the_repository_end() {
        let dir = tempfile::tempdir().unwrap();
        let commands = dir.path().join(".claude/commands");
        std::fs::create_dir_all(&commands).unwrap();
        // Followed to the full depth, 40 links to their own directory are 40^4 entries.
        for n in 0..40 {
            std::os::unix::fs::symlink(".", commands.join(format!("l{n}"))).unwrap();
        }
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let mut left = MAX_ENTRIES;
        commands_in(
            &root,
            &commands,
            "",
            MAX_DEPTH,
            "repo",
            &mut left,
            &mut Vec::new(),
            &mut HashSet::new(),
        );
        assert_eq!(left, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_only_inside_the_repository() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.md", "outside");
        write(outside.path(), "stray/SKILL.md", "outside");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".agents/skills/shared/SKILL.md",
            "Kept beside other agents",
        );
        std::fs::create_dir_all(root.join(".claude/commands")).unwrap();
        symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
        symlink(
            outside.path().join("stray"),
            root.join(".agents/skills/stray"),
        )
        .unwrap();
        symlink(
            outside.path().join("secret.md"),
            root.join(".claude/commands/secret.md"),
        )
        .unwrap();
        assert_eq!(names(root), ["shared"]);
    }

    #[test]
    fn the_home_folder_is_listed_only_when_it_is_given_and_its_own_come_first() {
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let (repo, home) = (repo.path(), home.path());
        write(
            repo,
            ".claude/skills/shared/SKILL.md",
            "From the repository",
        );
        write(
            repo,
            ".claude/skills/repo-only/SKILL.md",
            "Repository skill",
        );
        write(repo, ".claude/commands/ship.md", "Repository command");
        write(home, ".claude/skills/shared/SKILL.md", "From home");
        write(
            home,
            ".claude/commands/repo-only.md",
            "A command under a skill's name",
        );
        write(home, ".claude/commands/mine.md", "Home command");
        // Claude Code does not run these under these names.
        write(
            repo,
            ".agents/skills/other-agent/SKILL.md",
            "Another agent's",
        );
        write(home, ".claude/plugins/p/skills/bare/SKILL.md", "A plugin's");

        assert_eq!(names(repo), ["repo-only", "shared", "ship"]);
        let found = list(repo, Some(home));
        let shown: Vec<_> = found
            .iter()
            .map(|c| (&*c.name, &*c.description, &*c.source, c.skill))
            .collect();
        assert_eq!(
            shown,
            [
                ("shared", "From home", "user", true),
                ("repo-only", "Repository skill", "repo", true),
                ("mine", "Home command", "user", false),
                ("ship", "Repository command", "repo", false),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_home_link_that_leads_out_of_home_is_skipped() {
        use std::os::unix::fs::symlink;
        let repo_dir = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "escape/SKILL.md", "escaped");
        std::fs::create_dir_all(home_dir.path().join(".claude/skills")).unwrap();
        symlink(
            outside.path().join("escape"),
            home_dir.path().join(".claude/skills/escape"),
        )
        .unwrap();
        assert!(list(repo_dir.path(), Some(home_dir.path())).is_empty());
    }
}
