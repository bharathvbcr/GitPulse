// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of the file rail, as a list or a tree. Ported from
//! `src/lib/diff/railRows.ts`, and the tree from `src/lib/files/fileTree.ts`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use super::file_rail::{entry_key, RailEntry};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RailMode {
    #[default]
    List,
    Tree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailFileRow {
    pub key: String,
    pub entry: RailEntry,
    /// As much of the folder as tells two files of one name apart.
    pub dir: String,
    pub name: String,
    pub title: String,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailDirRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub file_count: usize,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailRow {
    File(RailFileRow),
    Dir(RailDirRow),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RailRows {
    pub rows: Vec<RailRow>,
    pub matched: usize,
    pub total: usize,
}

fn basename(path: &str) -> &str {
    path.split('/')
        .rfind(|part| !part.is_empty())
        .unwrap_or(path)
}

/// The folder shown before each name: nothing when the name is the only one of
/// its kind, else as few parents as tell the paths apart.
pub fn disambiguate_paths<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> HashMap<&'a str, String> {
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for path in paths {
        if seen.insert(path) {
            groups.entry(basename(path)).or_default().push(path);
        }
    }
    let mut out = HashMap::new();
    for group in groups.into_values() {
        if let [only] = group[..] {
            out.insert(only, String::new());
            continue;
        }
        let mut pending: Vec<&str> = group;
        let mut depth = 2;
        let mut claimed: HashSet<String> = HashSet::new();
        while !pending.is_empty() {
            let mut labels: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for path in std::mem::take(&mut pending) {
                let parts = path_parts(path);
                let label = parts[parts.len().saturating_sub(depth)..].join("/");
                labels.entry(label).or_default().push(path);
            }
            for (label, members) in labels {
                let whole = |path: &&str| path_parts(path).len() <= depth;
                if members.len() == 1 && !claimed.contains(&label) || members.iter().all(whole) {
                    let folder = label.rsplit_once('/').map_or("", |(folder, _)| folder);
                    for path in members {
                        out.insert(path, folder.to_string());
                    }
                    claimed.insert(label);
                } else {
                    pending.extend(members);
                }
            }
            depth += 1;
        }
    }
    out
}

fn path_parts(path: &str) -> Vec<&str> {
    path.split('/').filter(|part| !part.is_empty()).collect()
}

/// `needle` is lower case already.
pub fn entry_matches(entry: &RailEntry, needle: &str) -> bool {
    let has = |path: &str| path.to_lowercase().contains(needle);
    has(&entry.path) || entry.old_path.as_deref().is_some_and(has)
}

fn moved_from(entry: &RailEntry) -> Option<&str> {
    entry.old_path.as_deref().filter(|old| *old != entry.path)
}

fn file_row(
    entry: &RailEntry,
    dir: String,
    depth: usize,
    seen: &mut HashMap<String, usize>,
) -> RailRow {
    let base = entry_key(&entry.path, entry.is_staged);
    let count = seen.entry(base.clone()).or_default();
    let key = if *count == 0 {
        base
    } else {
        format!("{base}#{count}")
    };
    *count += 1;
    let (name, title) = match moved_from(entry) {
        Some(old) => (
            format!("{} → {}", basename(old), basename(&entry.path)),
            format!("{old} → {}", entry.path),
        ),
        None => (basename(&entry.path).to_string(), entry.path.clone()),
    };
    RailRow::File(RailFileRow {
        key,
        entry: entry.clone(),
        dir,
        name,
        title,
        depth,
    })
}

/// A safe path inside the repository: not absolute, no drive, no `..`.
pub fn is_valid_relative_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    !path.trim().is_empty()
        && !drive
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Case-insensitive, with runs of digits compared as numbers. The web view
/// uses the language's own collation, which also ignores accents.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let run = |chars: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                        digits.push(digit);
                    }
                    digits.trim_start_matches('0').to_string()
                };
                let (x, y) = (run(&mut a), run(&mut b));
                match x.len().cmp(&y.len()).then_with(|| x.cmp(&y)) {
                    Ordering::Equal => {}
                    order => return order,
                }
            }
            (Some(x), Some(y)) => {
                // Punctuation sorts before letters and digits, as in a folder.
                let rank = |c: char| (c.is_alphanumeric(), c.to_lowercase().next().unwrap_or(c));
                match rank(x).cmp(&rank(y)) {
                    Ordering::Equal => {
                        a.next();
                        b.next();
                    }
                    order => return order,
                }
            }
        }
    }
}

