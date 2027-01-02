// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of the file tree. Ported from `src/lib/files/fileTree.ts`.
//!
//! `waylode_explorer::tree` keeps its own filter and one selected row. This
//! panel filters with [`super::file_query`] and a status, sorts four ways and
//! selects many rows, so it lays out its own rows from the paths left.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use waylode_explorer::tree::is_valid_relative_path;

use crate::wire::FileStatus;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub is_dir: bool,
    pub path: String,
    pub depth: usize,
}

impl FileRow {
    pub fn name(&self) -> &str {
        name_of(&self.path)
    }
}

pub fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The folder a path is in, `""` at the top.
pub fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Names as a person orders them: case aside, and `f2` before `f10`.
/// Punctuation comes before digits, digits before letters.
pub fn compare_names(a: &str, b: &str) -> Ordering {
    let rank = |ch: char| match ch {
        _ if ch.is_ascii_digit() => 1,
        _ if ch.is_alphanumeric() => 2,
        _ => 0,
    };
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
            let (i, j) = (digits(a), digits(b));
            let (m, n) = (
                a[..i].trim_start_matches('0'),
                b[..j].trim_start_matches('0'),
            );
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[i..], &b[j..]);
            continue;
        }
        let order = rank(x)
            .cmp(&rank(y))
            .then_with(|| x.to_lowercase().cmp(y.to_lowercase()));
        if order != Ordering::Equal {
            return order;
        }
        (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
    }
}

#[derive(Default)]
struct Folder {
    dirs: HashMap<String, Folder>,
    files: HashSet<String>,
}

/// Folders and files of `paths`, each level in one order. What is not a path
/// inside the root has no row.
pub fn tree_rows<S: AsRef<str>>(paths: &[S], is_closed: impl Fn(&str) -> bool) -> Vec<FileRow> {
    let mut root = Folder::default();
    for raw in paths {
        let path = raw.as_ref().replace('\\', "/");
        if !is_valid_relative_path(&path) {
            continue;
        }
        let mut at = &mut root;
        let mut segments = path.split('/').peekable();
        while let Some(segment) = segments.next() {
            if segments.peek().is_some() {
                at = at.dirs.entry(segment.to_string()).or_default();
            } else {
                at.files.insert(segment.to_string());
            }
        }
    }
    let mut rows = Vec::new();
    lay_out(&root, "", 0, &is_closed, &mut rows);
    rows
}

fn lay_out(
    folder: &Folder,
    prefix: &str,
    depth: usize,
    is_closed: &impl Fn(&str) -> bool,
    rows: &mut Vec<FileRow>,
) {
    // A folder wins over a file of the same name.
    let files = folder
        .files
        .iter()
        .filter(|it| !folder.dirs.contains_key(*it));
    let mut children: Vec<(&String, Option<&Folder>)> = folder
        .dirs
        .iter()
        .map(|(name, dir)| (name, Some(dir)))
        .chain(files.map(|name| (name, None)))
        .collect();
    children.sort_by(|(a, x), (b, y)| {
        compare_names(a, b)
            .then(x.is_none().cmp(&y.is_none()))
            .then_with(|| a.cmp(b))
    });
    for (name, dir) in children {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let inside = dir.filter(|_| !is_closed(&path));
        rows.push(FileRow {
            is_dir: dir.is_some(),
            path: path.clone(),
            depth,
        });
        if let Some(inside) = inside {
            lay_out(inside, &path, depth + 1, is_closed, rows);
        }
    }
}

/// Every folder above a path, outermost first.
pub fn ancestors_of(path: &str) -> Vec<&str> {
    let bytes = path.as_bytes();
    let drive = bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if path.starts_with('/') || drive {
        return Vec::new();
    }
    path.match_indices('/').map(|(at, _)| &path[..at]).collect()
}

pub fn parent_row(rows: &[FileRow], index: usize) -> Option<usize> {
    let parent = parent_of(&rows.get(index)?.path);
    if parent.is_empty() {
        return None;
    }
    rows.iter().position(|it| it.is_dir && it.path == parent)
}

/// The place of a file on disk; `None` for a path that would leave the root.
pub fn join_path(root: &str, relative: &str) -> Option<String> {
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    (!root.trim().is_empty() && is_valid_relative_path(relative))
        .then(|| format!("{root}/{}", relative.replace('\\', "/")))
}

