// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The explorer tree: nodes in one arena, visible rows in one flat list.
//!
//! Nodes are numbered in path order, so a parent always has a smaller id than
//! its children. Every whole-tree pass (filter, status roll-up, refresh) is
//! therefore a plain forward or backward loop: no recursion, so nesting depth
//! cannot overflow the stack. Names live once in a shared string and full paths
//! are assembled only for the rows a caller asks for.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

const ROOT: u32 = 0;

/// Working-tree status of a path. Declared weakest first: a folder shows the
/// strongest status found under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileStatus {
    /// Never rolled up: an ignored file says nothing about its folder.
    Ignored,
    Untracked,
    Added,
    Renamed,
    Modified,
    Deleted,
    Conflicted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RowKind {
    Folder,
    File,
}

/// One visible row, assembled on request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeRow {
    /// 0 at the top level.
    pub depth: u32,
    /// Final segment, or `a/b/c` for a compacted chain.
    pub name: String,
    /// Repo-relative path; the deepest folder of a compacted chain.
    pub path: String,
    pub kind: RowKind,
    pub expanded: bool,
    pub selected: bool,
    pub status: Option<FileStatus>,
    /// Changed files at or under this row, ignored ones excluded.
    pub changed: u32,
}

/// What happened to the listing handed in. Nothing is dropped without a count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildReport {
    pub files: usize,
    pub folders: usize,
    /// Absolute, empty, `.`/`..`-bearing or NUL-bearing paths.
    pub invalid: usize,
    pub duplicates: usize,
    /// Files whose path is also a folder; the folder wins.
    pub shadowed: usize,
    /// Paths past the 4 GiB name arena.
    pub over_capacity: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    pub applied: usize,
    /// Not in the listing (a deleted file, say); counted on the nearest folder.
    pub missing: usize,
    pub invalid: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterMode {
    /// The query appears in the path as written.
    Substring,
    /// The query's characters appear in the path in order.
    Fuzzy,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    name_start: u32,
    name_len: u32,
    parent: u32,
    /// Range into `ExplorerTree::children`.
    first_child: u32,
    child_count: u32,
    is_dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visible {
    node: u32,
    depth: u32,
}

struct Filter {
    mode: FilterMode,
    query: String,
    kept: Vec<bool>,
    /// Folds while filtering, separate so clearing restores the user's own.
    expanded: Vec<bool>,
    matches: usize,
}

pub struct ExplorerTree {
    names: String,
    nodes: Vec<Node>,
    children: Vec<u32>,
    expanded: Vec<bool>,
    compact: bool,
    selected: Option<u32>,
    statuses: HashMap<String, FileStatus>,
    status: Vec<Option<FileStatus>>,
    changed: Vec<u32>,
    filter: Option<Filter>,
    visible: Vec<Visible>,
    report: BuildReport,
}

/// True for a path the tree may show. Coercing a bad one would make a
/// clickable row for a file outside the repository.
pub fn is_valid_relative_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.contains(&0) || path.trim().is_empty() {
        return false;
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return false;
    }
    // A backslash is a legal name character on Unix, but `..\` climbs on
    // Windows, so only that form is refused.
    path.split('/').all(|segment| {
        !segment.is_empty() && segment != "." && segment.split('\\').all(|part| part != "..")
    }) && !path.starts_with('\\')
}

/// Byte order with `/` lowest, so a folder's contents are contiguous and a
/// file `a` sits right before `a/b`.
fn path_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(at) => {
            let key = |byte: u8| if byte == b'/' { 0 } else { u16::from(byte) + 1 };
            key(a[at]).cmp(&key(b[at]))
        }
        None => a.len().cmp(&b.len()),
    }
}

fn fold(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(char::to_lowercase)
}

fn name_cmp(a: &str, b: &str) -> Ordering {
    let folded = if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        fold(a).cmp(fold(b))
    };
    folded.then_with(|| a.cmp(b))
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

impl ExplorerTree {
    /// Builds a fully collapsed tree with compact folders on, as VS Code does.
    pub fn new<S: AsRef<str>>(paths: &[S]) -> Self {
        let mut tree = Self {
            names: String::new(),
            nodes: Vec::new(),
            children: Vec::new(),
            expanded: Vec::new(),
            compact: true,
            selected: None,
            statuses: HashMap::new(),
            status: Vec::new(),
            changed: Vec::new(),
            filter: None,
            visible: Vec::new(),
            report: BuildReport::default(),
        };
        tree.build(paths);
        tree.expanded = vec![false; tree.nodes.len()];
        tree.apply_statuses();
        tree.rebuild_visible();
        tree
    }

