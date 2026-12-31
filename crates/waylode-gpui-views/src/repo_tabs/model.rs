// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the repository strip shows, in order: open repositories, the groups a
//! person put them in, and one head for several checkouts of a repository.
//!
//! The rules are those of `src/lib/repos/tabGroups.ts`, `stripNav.ts`,
//! `repoFamily.ts` and `paths.ts`, which the Svelte strip still uses.
//! `tests/repo_tabs_parity.rs` runs the corpus they write. Two differences
//! are known. Names are not put in Unicode NFC here, so whoever fills [`RepoTab`]
//! must have done it, as the app's store does. A group name cut in the middle of
//! a character loses all of it, where the store keeps an unprintable half.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::arrange::Branch;
use super::color::TabColor;

/// Longest group name, in UTF-16 units as the app's store counts them.
const MAX_GROUP_NAME_LENGTH: usize = 40;

/// One open repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoTab {
    pub id: String,
    pub path: String,
    pub label: String,
    pub group: Option<String>,
    /// One key for every checkout of a repository; `None` when unknown.
    pub family: Option<String>,
    /// The repository's own directory, which names the family.
    pub family_root: Option<String>,
    /// What an agent called this worktree, when one made it.
    pub agent_slug: Option<String>,
    pub branch: Option<String>,
    /// Its own colour. Without one it is drawn in its group's.
    pub color: Option<TabColor>,
    pub pinned: bool,
    pub active: bool,
    pub dirty: bool,
    pub conflicts: usize,
    pub terminals: usize,
    /// Why the repository could not be read.
    pub error: Option<String>,
}

impl RepoTab {
    /// What the repository is called, whichever checkout this is.
    pub fn repository_name(&self) -> String {
        match &self.family_root {
            Some(root) => family_name(root),
            None if self.label.trim().is_empty() => display_name(&self.path),
            None => self.label.clone(),
        }
    }

    /// One key for the logo of every checkout of a repository.
    pub fn logo_key(&self) -> String {
        self.family.clone().unwrap_or_else(|| self.path.clone())
    }
}

/// Everything the strip is drawn from. Its owner is whoever holds the open
/// repositories; the view only draws it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StripState {
    pub tabs: Vec<RepoTab>,
    pub collapsed_groups: BTreeSet<String>,
    /// Groups that show only their active and pinned tabs.
    pub inactive_collapsed_groups: BTreeSet<String>,
    /// Groups opened by hand while `collapse_inactive` is on.
    pub expanded_groups: BTreeSet<String>,
    pub group_colors: BTreeMap<String, TabColor>,
    /// Every group shows only its active and pinned tabs.
    pub collapse_inactive: bool,
    /// A tab with a running shell counts as active for a collapse.
    pub keep_active_shells: bool,
    /// Draw several checkouts of one repository as one head.
    pub stacking: bool,
    /// Keys of the stacks that are unfolded.
    pub expanded_stacks: BTreeSet<String>,
    /// Family to the checkout last shown.
    pub last_used: HashMap<String, String>,
    pub case_insensitive_paths: bool,
}