#[derive(Default)]
struct Dir<'a> {
    dirs: HashMap<String, Dir<'a>>,
    files: Vec<(String, Vec<&'a RailEntry>)>,
    count: usize,
    additions: usize,
    deletions: usize,
}

fn tree_rows(entries: &[&RailEntry], collapsed: &HashSet<String>) -> Vec<RailRow> {
    let mut root = Dir::default();
    let mut rejected = Vec::new();
    for entry in entries {
        if !is_valid_relative_path(&entry.path) {
            rejected.push(*entry);
            continue;
        }
        let normal = entry.path.replace('\\', "/");
        let (folder, name) = normal.rsplit_once('/').unwrap_or(("", &normal));
        let mut dir = &mut root;
        for part in folder.split('/').filter(|part| !part.is_empty()) {
            dir = dir.dirs.entry(part.to_string()).or_default();
            dir.count += 1;
            dir.additions += entry.additions;
            dir.deletions += entry.deletions;
        }
        match dir.files.iter_mut().find(|(other, _)| other == name) {
            Some((_, sides)) => sides.push(entry),
            None => dir.files.push((name.to_string(), vec![entry])),
        }
    }

    fn emit(
        dir: &Dir,
        folder: &str,
        depth: usize,
        collapsed: &HashSet<String>,
        seen: &mut HashMap<String, usize>,
        rows: &mut Vec<RailRow>,
    ) {
        enum Child<'a, 'b> {
            Dir(&'a Dir<'b>),
            File(&'a [&'b RailEntry]),
        }
        let dirs = dir.dirs.iter().map(|(name, dir)| (name, Child::Dir(dir)));
        let files = dir
            .files
            .iter()
            .map(|(name, sides)| (name, Child::File(sides)));
        let mut children: Vec<_> = dirs.chain(files).collect();
        children.sort_by(|(a, x), (b, y)| {
            natural(a, b)
                .then_with(|| matches!(x, Child::File(_)).cmp(&matches!(y, Child::File(_))))
                .then_with(|| a.cmp(b))
        });
        for (name, child) in children {
            match child {
                Child::File(sides) => {
                    rows.extend(
                        sides
                            .iter()
                            .map(|e| file_row(e, String::new(), depth, seen)),
                    );
                }
                Child::Dir(dir) => {
                    let path = if folder.is_empty() {
                        name.clone()
                    } else {
                        format!("{folder}/{name}")
                    };
                    rows.push(RailRow::Dir(RailDirRow {
                        path: path.clone(),
                        name: name.clone(),
                        depth,
                        file_count: dir.count,
                        additions: dir.additions,
                        deletions: dir.deletions,
                    }));
                    if !collapsed.contains(&path) {
                        emit(dir, &path, depth + 1, collapsed, seen, rows);
                    }
                }
            }
        }
    }
    let mut rows = Vec::new();
    let mut seen = HashMap::new();
    emit(&root, "", 0, collapsed, &mut seen, &mut rows);
    // A path no tree can hold is listed, never dropped.
    rows.extend(
        rejected
            .into_iter()
            .map(|e| file_row(e, String::new(), 0, &mut seen)),
    );
    rows
}