    fn build<S: AsRef<str>>(&mut self, paths: &[S]) {
        let mut report = BuildReport::default();
        let mut sorted: Vec<&str> = Vec::with_capacity(paths.len());
        for path in paths {
            let path = path.as_ref();
            if is_valid_relative_path(path) {
                sorted.push(path);
            } else {
                report.invalid += 1;
            }
        }
        sorted.sort_by(|a, b| path_cmp(a, b));

        self.names.clear();
        self.nodes.clear();
        self.nodes.push(Node {
            name_start: 0,
            name_len: 0,
            parent: ROOT,
            first_child: 0,
            child_count: 0,
            is_dir: true,
        });
        // Folders on the path to the previous file; index 0 is the root.
        let mut open: Vec<u32> = vec![ROOT];
        let mut previous = "";
        for path in sorted {
            if path == previous {
                report.duplicates += 1;
                continue;
            }
            // Bounds this path's names; node count is bounded by the same sum.
            if self.names.len() + path.len() > u32::MAX as usize {
                report.over_capacity += 1;
                continue;
            }
            // The previous file is this path's folder: git cannot list both,
            // and keeping the folder keeps the files under it reachable.
            if path.as_bytes().get(previous.len()) == Some(&b'/')
                && !previous.is_empty()
                && path.starts_with(previous)
            {
                let last = self.nodes.len() - 1;
                self.nodes[last].is_dir = true;
                open.truncate(previous.split('/').count());
                open.push(last as u32);
                report.shadowed += 1;
                report.files -= 1;
                report.folders += 1;
            }
            previous = path;

            let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
            let mut depth = 1;
            if !folder.is_empty() {
                let mut reusing = true;
                for segment in folder.split('/') {
                    reusing = reusing
                        && open
                            .get(depth)
                            .is_some_and(|&node| self.name(node) == segment);
                    if !reusing {
                        open.truncate(depth);
                        let node = self.push_node(open[depth - 1], segment, true);
                        open.push(node);
                        report.folders += 1;
                    }
                    depth += 1;
                }
            }
            open.truncate(depth);
            self.push_node(open[depth - 1], file, false);
            report.files += 1;
        }

        let mut next = 0u32;
        for node in &mut self.nodes {
            node.first_child = next;
            next += node.child_count;
        }
        let mut cursor: Vec<u32> = self.nodes.iter().map(|node| node.first_child).collect();
        self.children = vec![0; next as usize];
        for id in 1..self.nodes.len() {
            let slot = &mut cursor[self.nodes[id].parent as usize];
            self.children[*slot as usize] = id as u32;
            *slot += 1;
        }
        let mut children = std::mem::take(&mut self.children);
        for id in 0..self.nodes.len() as u32 {
            let range = self.child_range(id);
            children[range].sort_unstable_by(|&a, &b| self.sibling_cmp(a, b));
        }
        self.children = children;
        self.report = report;
    }