/// What an item is, whatever is drawn on it this time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ItemKey {
    Group(String),
    Stack(String),
    Tab(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupHead {
    pub name: String,
    pub count: usize,
    pub collapsed: bool,
    pub has_active: bool,
    pub dirty: bool,
    pub conflicts: usize,
    pub terminals: usize,
    /// Tabs hidden because they are not active, not by a full collapse.
    pub inactive_hidden: usize,
    pub pinned: usize,
    /// Nothing else on the strip shows the active tab.
    pub hides_active: bool,
}

impl GroupHead {
    /// Whether choosing the head shows more tabs, or fewer.
    pub fn opens(&self) -> bool {
        self.collapsed || self.inactive_hidden > 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackHead {
    pub key: String,
    pub root: String,
    pub label: String,
    /// Indexes of the checkouts, two or more.
    pub members: Vec<usize>,
    /// The checkout the head stands for.
    pub current: usize,
    pub expanded: bool,
    pub has_active: bool,
    pub dirty: bool,
    pub conflicts: usize,
    pub terminals: usize,
}

/// One thing drawn on the strip. Numbers index [`StripState::tabs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StripItem {
    Group(GroupHead),
    Stack(StackHead),
    Tab {
        tab: usize,
        /// Its stack, when that is unfolded.
        stack: Option<String>,
    },
}

/// The strip as drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StripLayout {
    pub items: Vec<StripItem>,
    /// Every tab once, in drawn order, hidden ones included.
    pub order: Vec<usize>,
    /// The tabs that stepping goes through: a folded stack is one of them.
    pub stops: Vec<usize>,
    /// Keys of every stack, drawn or not.
    pub stacks: Vec<String>,
}

/// A tab, or the checkouts that share one head.
struct Unit {
    members: Vec<usize>,
    stack: Option<PendingStack>,
}

struct PendingStack {
    key: String,
    family: String,
    root: String,
}

enum Node {
    Unit(Unit),
    Group(String, Vec<Unit>),
}

pub fn stack_key(group: Option<&str>, family: &str) -> String {
    // Neither a group name nor a path may hold a control character.
    format!("{}\u{1}{family}", group.unwrap_or_default())
}

/// What the collapses hide.
struct Folds<'a> {
    state: &'a StripState,
    collapsed: HashSet<String>,
    inactive: HashSet<String>,
    expanded: HashSet<String>,
}

impl<'a> Folds<'a> {
    fn of(state: &'a StripState) -> Self {
        let normalized = |groups: &BTreeSet<String>| -> HashSet<String> {
            groups.iter().filter_map(|g| group_name(g)).collect()
        };
        Self {
            state,
            collapsed: normalized(&state.collapsed_groups),
            inactive: normalized(&state.inactive_collapsed_groups),
            expanded: normalized(&state.expanded_groups),
        }
    }

    fn is_live(&self, tab: &RepoTab) -> bool {
        tab.active || (self.state.keep_active_shells && tab.terminals > 0)
    }

    fn hides_inactive(&self, group: &str) -> bool {
        !self.expanded.contains(group)
            && (self.state.collapse_inactive || self.inactive.contains(group))
    }

    /// A pinned tab stays through any collapse, a live one through a collapse
    /// of inactive tabs.
    fn hides(&self, group: &str, members: &[usize]) -> bool {
        let any = |test: &dyn Fn(&RepoTab) -> bool| {
            let mut tabs = members.iter().map(|m| &self.state.tabs[*m]);
            tabs.any(test)
        };
        !any(&|tab| tab.pinned)
            && (self.collapsed.contains(group)
                || (self.hides_inactive(group) && !any(&|tab| self.is_live(tab))))
    }
}

impl StripState {
    /// Shows or hides a group's tabs, as choosing its head does.
    pub fn set_group_open(&mut self, group: &str, open: bool) {
        if open {
            self.collapsed_groups.remove(group);
            self.expanded_groups.insert(group.to_string());
        } else {
            self.expanded_groups.remove(group);
            self.inactive_collapsed_groups.remove(group);
            self.collapsed_groups.insert(group.to_string());
        }
    }

    pub fn set_stack_open(&mut self, key: &str, open: bool) {
        if open {
            self.expanded_stacks.insert(key.to_string());
        } else {
            self.expanded_stacks.remove(key);
        }
    }

