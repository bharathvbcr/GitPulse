// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Moving, grouping, colouring and closing tabs. Moves follow
//! `src/lib/repos/stripNav.ts` and the edits `tabModel.ts`: what a move works
//! on is what the strip shows, so a folded stack moves as one.

use super::color::TabColor;
use super::model::{group_name, ItemKey, RepoTab, StripState};

/// What a person asked for. Whoever holds the open repositories answers with
/// new state; [`StripState::apply`] is the answer unless there is more to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoTabsEvent {
    Activate {
        id: String,
    },
    Close {
        ids: Vec<String>,
        /// The tab to show if the active one goes.
        keep: Option<String>,
    },
    SetGroupOpen {
        group: String,
        open: bool,
    },
    SetAllGroupsOpen {
        open: bool,
    },
    SetStackOpen {
        key: String,
        open: bool,
    },
    /// A new order, and the group that the moved tabs go into with it.
    Arrange {
        order: Vec<String>,
        regroup: Option<(Vec<String>, Option<String>)>,
    },
    SetGroup {
        ids: Vec<String>,
        group: Option<String>,
    },
    RenameGroup {
        from: String,
        to: String,
    },
    SetPinned {
        id: String,
        pinned: bool,
    },
    SetColor {
        id: String,
        color: Option<TabColor>,
    },
    SetGroupColor {
        group: String,
        color: Option<TabColor>,
    },
}

/// A thing on the strip and what is under it.
#[derive(Clone)]
pub(super) struct Branch {
    pub key: ItemKey,
    /// A collapse keeps it off the strip.
    pub hidden: bool,
    /// Its parts can be moved one by one: a group's, and an unfolded stack's.
    pub open: bool,
    pub children: Vec<Branch>,
    /// The tab, for a branch that is one.
    pub tab: Option<usize>,
}

/// Where a dropped unit goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropPlan {
    /// Every tab's id, in the new order.
    pub order: Vec<String>,
    /// Set when the unit also changes group; `Some(None)` leaves its group.
    pub group: Option<Option<String>>,
}

struct Place {
    /// Indexes from the top of the tree; the last is among its siblings.
    path: Vec<usize>,
    group: Option<String>,
    stack: Option<String>,
}

impl Place {
    fn index(&self) -> usize {
        *self.path.last().expect("a place has an index")
    }

    fn parent(&self) -> &[usize] {
        &self.path[..self.path.len() - 1]
    }
}

fn leaves(branch: &Branch, into: &mut Vec<usize>) {
    into.extend(branch.tab);
    for child in &branch.children {
        leaves(child, into);
    }
}

fn siblings<'a>(tree: &'a [Branch], parent: &[usize]) -> &'a [Branch] {
    parent
        .iter()
        .fold(tree, |list, at| list[*at].children.as_slice())
}

fn siblings_mut<'a>(tree: &'a mut Vec<Branch>, parent: &[usize]) -> &'a mut Vec<Branch> {
    parent.iter().fold(tree, |list, at| &mut list[*at].children)
}

fn locate(tree: &[Branch], key: &ItemKey) -> Option<Place> {
    for (at, branch) in tree.iter().enumerate() {
        if branch.key == *key {
            return Some(Place {
                path: vec![at],
                group: None,
                stack: None,
            });
        }
        if !branch.open {
            continue;
        }
        if let Some(mut place) = locate(&branch.children, key) {
            place.path.insert(0, at);
            match &branch.key {
                ItemKey::Group(name) => place.group = Some(name.clone()),
                ItemKey::Stack(key) => place.stack = Some(key.clone()),
                ItemKey::Tab(_) => {}
            }
            return Some(place);
        }
    }
    None
}