pub fn build_rail_rows(
    entries: &[RailEntry],
    mode: RailMode,
    query: &str,
    collapsed: &HashSet<String>,
) -> RailRows {
    let needle = query.trim().to_lowercase();
    let kept: Vec<&RailEntry> = entries
        .iter()
        .filter(|e| entry_matches(e, &needle))
        .collect();
    let rows = match mode {
        RailMode::Tree => tree_rows(&kept, collapsed),
        RailMode::List => {
            let dirs = disambiguate_paths(kept.iter().map(|entry| entry.path.as_str()));
            let mut seen = HashMap::new();
            kept.iter()
                .map(|e| {
                    file_row(
                        e,
                        dirs.get(e.path.as_str()).cloned().unwrap_or_default(),
                        0,
                        &mut seen,
                    )
                })
                .collect()
        }
    };
    RailRows {
        rows,
        matched: kept.len(),
        total: entries.len(),
    }
}

impl RailRows {
    /// The row of the open file, or `None` when it is filtered out.
    pub fn active(&self, path: Option<&str>, is_staged: bool, match_staged: bool) -> Option<usize> {
        let path = path?;
        self.rows.iter().position(|row| match row {
            RailRow::File(row) => {
                row.entry.path == path && (!match_staged || row.entry.is_staged == is_staged)
            }
            RailRow::Dir(_) => false,
        })
    }

