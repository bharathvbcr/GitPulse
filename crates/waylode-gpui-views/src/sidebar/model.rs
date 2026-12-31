// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the sidebar lists: changed files, and branches and tags in sections and
//! folders.
//!
//! The rules are those of `src/lib/branches/groupBranches.ts`,
//! `flattenRows.ts` and `src/lib/files/fileStatus.ts`, which the Svelte sidebar
//! still uses; `tests/sidebar_parity.rs` runs the corpus they write. One
//! difference is known: that code sorts with the browser's collation tables.
//! [`compare_names`] agrees with them on ASCII names, and puts other letters
//! after `z` by code point.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

const STALE_SECONDS: f64 = 90. * 24. * 60. * 60.;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branch {
    /// As a checkout names it: a remote one keeps its remote.
    pub name: String,
    pub is_current: bool,
    pub is_default: bool,
    /// The remote it was fetched from; `None` for a local branch.
    pub remote: Option<String>,
    pub tip: String,
    /// Against its upstream.
    pub ahead: usize,
    pub behind: usize,
    pub upstream_gone: bool,
    /// Seconds since 1970; 0 when unknown.
    pub timestamp: i64,
    pub author: String,
    pub summary: String,
    /// Lines added and deleted against the default branch; `None` until they
    /// are measured, which is not the same as none.
    pub churn: Option<(usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub commit: String,
    pub message: Option<String>,
    /// Commits the base does not have; `None` when they were not compared.
    pub ahead_of_base: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// Git's two letters: the index's, then the working tree's.
    pub code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    /// Lines added and deleted, in the index and in the working tree.
    pub staged: (usize, usize),
    pub unstaged: (usize, usize),
    /// Why those counts may be too low.
    pub warning: Option<String>,
}

impl Change {
    /// The two columns are independent: a file can be on both lists.
    pub fn has_unstaged(&self) -> bool {
        let code: Vec<char> = self.code.chars().collect();
        !self.is_staged || matches!(code[..], [_, tree] if tree != ' ' && tree != '?')
    }

    /// The letter for one side of the index.
    pub fn letter(&self, staged: bool) -> char {
        if self.is_conflicted {
            return '!';
        }
        let code: Vec<char> = self.code.chars().collect();
        match code[..] {
            [index, _] if staged => index,
            ['?', _] => '?',
            [' ', tree] => tree,
            [index, tree] if !self.is_staged && tree == ' ' => index,
            [_, tree] => tree,
            [one] => one,
            _ => '?',
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    All,
    Local,
    Remote,
    Pinned,
    Active,
    Stale,
    Tags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Pinned,
    Local,
    Remote,
    Tags,
}

/// Branches under one path. Numbers index the list they were made from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub label: String,
    pub folders: Vec<Folder>,
    pub branches: Vec<usize>,
}

impl Folder {
    pub fn count(&self) -> usize {
        self.branches.len() + self.folders.iter().map(Folder::count).sum::<usize>()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub kind: SectionKind,
    pub label: String,
    /// Its folders and the branches in none. Its id names the section.
    pub root: Folder,
    pub tags: Vec<usize>,
}

impl Section {
    fn new(kind: SectionKind, id: &str, label: &str) -> Self {
        Self {
            kind,
            label: label.to_string(),
            root: Folder {
                id: id.to_string(),
                ..Folder::default()
            },
            tags: Vec::new(),
        }
    }

    pub fn count(&self) -> usize {
        self.root.count() + self.tags.len()
    }
}

/// One line of the branch list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Section {
        id: String,
        label: String,
        count: usize,
        open: bool,
    },
    Folder {
        depth: usize,
        id: String,
        label: String,
        count: usize,
        open: bool,
    },
    Branch {
        depth: usize,
        section: String,
        branch: usize,
    },
    Tag {
        tag: usize,
    },
}

/// Collation weight of a character, as the root locale orders ASCII: spaces,
/// punctuation, signs, digits, then letters whatever their case.
fn weight(c: char) -> u32 {
    const SIGNS: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789";
    if c.is_whitespace() {
        return 1;
    }
    match SIGNS.find(c) {
        Some(at) => 2 + u32::try_from(at).unwrap_or(0),
        None => 100 + c.to_lowercase().next().map_or(0, u32::from),
    }
}

/// Orders two names as a person reads them: by letter, and where that is a
/// tie, small letters first.
pub fn compare_names(a: &str, b: &str) -> Ordering {
    let upper = |name: &str| name.chars().map(char::is_uppercase).collect::<Vec<_>>();
    a.chars()
        .map(weight)
        .cmp(b.chars().map(weight))
        .then_with(|| upper(a).cmp(&upper(b)))
}

pub fn is_stale(timestamp: i64, now: f64) -> bool {
    timestamp != 0 && now - timestamp as f64 > STALE_SECONDS
}

/// A branch's name without its remote.
pub fn local_name(branch: &Branch) -> &str {
    let remote = branch.remote.as_deref();
    let rest = remote.and_then(|remote| branch.name.strip_prefix(remote)?.strip_prefix('/'));
    rest.filter(|rest| !rest.is_empty()).unwrap_or(&branch.name)
}

/// The last part of a branch's path, which is what its row shows.
pub fn leaf_name(branch: &Branch) -> &str {
    let mut parts = local_name(branch)
        .rsplit('/')
        .filter(|part| !part.is_empty());
    parts.next().unwrap_or(&branch.name)
}

/// Branches and tags in the sections they are listed under.
pub fn group(branches: &[Branch], tags: &[Tag], pinned: &BTreeSet<String>) -> Vec<Section> {
    let in_order = |a: &usize, b: &usize| {
        let (a, b) = (&branches[*a], &branches[*b]);
        (b.is_current.cmp(&a.is_current))
            .then(b.is_default.cmp(&a.is_default))
            .then_with(|| compare_names(&a.name, &b.name))
    };
    fn sort(folder: &mut Folder, in_order: &dyn Fn(&usize, &usize) -> Ordering) {
        folder
            .folders
            .sort_by(|a, b| compare_names(&a.label, &b.label));
        folder.branches.sort_by(in_order);
        for child in &mut folder.folders {
            sort(child, in_order);
        }
    }
    fn insert(root: &mut Folder, name: &str, branch: usize) {
        let mut parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty()).collect();
        parts.pop();
        let mut folder = root;
        for part in parts {
            let id = format!("{}/{part}", folder.id);
            let at = folder.folders.iter().position(|child| child.id == id);
            let at = at.unwrap_or_else(|| {
                folder.folders.push(Folder {
                    id,
                    label: part.to_string(),
                    ..Folder::default()
                });
                folder.folders.len() - 1
            });
            folder = &mut folder.folders[at];
        }
        folder.branches.push(branch);
    }

    let mut local = Section::new(SectionKind::Local, "local", "Local");
    let mut remotes: Vec<Section> = Vec::new();
    for (at, branch) in branches.iter().enumerate() {
        let Some(remote) = &branch.remote else {
            insert(&mut local.root, &branch.name, at);
            continue;
        };
        let known = remotes.iter().position(|section| section.label == *remote);
        let known = known.unwrap_or_else(|| {
            let id = format!("remote:{remote}");
            remotes.push(Section::new(SectionKind::Remote, &id, remote));
            remotes.len() - 1
        });
        insert(&mut remotes[known].root, local_name(branch), at);
    }
    remotes.sort_by(|a, b| compare_names(&a.label, &b.label));

    let mut sections = Vec::new();
    let mut pins = Section::new(SectionKind::Pinned, "pinned", "Pinned");
    pins.root.branches = (0..branches.len())
        .filter(|at| pinned.contains(&branches[*at].name))
        .collect();
    sections.push(pins);
    sections.push(local);
    sections.extend(remotes);
    for section in &mut sections {
        sort(&mut section.root, &in_order);
    }
    let mut last = Section::new(SectionKind::Tags, "tags", "Tags");
    last.tags = (0..tags.len()).collect();
    last.tags
        .sort_by(|a, b| compare_names(&tags[*b].name, &tags[*a].name));
    sections.push(last);
    sections.retain(|section| section.count() > 0);
    sections
}