    /// Makes one tab the active one. Does nothing when it is not open.
    pub fn activate(&mut self, id: &str) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        for tab in &mut self.tabs {
            tab.active = tab.id == id;
            // Its group opens, unless a pin keeps the tab on the strip anyway.
            if tab.active && !tab.pinned {
                if let Some(group) = tab.group.as_deref().and_then(group_name) {
                    self.collapsed_groups.remove(&group);
                }
            }
            if let (true, Some(family)) = (tab.active, &tab.family) {
                self.last_used.insert(family.clone(), tab.id.clone());
            }
        }
    }

    pub fn active(&self) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.active)
    }

    pub fn active_id(&self) -> Option<&String> {
        self.active().map(|at| &self.tabs[at].id)
    }

    /// Names every tab after its directory, told apart where two are alike.
    pub fn relabel(&mut self) {
        let paths: Vec<&str> = self.tabs.iter().map(|tab| tab.path.as_str()).collect();
        let labels = disambiguate_labels(&paths);
        for tab in &mut self.tabs {
            let label = labels.get(&tab.path).cloned();
            tab.label = label.unwrap_or_else(|| display_name(&tab.path));
        }
    }

    /// What one checkout is called beside its siblings, and whether it is the
    /// one the repository lives in.
    pub fn checkout_name(&self, stack: &StackHead, tab: usize) -> (&str, bool) {
        let tab = &self.tabs[tab];
        if self.identity(&tab.path) == self.identity(&stack.root) {
            return (&tab.label, true);
        }
        let slug = tab.agent_slug.as_deref().filter(|slug| !slug.is_empty());
        (slug.unwrap_or(&tab.label), false)
    }

    fn identity(&self, path: &str) -> String {
        let path = normalize_repo_path(path).unwrap_or_default();
        if self.case_insensitive_paths {
            path.to_lowercase()
        } else {
            path
        }
    }

    pub fn layout(&self) -> StripLayout {
        let folds = Folds::of(self);
        let nodes = self.nodes();
        let units = nodes.iter().flat_map(|node| match node {
            Node::Unit(unit) => std::slice::from_ref(unit),
            Node::Group(_, units) => units.as_slice(),
        });
        let roots: Vec<&str> = units
            .filter_map(|unit| unit.stack.as_ref())
            .map(|stack| stack.root.as_str())
            .collect();
        let labels = family_labels(&roots);

        let mut layout = StripLayout::default();
        for node in &nodes {
            match node {
                Node::Unit(unit) => self.emit(unit, false, &labels, &mut layout),
                Node::Group(name, units) => {
                    let members = || units.iter().flat_map(|unit| &unit.members);
                    let tabs = || members().map(|tab| &self.tabs[*tab]);
                    let hidden: Vec<bool> = units
                        .iter()
                        .map(|unit| folds.hides(name, &unit.members))
                        .collect();
                    let is_active = |unit: &Unit| unit.members.iter().any(|m| self.tabs[*m].active);
                    let has_active = tabs().any(|tab| tab.active);
                    let fully = folds.collapsed.contains(name);
                    let hidden_tabs = units
                        .iter()
                        .zip(&hidden)
                        .filter(|(_, hidden)| **hidden)
                        .map(|(unit, _)| unit.members.len())
                        .sum();
                    layout.items.push(StripItem::Group(GroupHead {
                        name: name.clone(),
                        count: members().count(),
                        collapsed: fully
                            || (folds.hides_inactive(name)
                                && !tabs().any(|tab| folds.is_live(tab))),
                        has_active,
                        dirty: tabs().any(|tab| tab.dirty),
                        conflicts: tabs().map(|tab| tab.conflicts).sum(),
                        terminals: tabs().map(|tab| tab.terminals).sum(),
                        inactive_hidden: if fully { 0 } else { hidden_tabs },
                        pinned: tabs().filter(|tab| tab.pinned).count(),
                        hides_active: has_active
                            && !units
                                .iter()
                                .zip(&hidden)
                                .any(|(unit, hidden)| !hidden && is_active(unit)),
                    }));
                    for (unit, hidden) in units.iter().zip(hidden) {
                        self.emit(unit, hidden, &labels, &mut layout);
                    }
                }
            }
        }
        layout
    }

    /// The strip as what can be moved: hidden things too, marked as such.
    pub(super) fn tree(&self) -> Vec<Branch> {
        let folds = Folds::of(self);
        let tab = |tab: usize, hidden: bool| Branch {
            key: ItemKey::Tab(self.tabs[tab].id.clone()),
            hidden,
            open: false,
            children: Vec::new(),
            tab: Some(tab),
        };
        let unit = |unit: &Unit, hidden: bool| match &unit.stack {
            None => tab(unit.members[0], hidden),
            Some(stack) => Branch {
                key: ItemKey::Stack(stack.key.clone()),
                hidden,
                open: self.expanded_stacks.contains(&stack.key),
                children: unit.members.iter().map(|at| tab(*at, hidden)).collect(),
                tab: None,
            },
        };
        let nodes = self.nodes();
        let branches = nodes.iter().map(|node| match node {
            Node::Unit(one) => unit(one, false),
            Node::Group(name, units) => Branch {
                key: ItemKey::Group(name.clone()),
                hidden: false,
                open: true,
                children: units
                    .iter()
                    .map(|one| unit(one, folds.hides(name, &one.members)))
                    .collect(),
                tab: None,
            },
        });
        branches.collect()
    }

    /// The strip as a tree. A group or a stack sits where its first member is.
    fn nodes(&self) -> Vec<Node> {
        let group_of: Vec<Option<String>> = self
            .tabs
            .iter()
            .map(|tab| tab.group.as_deref().and_then(group_name))
            .collect();
        let key_of = |at: usize| -> Option<(String, &String)> {
            let family = self.tabs[at].family.as_ref();
            let family = family.filter(|family| self.stacking && !family.is_empty())?;
            Some((stack_key(group_of[at].as_deref(), family), family))
        };
        // One worktree on its own is a tab.
        let mut sizes: HashMap<String, usize> = HashMap::new();
        for at in 0..self.tabs.len() {
            if let Some((key, _)) = key_of(at) {
                *sizes.entry(key).or_default() += 1;
            }
        }

        let mut nodes: Vec<Node> = Vec::new();
        for (at, tab) in self.tabs.iter().enumerate() {
            let stack = key_of(at).filter(|(key, _)| sizes[key] >= 2);
            let is_stack = |unit: &Unit| match (&unit.stack, &stack) {
                (Some(there), Some((key, _))) => there.key == *key,
                _ => false,
            };
            let new_unit = || Unit {
                members: vec![at],
                stack: stack.as_ref().map(|(key, family)| PendingStack {
                    key: key.clone(),
                    family: (*family).clone(),
                    root: tab
                        .family_root
                        .as_deref()
                        .and_then(normalize_repo_path)
                        .unwrap_or_else(|| tab.path.clone()),
                }),
            };
            let Some(group) = &group_of[at] else {
                let joined = nodes.iter_mut().find_map(|node| match node {
                    Node::Unit(unit) if is_stack(unit) => Some(unit),
                    _ => None,
                });
                match joined {
                    Some(unit) => unit.members.push(at),
                    None => nodes.push(Node::Unit(new_unit())),
                }
                continue;
            };
            let units = nodes.iter_mut().find_map(|node| match node {
                Node::Group(name, units) if name == group => Some(units),
                _ => None,
            });
            match units {
                None => nodes.push(Node::Group(group.clone(), vec![new_unit()])),
                Some(units) => match units.iter_mut().find(|unit| is_stack(unit)) {
                    Some(unit) => unit.members.push(at),
                    None => units.push(new_unit()),
                },
            }
        }
        nodes
    }

    fn emit(
        &self,
        unit: &Unit,
        hidden: bool,
        labels: &HashMap<String, String>,
        layout: &mut StripLayout,
    ) {
        layout.order.extend(&unit.members);
        let Some(stack) = &unit.stack else {
            layout.stops.extend(&unit.members);
            if !hidden {
                let tabs = unit.members.iter();
                let tabs = tabs.map(|tab| StripItem::Tab {
                    tab: *tab,
                    stack: None,
                });
                layout.items.extend(tabs);
            }
            return;
        };
        let find = |test: &dyn Fn(&RepoTab) -> bool| {
            let mut members = unit.members.iter().copied();
            members.find(|member| test(&self.tabs[*member]))
        };
        layout.stacks.push(stack.key.clone());
        let last_used = self.last_used.get(&stack.family);
        let root = self.identity(&stack.root);
        let current = find(&|tab| tab.active)
            .or_else(|| find(&|tab| Some(&tab.id) == last_used))
            .or_else(|| find(&|tab| self.identity(&tab.path) == root))
            .unwrap_or(unit.members[0]);
        let expanded = self.expanded_stacks.contains(&stack.key);
        if expanded {
            layout.stops.extend(&unit.members);
        } else {
            layout.stops.push(current);
        }
        if hidden {
            return;
        }
        let tabs = || unit.members.iter().map(|tab| &self.tabs[*tab]);
        layout.items.push(StripItem::Stack(StackHead {
            key: stack.key.clone(),
            root: stack.root.clone(),
            label: labels
                .get(&stack.root)
                .cloned()
                .unwrap_or_else(|| family_name(&stack.root)),
            members: unit.members.clone(),
            current,
            expanded,
            has_active: tabs().any(|tab| tab.active),
            dirty: tabs().any(|tab| tab.dirty),
            conflicts: tabs().map(|tab| tab.conflicts).sum(),
            terminals: tabs().map(|tab| tab.terminals).sum(),
        }));
        if expanded {
            let members = unit.members.iter();
            layout.items.extend(members.map(|tab| StripItem::Tab {
                tab: *tab,
                stack: Some(stack.key.clone()),
            }));
        }
    }
}