impl StripState {
    /// Does what was asked. A request about a tab that has gone does nothing.
    pub fn apply(&mut self, event: &RepoTabsEvent) {
        match event {
            RepoTabsEvent::Activate { id } => self.activate(id),
            RepoTabsEvent::Close { ids, keep } => self.close(ids, keep.as_deref()),
            RepoTabsEvent::SetGroupOpen { group, open } => self.set_group_open(group, *open),
            RepoTabsEvent::SetAllGroupsOpen { open } => {
                for group in self.groups() {
                    self.set_group_open(&group, *open);
                }
            }
            RepoTabsEvent::SetStackOpen { key, open } => self.set_stack_open(key, *open),
            RepoTabsEvent::Arrange { order, regroup } => {
                // Refused as a whole when it was made for another strip.
                if self.arrange(order) {
                    if let Some((ids, group)) = regroup {
                        self.set_group(ids, group.as_deref());
                    }
                }
            }
            RepoTabsEvent::SetGroup { ids, group } => self.set_group(ids, group.as_deref()),
            RepoTabsEvent::RenameGroup { from, to } => self.rename_group(from, to),
            RepoTabsEvent::SetPinned { id, pinned } => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.pinned = *pinned;
                }
            }
            RepoTabsEvent::SetColor { id, color } => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.color = *color;
                }
            }
            RepoTabsEvent::SetGroupColor { group, color } => self.set_group_color(group, *color),
        }
    }

    fn ids(&self, tabs: &[usize]) -> Vec<String> {
        tabs.iter().map(|tab| self.tabs[*tab].id.clone()).collect()
    }

    fn order_of(tree: &[Branch]) -> Vec<usize> {
        let mut order = Vec::new();
        tree.iter().for_each(|branch| leaves(branch, &mut order));
        order
    }

    fn reordered(&self, mut tree: Vec<Branch>, place: &Place, to: usize) -> Option<Vec<String>> {
        let before = Self::order_of(&tree);
        let list = siblings_mut(&mut tree, place.parent());
        let to = to.min(list.len() - 1);
        let moved = list.remove(place.index());
        list.insert(to, moved);
        let after = Self::order_of(&tree);
        (before != after).then(|| self.ids(&after))
    }

    /// The sibling index a step lands on. What a person sees steps over what a
    /// collapse hides, so that every move changes the strip.
    fn step(tree: &[Branch], place: &Place, right: bool) -> Option<usize> {
        let list = siblings(tree, place.parent());
        let from = place.index();
        let visible_only = !list[from].hidden;
        let lands = |at: &usize| !visible_only || !list[*at].hidden;
        if right {
            (from + 1..list.len()).find(lands)
        } else {
            (0..from).rev().find(lands)
        }
    }

    /// The new order after one step among its neighbours, or `None` at the end.
    pub fn moved_by(&self, key: &ItemKey, right: bool) -> Option<Vec<String>> {
        let tree = self.tree();
        let place = locate(&tree, key)?;
        let to = Self::step(&tree, &place, right)?;
        self.reordered(tree, &place, to)
    }

    pub fn can_move(&self, key: &ItemKey, right: bool) -> bool {
        let tree = self.tree();
        locate(&tree, key).is_some_and(|place| Self::step(&tree, &place, right).is_some())
    }

    /// The new order with it first or last among its neighbours.
    pub fn moved_to_edge(&self, key: &ItemKey, last: bool) -> Option<Vec<String>> {
        let tree = self.tree();
        let place = locate(&tree, key)?;
        self.reordered(tree, &place, if last { usize::MAX } else { 0 })
    }

    /// The tabs a unit carries.
    pub fn tabs_under(&self, key: &ItemKey) -> Vec<String> {
        let tree = self.tree();
        let Some(place) = locate(&tree, key) else {
            return Vec::new();
        };
        let mut tabs = Vec::new();
        leaves(&siblings(&tree, place.parent())[place.index()], &mut tabs);
        self.ids(&tabs)
    }

    /// The group a unit is in, or `None` when it is not on the strip.
    pub fn group_under(&self, key: &ItemKey) -> Option<Option<String>> {
        locate(&self.tree(), key).map(|place| place.group)
    }

    /// Where `source` lands when it is dropped on one half of `target`. `None`
    /// when nothing would change, or for a checkout dragged into or out of its
    /// repository's stack within one group.
    pub fn plan_drop(&self, source: &ItemKey, target: &ItemKey, before: bool) -> Option<DropPlan> {
        let is_unit = |key: &ItemKey| !matches!(key, ItemKey::Group(_));
        if !is_unit(source) || !is_unit(target) {
            return None;
        }
        let tree = self.tree();
        let (from, to) = (locate(&tree, source)?, locate(&tree, target)?);
        if from.path == to.path {
            return None;
        }
        if from.stack != to.stack && (to.stack.is_some() || from.group == to.group) {
            return None;
        }
        if from.parent() == to.parent() {
            let mut at = to.index() + usize::from(!before);
            at -= usize::from(at > from.index());
            let order = self.reordered(tree, &from, at)?;
            return Some(DropPlan { order, group: None });
        }

        let under = |place: &Place| {
            let mut tabs = Vec::new();
            leaves(&siblings(&tree, place.parent())[place.index()], &mut tabs);
            tabs
        };
        let (moving, target) = (under(&from), under(&to));
        let old = Self::order_of(&tree);
        let mut order: Vec<usize> = old
            .iter()
            .copied()
            .filter(|tab| !moving.contains(tab))
            .collect();
        let anchor = if before {
            target.first()
        } else {
            target.last()
        }?;
        let at = order.iter().position(|tab| tab == anchor)? + usize::from(!before);
        order.splice(at..at, moving);
        let regroups = from.group != to.group;
        (regroups || order != old).then(|| DropPlan {
            order: self.ids(&order),
            group: regroups.then_some(to.group),
        })
    }

    /// Puts the tabs in this order. An order that is not exactly the open tabs
    /// is refused, so a plan made for an older strip cannot lose one.
    pub fn arrange(&mut self, order: &[String]) -> bool {
        if order.len() != self.tabs.len() {
            return false;
        }
        let mut old: Vec<Option<RepoTab>> = self.tabs.iter().cloned().map(Some).collect();
        let mut tabs = Vec::with_capacity(old.len());
        for id in order {
            let found = old
                .iter_mut()
                .find(|tab| tab.as_ref().is_some_and(|tab| tab.id == *id));
            match found.and_then(Option::take) {
                Some(tab) => tabs.push(tab),
                None => return false,
            }
        }
        self.tabs = tabs;
        true
    }

    pub fn tab_mut(&mut self, id: &str) -> Option<&mut RepoTab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// Moves tabs into a group, or out of theirs. The group opens, so that
    /// they are still on the strip.
    pub fn set_group(&mut self, ids: &[String], group: Option<&str>) {
        let group = group.and_then(group_name);
        for tab in &mut self.tabs {
            if ids.contains(&tab.id) {
                tab.group.clone_from(&group);
            }
        }
        if let Some(group) = &group {
            self.set_group_open(group, true);
        }
        self.drop_dead_groups();
    }

    /// Renames a group. It takes its colour along, unless the group it joins
    /// has one.
    pub fn rename_group(&mut self, from: &str, to: &str) {
        let (Some(from), Some(to)) = (group_name(from), group_name(to)) else {
            return;
        };
        if from == to {
            return;
        }
        for tab in &mut self.tabs {
            if tab.group.as_deref().and_then(group_name).as_ref() == Some(&from) {
                tab.group = Some(to.clone());
            }
        }
        for groups in [
            &mut self.collapsed_groups,
            &mut self.inactive_collapsed_groups,
            &mut self.expanded_groups,
        ] {
            if groups.remove(&from) {
                groups.insert(to.clone());
            }
        }
        if let Some(color) = self.group_colors.remove(&from) {
            self.group_colors.entry(to).or_insert(color);
        }
        self.drop_dead_groups();
    }

    pub fn tabs_in(&self, group: &str) -> Vec<String> {
        let in_group =
            |tab: &&RepoTab| tab.group.as_deref().and_then(group_name).as_deref() == Some(group);
        let tabs = self.tabs.iter().filter(in_group);
        tabs.map(|tab| tab.id.clone()).collect()
    }

    /// The groups that have tabs, in strip order.
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = Vec::new();
        for name in self.tabs.iter().filter_map(|tab| tab.group.as_deref()) {
            let name = group_name(name);
            groups.extend(name.filter(|name| !groups.contains(name)));
        }
        groups
    }

    pub fn set_group_color(&mut self, group: &str, color: Option<TabColor>) {
        match color {
            Some(color) if self.groups().iter().any(|name| name == group) => {
                self.group_colors.insert(group.to_string(), color);
            }
            Some(_) => {}
            None => {
                self.group_colors.remove(group);
            }
        }
    }

    /// The colour a tab is drawn in: its own, else its group's.
    pub fn color_of(&self, tab: &RepoTab) -> Option<TabColor> {
        let group = || tab.group.as_deref().and_then(group_name);
        tab.color
            .or_else(|| self.group_colors.get(&group()?).copied())
    }

    /// Closes tabs. When the active one goes, `keep` takes its place if it is
    /// open, else the tab that is now where the active one was, or the last.
    pub fn close(&mut self, ids: &[String], keep: Option<&str>) {
        let active = self.active();
        let closing = |tab: &RepoTab| ids.contains(&tab.id);
        let next = active.filter(|at| closing(&self.tabs[*at])).and_then(|at| {
            let open = |tab: &&RepoTab| !closing(tab);
            let mut kept = self.tabs.iter().filter(open);
            kept.clone()
                .find(|tab| Some(tab.id.as_str()) == keep)
                .or_else(|| self.tabs[at..].iter().find(open))
                .or_else(|| kept.next_back())
                .map(|tab| tab.id.clone())
        });
        self.tabs.retain(|tab| !ids.contains(&tab.id));
        if let Some(next) = next {
            self.activate(&next);
        }
        self.drop_dead_groups();
        self.relabel();
    }

    /// A group with no tabs is gone, with its colour and its collapse.
    fn drop_dead_groups(&mut self) {
        let live = self.groups();
        let is_live = |name: &String| group_name(name).is_some_and(|name| live.contains(&name));
        self.collapsed_groups.retain(is_live);
        self.inactive_collapsed_groups.retain(is_live);
        self.expanded_groups.retain(is_live);
        self.group_colors.retain(|name, _| is_live(name));
    }
}