/// Whether `text` holds the query, or its letters in order.
fn matches(query: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    if text.contains(query) {
        return true;
    }
    let mut text = text.chars();
    query.chars().all(|c| text.any(|other| other == c))
}

/// What a person narrowed the list to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// Trimmed and in small letters.
    query: String,
    pub tab: Tab,
}

impl Filter {
    pub fn new(query: &str, tab: Tab) -> Self {
        Self {
            query: query.trim().to_lowercase(),
            tab,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.query.is_empty() && self.tab == Tab::All
    }

    pub fn has_query(&self) -> bool {
        !self.query.is_empty()
    }

    fn takes(&self, branch: &Branch, any_text: bool, now: f64) -> bool {
        let is_stale = is_stale(branch.timestamp, now);
        let in_tab = match self.tab {
            Tab::Local => branch.remote.is_none(),
            Tab::Remote => branch.remote.is_some(),
            Tab::Active => !is_stale,
            Tab::Stale => is_stale,
            Tab::All | Tab::Pinned | Tab::Tags => true,
        };
        let texts = [&branch.name, &branch.summary, &branch.author];
        in_tab && (any_text || texts.iter().any(|text| matches(&self.query, text)))
    }

    /// `named`: a folder above has the query in its name, so all of it stays.
    fn folder(&self, folder: &Folder, branches: &[Branch], named: bool, now: f64) -> Folder {
        let children = folder.folders.iter().map(|child| {
            let named = named || child.label.to_lowercase().contains(&self.query);
            self.folder(child, branches, named, now)
        });
        let own = folder.branches.iter().copied();
        Folder {
            id: folder.id.clone(),
            label: folder.label.clone(),
            folders: children.filter(|child| child.count() > 0).collect(),
            branches: own
                .filter(|at| self.takes(&branches[*at], named, now))
                .collect(),
        }
    }

    /// The sections with only what this lets through.
    pub fn apply(
        &self,
        sections: &[Section],
        branches: &[Branch],
        tags: &[Tag],
        now: f64,
    ) -> Vec<Section> {
        if self.is_empty() {
            return sections.to_vec();
        }
        let narrowed = sections.iter().filter_map(|section| {
            let is_shown = match (self.tab, section.kind) {
                (Tab::All, _) => true,
                (Tab::Local, kind) => matches!(kind, SectionKind::Local | SectionKind::Pinned),
                (Tab::Active | Tab::Stale, kind) => kind != SectionKind::Tags,
                (tab, kind) => matches!(
                    (tab, kind),
                    (Tab::Remote, SectionKind::Remote)
                        | (Tab::Tags, SectionKind::Tags)
                        | (Tab::Pinned, SectionKind::Pinned)
                ),
            };
            if !is_shown {
                return None;
            }
            if section.kind == SectionKind::Tags {
                let found = section.tags.iter().copied().filter(|at| {
                    let tag = &tags[*at];
                    let message = tag.message.as_deref().filter(|text| !text.is_empty());
                    matches(&self.query, &tag.name)
                        || message.is_some_and(|text| matches(&self.query, text))
                });
                let found: Vec<usize> = found.collect();
                // The section's own name keeps its head, with nothing under it.
                let is_named = !self.has_query() || matches(&self.query, &section.label);
                return (!found.is_empty() || is_named).then(|| Section {
                    tags: found,
                    ..section.clone()
                });
            }
            if self.has_query() && section.label.to_lowercase() == self.query {
                return Some(section.clone());
            }
            let root = self.folder(&section.root, branches, false, now);
            (root.count() > 0).then(|| Section {
                root,
                ..section.clone()
            })
        });
        narrowed.collect()
    }

    /// Whether a changed file is let through. Tabs are for branches.
    pub fn takes_path(&self, path: &str) -> bool {
        path.to_lowercase().contains(&self.query)
    }
}

/// Which parts are open, where that is not the default: remotes and tags start
/// closed, everything else open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folds(BTreeMap<String, bool>);

impl Folds {
    pub fn is_open(&self, id: &str) -> bool {
        let starts_open = id != "tags" && !(id.starts_with("remote:") && !id.contains('/'));
        self.0.get(id).copied().unwrap_or(starts_open)
    }