impl StripLayout {
    pub fn key(&self, state: &StripState, at: usize) -> Option<ItemKey> {
        Some(match self.items.get(at)? {
            StripItem::Group(group) => ItemKey::Group(group.name.clone()),
            StripItem::Stack(stack) => ItemKey::Stack(stack.key.clone()),
            StripItem::Tab { tab, .. } => ItemKey::Tab(state.tabs[*tab].id.clone()),
        })
    }

    pub fn position(&self, state: &StripState, key: &ItemKey) -> Option<usize> {
        (0..self.items.len()).find(|at| self.key(state, *at).as_ref() == Some(key))
    }

    /// The item that shows the active tab: its own, else its folded stack,
    /// else the group that hides it.
    pub fn active_item(&self, state: &StripState) -> Option<usize> {
        let active = state.active()?;
        let find = |test: &dyn Fn(&StripItem) -> bool| self.items.iter().position(test);
        find(&|item| matches!(item, StripItem::Tab { tab, .. } if *tab == active))
            .or_else(|| find(&|item| matches!(item, StripItem::Stack(stack) if stack.has_active)))
            .or_else(|| find(&|item| matches!(item, StripItem::Group(group) if group.hides_active)))
    }
}

/// `String.prototype.trim`, which also takes a byte order mark.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| c < '\u{20}' || c == '\u{7f}')
}