    fn push_node(&mut self, parent: u32, name: &str, is_dir: bool) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(Node {
            name_start: self.names.len() as u32,
            name_len: name.len() as u32,
            parent,
            first_child: 0,
            child_count: 0,
            is_dir,
        });
        self.names.push_str(name);
        self.nodes[parent as usize].child_count += 1;
        id
    }

    fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    fn name(&self, id: u32) -> &str {
        let node = self.node(id);
        let start = node.name_start as usize;
        &self.names[start..start + node.name_len as usize]
    }

    fn child_range(&self, id: u32) -> Range<usize> {
        let node = self.node(id);
        let start = node.first_child as usize;
        start..start + node.child_count as usize
    }

    fn sibling_cmp(&self, a: u32, b: u32) -> Ordering {
        (self.node(b).is_dir)
            .cmp(&self.node(a).is_dir)
            .then_with(|| name_cmp(self.name(a), self.name(b)))
    }

    fn child_named(&self, parent: u32, name: &str) -> Option<u32> {
        let siblings = &self.children[self.child_range(parent)];
        [true, false].into_iter().find_map(|is_dir| {
            siblings
                .binary_search_by(|&id| {
                    is_dir
                        .cmp(&self.node(id).is_dir)
                        .then_with(|| name_cmp(self.name(id), name))
                })
                .ok()
                .map(|at| siblings[at])
        })
    }

    /// The node for `path`, or the deepest existing folder above it.
    fn resolve(&self, path: &str) -> Result<u32, u32> {
        let mut at = ROOT;
        for segment in path.split('/') {
            match self.child_named(at, segment) {
                Some(child) => at = child,
                None => return Err(at),
            }
        }
        Ok(at)
    }

    fn find(&self, path: &str) -> Option<u32> {
        self.resolve(path).ok()
    }

    fn path(&self, id: u32) -> String {
        let mut chain = Vec::new();
        let mut at = id;
        while at != ROOT {
            chain.push(at);
            at = self.node(at).parent;
        }
        let mut path = String::new();
        for (index, &node) in chain.iter().rev().enumerate() {
            if index > 0 {
                path.push('/');
            }
            path.push_str(self.name(node));
        }
        path
    }

    /// The only child of `id`, when that child is a folder.
    fn chained_child(&self, id: u32) -> Option<u32> {
        let range = self.child_range(id);
        if !self.compact || id == ROOT || range.len() != 1 {
            return None;
        }
        Some(self.children[range.start]).filter(|&child| self.node(child).is_dir)
    }

    /// The node whose row stands for `id`: the end of its compacted chain.
    fn row_node(&self, mut id: u32) -> u32 {
        while let Some(child) = self.chained_child(id) {
            id = child;
        }
        id
    }

    /// The start of the compacted chain ending at `tail`.
    fn chain_head(&self, tail: u32) -> u32 {
        let mut head = tail;
        if self.compact && self.node(tail).is_dir {
            loop {
                let parent = self.node(head).parent;
                if parent == ROOT || self.node(parent).child_count != 1 {
                    break;
                }
                head = parent;
            }
        }
        head
    }

    fn folds(&self) -> &[bool] {
        match &self.filter {
            Some(filter) => &filter.expanded,
            None => &self.expanded,
        }
    }

    fn is_open(&self, id: u32) -> bool {
        self.folds()[id as usize]
    }

    /// Folds the whole chain together, so turning compaction off later does
    /// not reveal a half-open one.
    fn set_open(&mut self, tail: u32, open: bool) {
        let head = self.chain_head(tail);
        let mut at = tail;
        loop {
            match &mut self.filter {
                Some(filter) => filter.expanded[at as usize] = open,
                None => self.expanded[at as usize] = open,
            }
            if at == head {
                break;
            }
            at = self.node(at).parent;
        }
    }

    fn is_kept(&self, id: u32) -> bool {
        self.filter
            .as_ref()
            .is_none_or(|filter| filter.kept[id as usize])
    }

    /// Visible rows under `dir`, in order, with an explicit stack.
    fn collect_rows(&self, dir: u32, depth: u32) -> Vec<Visible> {
        let mut out = Vec::new();
        let mut stack = vec![(self.child_range(dir), depth)];
        while let Some((range, depth)) = stack.last_mut() {
            let depth = *depth;
            let Some(at) = range.next() else {
                stack.pop();
                continue;
            };
            let child = self.children[at];
            if !self.is_kept(child) {
                continue;
            }
            let node = self.row_node(child);
            out.push(Visible { node, depth });
            if self.node(node).is_dir && self.is_open(node) {
                stack.push((self.child_range(node), depth + 1));
            }
        }
        out
    }

    fn rebuild_visible(&mut self) {
        self.visible = self.collect_rows(ROOT, 0);
    }

    fn visible_index(&self, node: u32) -> Option<usize> {
        self.visible.iter().position(|row| row.node == node)
    }

    /// What the last build or refresh accepted and refused.
    pub fn report(&self) -> BuildReport {
        self.report
    }

    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }

    pub fn row(&self, index: usize) -> Option<TreeRow> {
        let Visible { node, depth } = *self.visible.get(index)?;
        let path = self.path(node);
        let head = self.chain_head(node);
        let mut name_len = self.name(node).len();
        let mut at = node;
        while at != head {
            at = self.node(at).parent;
            name_len += self.name(at).len() + 1;
        }
        let is_dir = self.node(node).is_dir;
        Some(TreeRow {
            depth,
            name: path[path.len() - name_len..].to_string(),
            path,
            kind: if is_dir {
                RowKind::Folder
            } else {
                RowKind::File
            },
            expanded: is_dir && self.is_open(node),
            selected: self
                .selected
                .is_some_and(|selected| self.row_node(selected) == node),
            status: self.status[node as usize],
            changed: self.changed[node as usize],
        })
    }

    /// Rows for a scroll window; out-of-range ends are clipped.
    pub fn rows(&self, range: Range<usize>) -> Vec<TreeRow> {
        let end = range.end.min(self.visible.len());
        (range.start..end)
            .filter_map(|index| self.row(index))
            .collect()
    }

    /// Every visible row. Prefer [`Self::rows`] when only a window is drawn.
    pub fn visible_rows(&self) -> Vec<TreeRow> {
        self.rows(0..self.visible.len())
    }

    /// The row showing `path`; a folder inside a compacted chain answers with
    /// the chain's row.
    pub fn index_of(&self, path: &str) -> Option<usize> {
        self.visible_index(self.row_node(self.find(path)?))
    }

    /// The row of the folder holding row `index`, for keyboard "go to parent".
    pub fn parent_row(&self, index: usize) -> Option<usize> {
        let depth = self.visible.get(index)?.depth;
        self.visible[..index]
            .iter()
            .rposition(|row| row.depth < depth)
    }

    pub fn compact(&self) -> bool {
        self.compact
    }

    pub fn set_compact(&mut self, compact: bool) {
        if self.compact != compact {
            self.compact = compact;
            self.rebuild_visible();
        }
    }

    pub fn is_expanded(&self, path: &str) -> bool {
        self.find(path).is_some_and(|node| {
            let node = self.row_node(node);
            self.node(node).is_dir && self.is_open(node)
        })
    }

    /// Folds or unfolds the row at `index`, touching only the rows under it.
    /// Returns the new state, or `None` for a file or a missing row.
    pub fn toggle_row(&mut self, index: usize) -> Option<bool> {
        let node = self.visible.get(index)?.node;
        if !self.node(node).is_dir {
            return None;
        }
        let open = !self.is_open(node);
        self.set_row_open(index, open);
        Some(open)
    }

    fn set_row_open(&mut self, index: usize, open: bool) {
        let Visible { node, depth } = self.visible[index];
        if self.is_open(node) == open {
            return;
        }
        self.set_open(node, open);
        let below = index + 1;
        if open {
            let rows = self.collect_rows(node, depth + 1);
            self.visible.splice(below..below, rows);
        } else {
            let end = self.visible[below..]
                .iter()
                .position(|row| row.depth <= depth)
                .map_or(self.visible.len(), |offset| below + offset);
            self.visible.drain(below..end);
        }
    }

    fn set_path_open(&mut self, path: &str, open: bool) -> bool {
        let Some(node) = self.find(path).map(|node| self.row_node(node)) else {
            return false;
        };
        if !self.node(node).is_dir || self.is_open(node) == open {
            return false;
        }
        match self.visible_index(node) {
            Some(index) => self.set_row_open(index, open),
            // Under a folded parent: remember the fold, no row changes.
            None => self.set_open(node, open),
        }
        true
    }

    /// Returns whether the folder's state changed.
    pub fn expand(&mut self, path: &str) -> bool {
        self.set_path_open(path, true)
    }

    /// Returns whether the folder's state changed.
    pub fn collapse(&mut self, path: &str) -> bool {
        self.set_path_open(path, false)
    }

    pub fn toggle(&mut self, path: &str) -> Option<bool> {
        let node = self.row_node(self.find(path)?);
        if !self.node(node).is_dir {
            return None;
        }
        let open = !self.is_open(node);
        self.set_path_open(path, open);
        Some(open)
    }

    pub fn expand_all(&mut self) {
        self.set_all_open(true);
    }

    pub fn collapse_all(&mut self) {
        self.set_all_open(false);
    }

    fn set_all_open(&mut self, open: bool) {
        match &mut self.filter {
            Some(filter) => filter.expanded.fill(open),
            None => self.expanded.fill(open),
        }
        self.rebuild_visible();
    }

    /// Unfolds every folder above `path` and returns its row. `None` when the
    /// path is unknown or the filter hides it; its folders are then still
    /// unfolded for when the filter is cleared.
    pub fn reveal(&mut self, path: &str) -> Option<usize> {
        let node = self.find(path)?;
        let target = self.row_node(node);
        // Rows above, nearest first; a chain counts once.
        let mut above = Vec::new();
        let mut at = self.node(self.chain_head(target)).parent;
        while at != ROOT {
            above.push(at);
            at = self.node(self.chain_head(at)).parent;
        }
        if self.filter.is_some() {
            let mut at = self.node(node).parent;
            while at != ROOT {
                self.expanded[at as usize] = true;
                at = self.node(at).parent;
            }
            if !self.is_kept(target) {
                return None;
            }
        }
        // The topmost folded row is the only one that must grow: open what is
        // below it first and its splice brings everything in at once.
        if let Some(top) = above.iter().rposition(|&row| !self.is_open(row)) {
            let index = self.visible_index(above[top])?;
            for &row in &above[..top] {
                self.set_open(row, true);
            }
            self.set_row_open(index, true);
        }
        self.visible_index(target)
    }

    /// Selects a path without revealing it. False when it is not listed.
    pub fn select(&mut self, path: &str) -> bool {
        self.selected = self.find(path);
        self.selected.is_some()
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub fn selected(&self) -> Option<String> {
        self.selected.map(|node| self.path(node))
    }

    /// Replaces the status decoration. A folder key (with or without a trailing
    /// slash, as git prints untracked folders) covers everything under it.
    pub fn set_statuses(&mut self, statuses: HashMap<String, FileStatus>) -> StatusReport {
        self.statuses = statuses;
        self.apply_statuses()
    }

    fn apply_statuses(&mut self) -> StatusReport {
        let mut report = StatusReport::default();
        let count = self.nodes.len();
        let mut status = vec![None; count];
        let mut changed = vec![0u32; count];
        // Entries with no node of their own, held by the nearest folder.
        let mut held: Vec<(u32, FileStatus)> = Vec::new();
        for (path, &entry) in &self.statuses {
            let path = path.strip_suffix('/').unwrap_or(path);
            if !is_valid_relative_path(path) {
                report.invalid += 1;
                continue;
            }
            match self.resolve(path) {
                Ok(node) => {
                    status[node as usize] = Some(entry);
                    report.applied += 1;
                }
                Err(folder) => {
                    // `a/b` under a file `a` belongs to the folder above it.
                    let folder = if self.node(folder).is_dir {
                        folder
                    } else {
                        self.node(folder).parent
                    };
                    held.push((folder, entry));
                    report.missing += 1;
                }
            }
        }
        for id in 1..count {
            if status[id].is_none() {
                status[id] = status[self.nodes[id].parent as usize];
            }
            if !self.nodes[id].is_dir && status[id].is_some_and(|s| s != FileStatus::Ignored) {
                changed[id] = 1;
            }
        }
        for (folder, entry) in held {
            if entry != FileStatus::Ignored {
                status[folder as usize] = status[folder as usize].max(Some(entry));
                changed[folder as usize] += 1;
            }
        }
        for id in (1..count).rev() {
            let parent = self.nodes[id].parent as usize;
            if status[id].is_some_and(|s| s != FileStatus::Ignored) {
                status[parent] = status[parent].max(status[id]);
            }
            changed[parent] += changed[id];
        }
        self.status = status;
        self.changed = changed;
        report
    }

    /// Shows only files whose path matches, with the folders above them, and
    /// returns how many matched. A blank query clears the filter.
    pub fn set_filter(&mut self, mode: FilterMode, query: &str) -> usize {
        let query = query.trim();
        if query.is_empty() {
            self.clear_filter();
            return self.report.files;
        }
        let (kept, matches) = self.match_files(mode, query);
        self.filter = Some(Filter {
            mode,
            query: query.to_string(),
            kept,
            expanded: vec![true; self.nodes.len()],
            matches,
        });
        self.rebuild_visible();
        matches
    }

    /// Restores the folds as they were before filtering.
    pub fn clear_filter(&mut self) {
        if self.filter.take().is_some() {
            self.rebuild_visible();
        }
    }

    /// The active filter's match count.
    pub fn filter_matches(&self) -> Option<usize> {
        self.filter.as_ref().map(|filter| filter.matches)
    }

    /// A folder's match progress carries to its children, so each name is read
    /// once however deep it sits.
    fn match_files(&self, mode: FilterMode, query: &str) -> (Vec<bool>, usize) {
        let needle: String = fold(query).collect();
        let needle_chars: Vec<char> = needle.chars().collect();
        let count = self.nodes.len();
        // Fuzzy: query characters matched so far. Substring: 1 once found.
        let mut progress = vec![0u32; count];
        let goal = match mode {
            FilterMode::Substring => 1,
            FilterMode::Fuzzy => needle_chars.len() as u32,
        };
        let mut path = String::new();
        let mut folded_len = vec![0u32; count];
        for id in 1..count {
            let node = self.nodes[id];
            let parent = node.parent as usize;
            let mut done = progress[parent];
            if done < goal {
                let separator = (node.parent != ROOT).then_some('/');
                let name = self.name(id as u32);
                match mode {
                    FilterMode::Substring => {
                        let from = folded_len[parent] as usize;
                        path.truncate(from);
                        path.extend(separator);
                        if name.is_ascii() {
                            let at = path.len();
                            path.push_str(name);
                            path[at..].make_ascii_lowercase();
                        } else {
                            path.extend(fold(name));
                        }
                        // Only text ending in this name is new to the search.
                        let start =
                            floor_boundary(&path, from.saturating_sub(needle.len() - 1).min(from));
                        done = u32::from(path[start..].contains(&needle));
                        folded_len[id] = path.len() as u32;
                    }
                    FilterMode::Fuzzy => {
                        let mut read = |c: char| {
                            if needle_chars.get(done as usize) == Some(&c) {
                                done += 1;
                            }
                        };
                        separator.into_iter().for_each(&mut read);
                        if name.is_ascii() {
                            name.bytes()
                                .for_each(|b| read(b.to_ascii_lowercase().into()));
                        } else {
                            fold(name).for_each(read);
                        }
                    }
                }
            }
            progress[id] = done;
        }
        let mut kept = vec![false; count];
        let mut matches = 0;
        for id in (1..count).rev() {
            let node = self.nodes[id];
            if !node.is_dir && progress[id] >= goal {
                kept[id] = true;
                matches += 1;
            }
            if kept[id] {
                kept[node.parent as usize] = true;
            }
        }
        (kept, matches)
    }

    /// Replaces the listing, keeping folds, selection, statuses and the filter
    /// for every path that is still there.
    pub fn update_paths<S: AsRef<str>>(&mut self, paths: &[S]) -> BuildReport {
        let old = Self {
            names: std::mem::take(&mut self.names),
            nodes: std::mem::take(&mut self.nodes),
            children: std::mem::take(&mut self.children),
            expanded: std::mem::take(&mut self.expanded),
            compact: self.compact,
            selected: self.selected.take(),
            statuses: HashMap::new(),
            status: Vec::new(),
            changed: Vec::new(),
            filter: self.filter.take(),
            visible: Vec::new(),
            report: self.report,
        };
        self.build(paths);

        // Match folders level by level instead of by path string: parents come
        // first, so each lookup is one binary search.
        let mut moved: Vec<Option<u32>> = vec![None; old.nodes.len()];
        moved[ROOT as usize] = Some(ROOT);
        for id in 1..old.nodes.len() {
            if old.nodes[id].is_dir {
                moved[id] = moved[old.nodes[id].parent as usize]
                    .and_then(|parent| self.child_named(parent, old.name(id as u32)))
                    .filter(|&node| self.node(node).is_dir);
            }
        }
        self.expanded = vec![false; self.nodes.len()];
        for (id, node) in moved.iter().enumerate() {
            if let Some(node) = node {
                self.expanded[*node as usize] = old.expanded[id];
            }
        }
        self.selected = old.selected.and_then(|node| self.find(&old.path(node)));
        if let Some(filter) = old.filter {
            let (kept, matches) = self.match_files(filter.mode, &filter.query);
            let mut expanded = vec![true; self.nodes.len()];
            for (id, node) in moved.iter().enumerate() {
                if let Some(node) = node {
                    expanded[*node as usize] = filter.expanded[id];
                }
            }
            self.filter = Some(Filter {
                kept,
                matches,
                expanded,
                ..filter
            });
        }
        self.apply_statuses();
        self.rebuild_visible();
        self.report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(tree: &ExplorerTree) -> Vec<String> {
        tree.visible_rows()
            .iter()
            .map(|row| {
                let mark = match (row.kind, row.expanded) {
                    (RowKind::File, _) => ' ',
                    (_, true) => 'v',
                    (_, false) => '>',
                };
                format!("{}{mark}{}", "  ".repeat(row.depth as usize), row.name)
            })
            .collect()
    }

    /// The incrementally edited list must equal one built from scratch.
    fn assert_consistent(tree: &ExplorerTree) {
        assert_eq!(tree.visible, tree.collect_rows(ROOT, 0));
    }

    #[test]
    fn folders_first_then_case_insensitive_with_a_stable_tie_break() {
        let tree =
            ExplorerTree::new(&["b.rs", "a.rs", "A.rs", "Zed/x", "alpha/x", "Émile", "élan"]);
        assert_eq!(
            listing(&tree),
            [">alpha", ">Zed", " A.rs", " a.rs", " b.rs", " élan", " Émile"]
        );
    }

    #[test]
    fn toggling_edits_only_the_rows_below() {
        let mut tree = ExplorerTree::new(&["a/b/c.rs", "a/d.rs", "e/f.rs", "g.rs"]);
        assert_eq!(tree.toggle_row(0), Some(true));
        assert_eq!(listing(&tree), ["va", "  >b", "   d.rs", ">e", " g.rs"]);
        assert_eq!(tree.toggle("a/b"), Some(true));
        assert_consistent(&tree);
        // Folding the parent and unfolding it again keeps the child's state.
        tree.toggle_row(0);
        assert_eq!(listing(&tree), [">a", ">e", " g.rs"]);
        tree.toggle_row(0);
        assert!(tree.is_expanded("a/b"));
        assert_consistent(&tree);
        assert_eq!(tree.toggle("g.rs"), None);
        assert_eq!(tree.toggle_row(99), None);
        assert_eq!(tree.parent_row(2), Some(1));
        assert_eq!(tree.parent_row(0), None);
    }

    #[test]
    fn single_folder_chains_share_one_row() {
        let mut tree = ExplorerTree::new(&["src/main/java/App.java", "src/main/java/B.java"]);
        assert_eq!(listing(&tree), [">src/main/java"]);
        assert_eq!(tree.row(0).unwrap().path, "src/main/java");
        assert_eq!(tree.index_of("src/main"), Some(0));
        assert!(tree.expand("src"));
        assert_eq!(
            listing(&tree),
            ["vsrc/main/java", "   App.java", "   B.java"]
        );
        tree.set_compact(false);
        assert_eq!(listing(&tree)[..3], ["vsrc", "  vmain", "    vjava"]);
        assert_consistent(&tree);
    }

    #[test]
    fn a_file_ends_a_chain() {
        let tree = ExplorerTree::new(&["a/b/c", "a/x"]);
        assert_eq!(listing(&tree), [">a"]);
        let tree = ExplorerTree::new(&["a/only.rs"]);
        assert_eq!(listing(&tree), [">a"]);
    }

    #[test]
    fn reveal_opens_every_folder_above_and_nothing_else() {
        let mut tree = ExplorerTree::new(&["a/b/c/d.rs", "a/b/x.rs", "a/y.rs", "z/q.rs"]);
        let index = tree.reveal("a/b/c/d.rs").unwrap();
        assert_eq!(tree.row(index).unwrap().path, "a/b/c/d.rs");
        assert!(!tree.is_expanded("z"));
        assert_consistent(&tree);
        tree.collapse("a/b");
        assert_eq!(tree.reveal("a/b"), Some(1));
        assert!(
            !tree.is_expanded("a/b"),
            "revealing a folder is not opening it"
        );
        assert_eq!(tree.reveal("a/missing"), None);
    }

    #[test]
    fn substring_and_fuzzy_filters_keep_ancestors_and_restore_folds() {
        let mut tree = ExplorerTree::new(&["src/tree.rs", "src/ui/Tab.rs", "docs/guide.md"]);
        tree.expand("docs");
        let before = listing(&tree);
        assert_eq!(tree.set_filter(FilterMode::Substring, "TAB"), 1);
        assert_eq!(listing(&tree), ["vsrc", "  vui", "     Tab.rs"]);
        // The match may straddle a separator.
        assert_eq!(tree.set_filter(FilterMode::Substring, "c/ui/t"), 1);
        assert_eq!(tree.set_filter(FilterMode::Substring, "sutb"), 0);
        assert_eq!(tree.set_filter(FilterMode::Fuzzy, "sutb"), 1);
        // Folding while filtered is not the user's own folding.
        tree.toggle_row(0);
        assert_eq!(listing(&tree), [">src"]);
        assert_consistent(&tree);
        tree.set_filter(FilterMode::Fuzzy, "  ");
        assert_eq!(listing(&tree), before);
        assert_eq!(tree.filter_matches(), None);
    }

    #[test]
    fn filters_agree_with_a_whole_path_search() {
        let paths = ["Äb/ßc/Dé.rs", "ab/bc/cd", "ab/b/c", "x/ab", "é/É", "a.b/c"];
        let mut tree = ExplorerTree::new(&paths);
        for query in ["b/b", "é", "é/é", "ab", "ä", "b/ß", "c", "/", "ac", "./"] {
            let want = paths
                .iter()
                .filter(|path| path.to_lowercase().contains(&query.to_lowercase()))
                .count();
            assert_eq!(
                tree.set_filter(FilterMode::Substring, query),
                want,
                "{query}"
            );
        }
    }

    #[test]
    fn revealing_a_filtered_out_file_waits_for_the_filter() {
        let mut tree = ExplorerTree::new(&["a/x.rs", "b/y.rs"]);
        tree.set_filter(FilterMode::Substring, "y.rs");
        assert_eq!(tree.reveal("a/x.rs"), None);
        assert_eq!(tree.reveal("b/y.rs"), Some(1));
        tree.clear_filter();
        assert_eq!(listing(&tree), ["va", "   x.rs", "vb", "   y.rs"]);
    }

    #[test]
    fn status_rolls_up_by_severity_and_counts_files() {
        let mut tree =
            ExplorerTree::new(&["a/b/one", "a/two", "a/three", "new/x", "new/y", "log/z"]);
        let report = tree.set_statuses(HashMap::from([
            ("a/b/one".into(), FileStatus::Conflicted),
            ("a/two".into(), FileStatus::Untracked),
            ("a/gone".into(), FileStatus::Deleted),
            ("new/".into(), FileStatus::Untracked),
            ("log/z".into(), FileStatus::Ignored),
            ("../evil".into(), FileStatus::Modified),
        ]));
        assert_eq!(
            report,
            StatusReport {
                applied: 4,
                missing: 1,
                invalid: 1
            }
        );
        tree.expand_all();
        let row = |path: &str| tree.row(tree.index_of(path).unwrap()).unwrap();
        assert_eq!(row("a").status, Some(FileStatus::Conflicted));
        assert_eq!(row("a").changed, 3);
        assert_eq!(row("a/three").status, None);
        assert_eq!(row("new").changed, 2);
        assert_eq!(row("new/x").status, Some(FileStatus::Untracked));
        assert_eq!(row("log").status, None);
        assert_eq!(row("log/z").status, Some(FileStatus::Ignored));
        assert_eq!(row("log").changed, 0);
    }

    #[test]
    fn refreshing_keeps_folds_selection_statuses_and_filter() {
        let mut tree = ExplorerTree::new(&["a/b/c", "a/d", "z/y"]);
        tree.reveal("a/b/c");
        assert!(tree.select("a/d"));
        tree.set_statuses(HashMap::from([("a/new".into(), FileStatus::Added)]));
        tree.update_paths(&["0/first", "a/b/c", "a/d", "a/new", "z/y"]);
        assert_eq!(
            listing(&tree),
            [">0", "va", "  vb", "     c", "   d", "   new", ">z"]
        );
        assert_eq!(tree.selected().as_deref(), Some("a/d"));
        assert_eq!(
            tree.row(tree.index_of("a/new").unwrap()).unwrap().status,
            Some(FileStatus::Added)
        );
        tree.set_filter(FilterMode::Substring, "d");
        tree.update_paths(&["a/b/c", "a/dd", "a/dx"]);
        assert_eq!(listing(&tree), ["va", "   dd", "   dx"]);
        assert_eq!(tree.selected(), None);
        tree.clear_filter();
        assert!(tree.is_expanded("a/b"));
    }

    #[test]
    fn a_chain_broken_by_a_refresh_stays_open() {
        let mut tree = ExplorerTree::new(&["a/b/c"]);
        tree.expand("a/b");
        tree.update_paths(&["a/b/c", "a/x"]);
        assert_eq!(listing(&tree), ["va", "  vb", "     c", "   x"]);
    }

    #[test]
    fn hostile_paths_are_refused_and_counted() {
        let mut tree = ExplorerTree::new(&[
            "",
            " ",
            "/etc/passwd",
            "a//b",
            "a/",
            "../up",
            "a/../b",
            "./a",
            "C:/x",
            "C:\\x",
            "a\\..\\b",
            "\\\\host\\share",
            "nul\0",
            "ok",
            "ok",
            "both",
            "both/inner",
            "both/inner/deep",
            "bot",
        ]);
        let report = tree.report();
        assert_eq!((report.invalid, report.duplicates), (13, 1));
        assert_eq!(report.shadowed, 2);
        assert_eq!((report.files, report.folders), (3, 2));
        tree.expand_all();
        assert_eq!(listing(&tree), ["vboth/inner", "   deep", " bot", " ok"]);
    }

    #[test]
    fn a_shadowed_file_below_an_open_folder_keeps_its_place() {
        let mut tree = ExplorerTree::new(&["d/a", "d/a/x/1", "d/a/x/2", "d/b", "e"]);
        tree.expand_all();
        assert_eq!(
            listing(&tree),
            ["vd", "  va/x", "     1", "     2", "   b", " e"]
        );
    }
}