    pub fn set(&mut self, id: &str, open: bool) {
        self.0.insert(id.to_string(), open);
    }
}

/// The rows of the list, top to bottom.
pub fn flatten(sections: &[Section], folds: &Folds) -> Vec<Row> {
    fn walk(folder: &Folder, depth: usize, section: &str, folds: &Folds, rows: &mut Vec<Row>) {
        for child in &folder.folders {
            let open = folds.is_open(&child.id);
            rows.push(Row::Folder {
                depth,
                id: child.id.clone(),
                label: child.label.clone(),
                count: child.count(),
                open,
            });
            if open {
                walk(child, depth + 1, section, folds, rows);
            }
        }
        rows.extend(folder.branches.iter().map(|branch| Row::Branch {
            depth,
            section: section.to_string(),
            branch: *branch,
        }));
    }
    let mut rows = Vec::new();
    for section in sections {
        let id = &section.root.id;
        // A remote may have a slash in its name, so its kind says how it starts.
        let open = match (section.kind, folds.0.get(id)) {
            (_, Some(open)) => *open,
            (SectionKind::Remote | SectionKind::Tags, None) => false,
            _ => true,
        };
        rows.push(Row::Section {
            id: id.clone(),
            label: section.label.clone(),
            count: section.count(),
            open,
        });
        if open {
            walk(&section.root, 0, id, folds, &mut rows);
            rows.extend(section.tags.iter().map(|tag| Row::Tag { tag: *tag }));
        }
    }
    rows
}

/// How many branches a tab stands for, whatever the query.
pub fn count_in(tab: Tab, branches: &[Branch], pinned: &BTreeSet<String>, now: f64) -> usize {
    let filter = Filter::new("", tab);
    let is_in = |branch: &&Branch| {
        filter.takes(branch, true, now) && (tab != Tab::Pinned || pinned.contains(&branch.name))
    };
    branches.iter().filter(is_in).count()
}

/// How long ago, in one unit.
pub fn age(timestamp: i64, now: f64) -> Option<String> {
    if timestamp == 0 {
        return None;
    }
    let seconds = (now - timestamp as f64).max(0.);
    let units = [
        (365. * 86_400., "y"),
        (30. * 86_400., "mo"),
        (86_400., "d"),
        (3_600., "h"),
        (60., "m"),
    ];
    let unit = units.iter().find(|(size, _)| seconds >= *size);
    Some(unit.map_or("now".to_string(), |(size, name)| {
        format!("{:.0}{name}", (seconds / size).floor())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_letter_is_the_one_of_its_side() {
        let of = |code: &str, is_staged, staged| {
            let code = code.to_string();
            let change = Change {
                code,
                is_staged,
                ..Change::default()
            };
            change.letter(staged)
        };
        assert_eq!((of("MD", true, true), of("MD", true, false)), ('M', 'D'));
        assert_eq!((of(" M", false, false), of("A ", true, true)), ('M', 'A'));
        assert_eq!((of("??", false, false), of("?", false, false)), ('?', '?'));
        assert_eq!(of("", false, false), '?');
        let conflict = Change {
            code: "UU".into(),
            is_conflicted: true,
            ..Change::default()
        };
        assert_eq!(conflict.letter(false), '!');
    }

    #[test]
    fn an_age_is_in_the_largest_unit_that_fits() {
        let now = 1_000_000_000.;
        let of = |ago: i64| age(1_000_000_000 - ago, now);
        let cases = [(59, "now"), (60, "1m"), (7_199, "1h"), (86_400, "1d")];
        let long = [
            (29 * 86_400, "29d"),
            (30 * 86_400, "1mo"),
            (800 * 86_400, "2y"),
        ];
        for (ago, text) in cases.into_iter().chain(long) {
            assert_eq!(of(ago).as_deref(), Some(text), "{ago}");
        }
        // A clock behind the commit's, and a branch with no date.
        assert_eq!(of(-500).as_deref(), Some("now"));
        assert_eq!(age(0, now), None);
    }
}