/// A usable group name, or `None`.
pub fn group_name(raw: &str) -> Option<String> {
    let trimmed = js_trim(raw);
    if trimmed.is_empty() || has_control(trimmed) {
        return None;
    }
    let mut units = 0;
    let end = trimmed.char_indices().find_map(|(at, c)| {
        units += c.len_utf16();
        (units > MAX_GROUP_NAME_LENGTH).then_some(at)
    });
    let clamped = js_trim(&trimmed[..end.unwrap_or(trimmed.len())]);
    (!clamped.is_empty()).then(|| clamped.to_string())
}

/// One spelling per path: forward slashes, no `.` or `..`, no trailing slash.
pub fn normalize_repo_path(raw: &str) -> Option<String> {
    let trimmed = js_trim(raw);
    if trimmed.is_empty() || has_control(trimmed) {
        return None;
    }
    let value = trimmed.replace('\\', "/");
    let (is_unc, rest) = match value.strip_prefix("//") {
        Some(rest) => (true, rest),
        None => (false, value.as_str()),
    };
    // Nothing but slashes is a bare root, which is no repository.
    if rest.chars().all(|c| c == '/') {
        return None;
    }
    let lead = match (is_unc, rest.starts_with('/')) {
        (true, _) => "//",
        (false, true) => "/",
        (false, false) => "",
    };
    let names: Vec<&str> = rest.split('/').collect();
    let is_drive =
        |name: &str| matches!(name.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic());
    // How many leading names are the root itself.
    let root_names = match lead {
        "//" => 2,
        "" if is_drive(names[0]) => 1,
        _ => 0,
    };
    let mut kept: Vec<&str> = Vec::new();
    for name in names {
        match name {
            "" | "." => {}
            ".." => {
                if kept.len() > root_names && kept.last() != Some(&"..") {
                    kept.pop();
                } else if lead.is_empty() && root_names == 0 {
                    kept.push(name);
                }
            }
            _ => kept.push(name),
        }
    }
    Some(match (kept.is_empty(), lead) {
        (true, "") => ".".to_string(),
        _ => format!("{lead}{}", kept.join("/")),
    })
}