    pub fn filter_note(&self, query: &str) -> String {
        match (query.trim(), self.matched) {
            ("", _) => String::new(),
            (query, 0) => format!("no files match “{query}”"),
            (_, matched) => format!("{matched} of {} files", self.total),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> RailEntry {
        RailEntry {
            path: path.into(),
            status_code: "M".into(),
            additions: 1,
            ..RailEntry::default()
        }
    }

    fn rows(entries: &[RailEntry], mode: RailMode, query: &str) -> RailRows {
        build_rail_rows(entries, mode, query, &HashSet::new())
    }

    fn files(rows: &RailRows) -> Vec<&RailFileRow> {
        rows.rows
            .iter()
            .filter_map(|row| match row {
                RailRow::File(row) => Some(row),
                RailRow::Dir(_) => None,
            })
            .collect()
    }

    fn shape(rows: &RailRows) -> Vec<(String, usize)> {
        rows.rows
            .iter()
            .map(|row| match row {
                RailRow::File(row) => (row.entry.path.clone(), row.depth),
                RailRow::Dir(row) => (format!("{}/", row.path), row.depth),
            })
            .collect()
    }

    fn folders(paths: &[&str], want: &[&str]) {
        let map = disambiguate_paths(paths.iter().copied());
        let got: Vec<_> = paths.iter().map(|path| map[path].as_str()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_name_gets_only_the_folders_it_needs() {
        folders(&["src/a.ts", "docs/b.md", "README.md"], &["", "", ""]);
        folders(
            &[
                "src/analyzer/mod.rs",
                "src/codeintel/mod.rs",
                "src/desktop/mod.rs",
            ],
            &["analyzer", "codeintel", "desktop"],
        );
        folders(
            &[
                "a/deep/thing/mod.rs",
                "b/deep/thing/mod.rs",
                "solo/other.rs",
            ],
            &["a/deep/thing", "b/deep/thing", ""],
        );
        folders(&["x/same/name.ts", "y/same/name.ts"], &["x/same", "y/same"]);
        folders(
            &["mod.rs", "src/mod.rs", "a/src/mod.rs"],
            &["", "src", "a/src"],
        );
        folders(&["src/a.ts", "src/a.ts"], &["", ""]);
        assert!(disambiguate_paths([]).is_empty());
        let many: Vec<String> = (0..1000).map(|at| format!("pkg/p{at}/index.ts")).collect();
        let map = disambiguate_paths(many.iter().map(String::as_str));
        assert_eq!(map["pkg/p999/index.ts"], "p999");
    }

    #[test]
    fn a_list_keeps_gits_order_and_names_renames() {
        let moved = RailEntry {
            old_path: Some("old/start.ts".into()),
            ..entry("new/name.ts")
        };
        let staged = RailEntry {
            is_staged: true,
            ..entry("z.ts")
        };
        let list = rows(&[entry("z.ts"), staged, moved], RailMode::List, "");
        let files = files(&list);
        assert_eq!(files[2].name, "start.ts → name.ts");
        assert_eq!(files[2].title, "old/start.ts → new/name.ts");
        assert_eq!((list.matched, list.total), (3, 3));
        assert_ne!(files[0].key, files[1].key);
        let name = |path: &str| rows(&[entry(path)], RailMode::List, "");
        assert_eq!(super::tests::files(&name("src/dir/"))[0].name, "dir");
    }

    #[test]
    fn the_filter_reads_whole_and_former_paths() {
        let moved = RailEntry {
            old_path: Some("legacy/name.ts".into()),
            ..entry("new/name.ts")
        };
        let all = [entry("SRC/Analyzer/mod.rs"), entry("docs/guide.md"), moved];
        let found = rows(&all, RailMode::List, "analyz");
        assert_eq!((found.matched, found.total), (1, 3));
        assert_eq!(found.filter_note("analyz"), "1 of 3 files");
        assert_eq!(rows(&all, RailMode::List, "legacy").matched, 1);
        assert_eq!(rows(&all, RailMode::List, "  ").filter_note("  "), "");
        let none = rows(&all, RailMode::List, " zzz ");
        assert!(none.rows.is_empty());
        assert_eq!(none.filter_note(" zzz "), "no files match “zzz”");
    }

    #[test]
    fn a_tree_groups_sums_and_folds() {
        let deep = RailEntry {
            additions: 5,
            deletions: 1,
            ..entry("src/nested/b.ts")
        };
        let all = [entry("src/a.ts"), deep, entry("README.md")];
        let tree = rows(&all, RailMode::Tree, "");
        let want = [
            ("README.md", 0),
            ("src/", 0),
            ("src/a.ts", 1),
            ("src/nested/", 1),
            ("src/nested/b.ts", 2),
        ];
        assert_eq!(
            shape(&tree),
            want.map(|(path, depth)| (path.to_string(), depth))
        );
        let RailRow::Dir(src) = &tree.rows[1] else {
            panic!("a folder")
        };
        assert_eq!((src.file_count, src.additions, src.deletions), (2, 6, 1));
        let folded = build_rail_rows(&all, RailMode::Tree, "", &HashSet::from(["src".into()]));
        assert_eq!(folded.rows.len(), 2);
        assert_eq!(shape(&rows(&all, RailMode::Tree, "nested")).len(), 3);
    }

    #[test]
    fn a_tree_drops_no_file() {
        let staged = RailEntry {
            is_staged: true,
            ..entry("src/a.ts")
        };
        let all = [
            entry("src/a.ts"),
            staged,
            entry("../escape.ts"),
            entry("/abs.ts"),
        ];
        let tree = rows(&all, RailMode::Tree, "");
        assert_eq!(files(&tree).len(), 4);
        assert_eq!(tree.matched, 4);
    }

    #[test]
    fn the_open_file_is_found_by_its_side() {
        let staged = RailEntry {
            is_staged: true,
            ..entry("a.ts")
        };
        let list = rows(&[staged, entry("a.ts"), entry("b.ts")], RailMode::List, "");
        assert_eq!(list.active(Some("a.ts"), true, true), Some(0));
        assert_eq!(list.active(Some("a.ts"), false, true), Some(1));
        assert_eq!(list.active(Some("a.ts"), false, false), Some(0));
        assert_eq!(list.active(Some("gone.ts"), false, true), None);
        assert_eq!(list.active(None, false, true), None);
        let tree = rows(&[entry("src/a.ts")], RailMode::Tree, "");
        assert_eq!(tree.active(Some("src/a.ts"), false, true), Some(1));
    }

    #[test]
    fn numbers_in_names_are_ordered_as_numbers() {
        let tree = rows(
            &[entry("f10.ts"), entry("F2.ts"), entry("f1.ts")],
            RailMode::Tree,
            "",
        );
        let names: Vec<_> = files(&tree).iter().map(|row| row.name.clone()).collect();
        assert_eq!(names, ["f1.ts", "F2.ts", "f10.ts"]);
    }
}