/// The paths from the anchor to the target, or the target alone.
pub fn range_of(rows: &[FileRow], anchor: Option<&str>, target: usize) -> Vec<String> {
    let anchor = anchor.and_then(|it| rows.iter().position(|row| row.path == it));
    let anchor = anchor.unwrap_or(target);
    rows[anchor.min(target)..=anchor.max(target)]
        .iter()
        .map(|row| row.path.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileSort {
    #[default]
    NameUp,
    NameDown,
    Status,
    Changes,
}

impl FileSort {
    pub const ALL: [Self; 4] = [Self::NameUp, Self::NameDown, Self::Status, Self::Changes];

    pub fn label(self) -> &'static str {
        match self {
            Self::NameUp => "Name, A to Z",
            Self::NameDown => "Name, Z to A",
            Self::Status => "Git status",
            Self::Changes => "Lines changed",
        }
    }
}

/// Rows in the chosen order. Any order but the first is a flat list of files,
/// because folders have no status or size of their own to sort by.
pub fn sorted_rows(
    paths: &[String],
    statuses: &HashMap<String, FileStatus>,
    sort: FileSort,
    is_closed: impl Fn(&str) -> bool,
) -> Vec<FileRow> {
    if sort == FileSort::NameUp {
        return tree_rows(paths, is_closed);
    }
    let mut files: Vec<&String> = paths
        .iter()
        .filter(|it| is_valid_relative_path(it))
        .collect();
    let changed = |path: &str| {
        let status = statuses.get(path);
        status.map_or(0, |it| it.additions + it.deletions)
    };
    // Unchanged files go last.
    let code = |path: &str| {
        statuses
            .get(path)
            .map_or("zz", |it| it.status_code.as_str())
    };
    files.sort_by(|a, b| {
        let by_name = || compare_names(a, b).then_with(|| a.cmp(b));
        match sort {
            FileSort::NameDown => by_name().reverse(),
            FileSort::Status => compare_names(code(a), code(b)).then_with(by_name),
            _ => changed(b).cmp(&changed(a)).then_with(by_name),
        }
    });
    files
        .into_iter()
        .map(|path| FileRow {
            is_dir: false,
            path: path.clone(),
            depth: 0,
        })
        .collect()
}

/// The most common extensions of a list, for the type chips.
pub fn extensions(paths: &[String], least: usize, most: usize) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for path in paths {
        if let Some((stem, ext)) = name_of(path).rsplit_once('.') {
            if !stem.is_empty() && !ext.is_empty() {
                *counts.entry(ext.to_lowercase()).or_default() += 1;
            }
        }
    }
    let mut out: Vec<_> = counts.into_iter().filter(|(_, n)| *n >= least).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.truncate(most);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(rows: &[FileRow]) -> Vec<&str> {
        rows.iter().map(|it| it.path.as_str()).collect()
    }

    #[test]
    fn one_order_for_each_level_folders_and_files_together() {
        let rows = tree_rows(&["docs/guide.md", "docs/api.md", "a.txt"], |_| false);
        assert_eq!(
            paths(&rows),
            ["a.txt", "docs", "docs/api.md", "docs/guide.md"]
        );
        let rows = tree_rows(&["m/alpha/x.txt", "beta.txt", "m/zeta.txt"], |_| false);
        let names: Vec<_> = rows.iter().map(FileRow::name).collect();
        assert_eq!(names, ["beta.txt", "m", "alpha", "x.txt", "zeta.txt"]);
        let rows = tree_rows(&["f10", "f2", "F1"], |_| false);
        assert_eq!(paths(&rows), ["F1", "f2", "f10"]);
    }

    #[test]
    fn rejects_what_would_leave_the_root_and_keeps_its_siblings() {
        let hostile = [
            "/absolute/path.txt",
            "..",
            "../escape.txt",
            "a/./b.txt",
            "a/../b.txt",
            "double//slash.txt",
            "trailing/",
            "",
            "   ",
            "\\\\windows\\\\path",
            "C:/evil/payload.txt",
            "c:/relative-looking.txt",
        ];
        assert!(tree_rows(&hostile, |_| false).is_empty());
        let rows = tree_rows(&["../evil", "keep/me.txt", "./dot", "ok.txt"], |_| false);
        assert_eq!(paths(&rows), ["keep", "keep/me.txt", "ok.txt"]);
        let rows = tree_rows(&["src\\lib\\x.rs"], |_| false);
        assert_eq!(paths(&rows), ["src", "src/lib", "src/lib/x.rs"]);
        let rows = tree_rows(&["weird/file.txt", "weird"], |_| false);
        assert_eq!(paths(&rows), ["weird", "weird/file.txt"]);
    }

    #[test]
    fn a_closed_folder_keeps_its_row_and_hides_what_is_in_it() {
        let files = ["src/lib/a.ts", "src/lib/sub/b.ts", "src/main.rs"];
        let rows = tree_rows(&files, |it| it == "src/lib");
        assert_eq!(paths(&rows), ["src", "src/lib", "src/main.rs"]);
        let rows = tree_rows(&["src/lib/deep.ts", "top.ts"], |_| false);
        let depth: Vec<_> = rows.iter().map(|it| (it.is_dir, it.depth)).collect();
        assert_eq!(depth, [(true, 0), (true, 1), (false, 2), (false, 0)]);
    }

    #[test]
    fn finds_ancestors_and_the_parent_row() {
        assert_eq!(ancestors_of("a/b/c.txt"), ["a", "a/b"]);
        for none in ["root.txt", "/etc/passwd", "C:/x/y.txt"] {
            assert!(ancestors_of(none).is_empty());
        }
        let rows = tree_rows(&["src/lib/deep.ts", "src/main.ts", "top.ts"], |_| false);
        let child = rows
            .iter()
            .position(|it| it.path == "src/lib/deep.ts")
            .unwrap();
        assert_eq!(rows[parent_row(&rows, child).unwrap()].path, "src/lib");
        let flat = sorted_rows(
            &["a/root.ts".into(), "z/child.ts".into()],
            &HashMap::new(),
            FileSort::Changes,
            |_| false,
        );
        assert_eq!(parent_row(&flat, 1), None);
    }

    #[test]
    fn joins_only_paths_that_stay_inside() {
        let joined = Some("/r/repo/src/a.ts".to_string());
        assert_eq!(join_path("/r/repo", "src/a.ts"), joined);
        assert_eq!(join_path("/r/repo/", "src/a.ts"), joined);
        for (root, path) in [
            ("/r", "../e"),
            ("/r", "/etc/passwd"),
            ("", "a"),
            ("/r", ""),
            ("/", "a"),
        ] {
            assert_eq!(join_path(root, path), None);
        }
    }

    #[test]
    fn a_range_runs_either_way_and_is_the_target_when_the_anchor_is_gone() {
        let rows = tree_rows(&["a", "b", "c", "d"], |_| false);
        assert_eq!(range_of(&rows, Some("b"), 3), ["b", "c", "d"]);
        assert_eq!(range_of(&rows, Some("d"), 2), ["c", "d"]);
        assert_eq!(range_of(&rows, Some("z"), 1), ["b"]);
        assert_eq!(range_of(&rows, None, 0), ["a"]);
    }

    #[test]
    fn sorts_by_change_and_offers_the_common_types() {
        let files: Vec<String> = ["a.rs", "b.ts", "c.ts"].map(String::from).into();
        let status = |path: &str, code: &str, additions| {
            let it = FileStatus {
                path: path.into(),
                status_code: code.into(),
                additions,
                ..Default::default()
            };
            (path.to_string(), it)
        };
        let statuses = HashMap::from([status("b.ts", " M", 1), status("c.ts", "??", 9)]);
        let by = |sort| {
            let rows = sorted_rows(&files, &statuses, sort, |_| false);
            rows.into_iter().map(|it| it.path).collect::<Vec<_>>()
        };
        assert_eq!(by(FileSort::NameDown), ["c.ts", "b.ts", "a.rs"]);
        assert_eq!(by(FileSort::Changes), ["c.ts", "b.ts", "a.rs"]);
        assert_eq!(by(FileSort::Status), ["b.ts", "c.ts", "a.rs"]);
        assert_eq!(extensions(&files, 2, 8), [("ts".to_string(), 2)]);
    }
}