fn segments(path: &str) -> Vec<String> {
    let path = normalize_repo_path(path).unwrap_or_default();
    let names = path
        .split('/')
        .filter(|name| !name.is_empty() && *name != ".");
    names.map(str::to_string).collect()
}

fn display_name(path: &str) -> String {
    let last = segments(path).pop();
    last.or_else(|| normalize_repo_path(path))
        .unwrap_or_else(|| "repo".to_string())
}

/// The last name of each path, with as many of its parents as it takes to tell
/// apart those that share it. Paths that are the same are left out.
pub fn disambiguate_labels(paths: &[&str]) -> HashMap<String, String> {
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for path in paths {
        let name = display_name(path);
        match groups.iter_mut().find(|(there, _)| *there == name) {
            Some((_, group)) => group.push(path),
            None => groups.push((name, vec![path])),
        }
    }
    let mut labels = HashMap::new();
    for (name, mut pending) in groups {
        if let [only] = pending[..] {
            labels.insert(only.to_string(), name);
            continue;
        }
        let mut claimed = HashSet::new();
        for depth in 2.. {
            let mut by_label: Vec<(String, Vec<&str>)> = Vec::new();
            for path in &pending {
                let names = segments(path);
                let label = names[names.len().saturating_sub(depth)..].join("/");
                match by_label.iter_mut().find(|(there, _)| *there == label) {
                    Some((_, group)) => group.push(path),
                    None => by_label.push((label, vec![path])),
                }
            }
            pending = Vec::new();
            for (label, group) in by_label {
                match group[..] {
                    [only] if !claimed.contains(&label) => {
                        labels.insert(only.to_string(), label.clone());
                        claimed.insert(label);
                    }
                    _ => pending.extend(group),
                }
            }
            if pending.iter().all(|path| segments(path).len() <= depth) {
                break;
            }
        }
    }
    labels
}

/// What a repository is called: its directory, without a bare one's `.git`.
fn family_name(root: &str) -> String {
    let name = display_name(root);
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(end) if cut > 0 && end.eq_ignore_ascii_case(".git") => name[..cut].to_string(),
        _ => name,
    }
}

/// One label per repository, told apart as tab labels are.
pub fn family_labels(roots: &[&str]) -> HashMap<String, String> {
    let mut seen = HashSet::new();
    let unique: Vec<&str> = roots.iter().copied().filter(|r| seen.insert(*r)).collect();
    let widened = disambiguate_labels(&unique);
    let label = |root: &str| match widened.get(root) {
        Some(label) if *label != display_name(root) => label.clone(),
        _ => family_name(root),
    };
    let labels = unique.iter().map(|root| (root.to_string(), label(root)));
    labels.collect()
}

/// The family key and root for the common Git directory every checkout of a
/// repository shares; `None` when it is unknown.
pub fn family_of(common_dir: &str, case_insensitive: bool) -> Option<(String, String)> {
    let dir = normalize_repo_path(common_dir)?;
    let key = if case_insensitive {
        dir.to_lowercase()
    } else {
        dir.clone()
    };
    let is_dot_git = segments(&dir).len() >= 2
        && dir
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"));
    let root = if is_dot_git {
        normalize_repo_path(&dir[..dir.len() - ".git".len()])
    } else {
        None
    };
    Some((key, root.unwrap_or(dir)))
}
