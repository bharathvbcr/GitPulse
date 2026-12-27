// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Editor groups: up to three tab strips side by side, as in VS Code.
//!
//! Preview, pin and dirty rules match `src/lib/files/editorTabs.ts`: browsing
//! reuses one preview tab per group, and a preview that owns unsaved work is
//! pinned instead of replaced. State transitions only; drafts and widths in
//! pixels belong to the host, which says which paths are dirty.

use serde::{Deserialize, Serialize};

pub const MAX_GROUPS: usize = 3;
/// Closed tabs kept for "Reopen closed editor". Older ones are counted in
/// [`EditorGroups::forgotten_closed`].
pub const MAX_CLOSED_TABS: usize = 50;
/// Smallest share of the width a resize may leave a group.
pub const MIN_FRACTION: f64 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TabKind {
    File,
    Diff,
}

/// A tab's identity: a file and its diff are two tabs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabKey {
    pub path: String,
    pub kind: TabKind,
}

impl TabKey {
    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: TabKind::File,
        }
    }

    pub fn diff(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: TabKind::Diff,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tab {
    pub key: TabKey,
    pub preview: bool,
}

impl Tab {
    /// Final path segment, for the tab label.
    pub fn name(&self) -> &str {
        let path = &self.key.path;
        path.rsplit(['/', '\\']).next().unwrap_or(path)
    }
}

/// Stable for a group's lifetime, unlike its position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct GroupId(u64);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EditorGroup {
    id: GroupId,
    tabs: Vec<Tab>,
    active: Option<TabKey>,
    fraction: f64,
}

impl EditorGroup {
    fn new(id: GroupId, fraction: f64) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: None,
            fraction,
        }
    }

    pub fn id(&self) -> GroupId {
        self.id
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active(&self) -> Option<&TabKey> {
        self.active.as_ref()
    }

    /// Share of the editor area's width; all groups sum to 1.
    pub fn fraction(&self) -> f64 {
        self.fraction
    }

    pub fn position(&self, key: &TabKey) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.key == *key)
    }

    /// Adds a pinned tab, or pins the one already here, and activates it.
    fn put_pinned(&mut self, key: TabKey, index: Option<usize>) {
        match self.position(&key) {
            Some(at) => self.tabs[at].preview = false,
            None => {
                let at = index.unwrap_or(self.tabs.len()).min(self.tabs.len());
                self.tabs.insert(
                    at,
                    Tab {
                        key: key.clone(),
                        preview: false,
                    },
                );
            }
        }
        self.active = Some(key);
    }

    /// Removes a tab and activates its neighbour if it was the active one.
    fn take(&mut self, key: &TabKey) -> Option<usize> {
        let at = self.position(key)?;
        self.tabs.remove(at);
        if self.active.as_ref() == Some(key) {
            self.active = self
                .tabs
                .get(at.min(self.tabs.len().saturating_sub(1)))
                .map(|tab| tab.key.clone());
        }
        Some(at)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ClosedTab {
    key: TabKey,
    group: GroupId,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitError {
    /// Already at [`MAX_GROUPS`].
    TooManyGroups,
    /// No such group, or nothing open in it to show in the new one.
    NothingToSplit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EditorGroups {
    groups: Vec<EditorGroup>,
    active: GroupId,
    next_id: u64,
    closed: Vec<ClosedTab>,
    forgotten_closed: usize,
}

impl Default for EditorGroups {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorGroups {
    pub fn new() -> Self {
        Self {
            groups: vec![EditorGroup::new(GroupId(0), 1.0)],
            active: GroupId(0),
            next_id: 1,
            closed: Vec::new(),
            forgotten_closed: 0,
        }
    }

    /// Left to right. Never empty: the last group stays when its tabs go.
    pub fn groups(&self) -> &[EditorGroup] {
        &self.groups
    }

    pub fn group(&self, id: GroupId) -> Option<&EditorGroup> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn active_group(&self) -> &EditorGroup {
        &self.groups[self.active_index()]
    }

    fn index(&self, id: GroupId) -> Option<usize> {
        self.groups.iter().position(|group| group.id == id)
    }

    fn active_index(&self) -> usize {
        self.index(self.active).unwrap_or(0)
    }

    pub fn focus(&mut self, id: GroupId) -> bool {
        let found = self.index(id).is_some();
        if found {
            self.active = id;
        }
        found
    }

    /// Single-click: show `key` in the active group's preview tab.
    pub fn open_preview(&mut self, key: TabKey, is_dirty: impl Fn(&str) -> bool) {
        if key.path.is_empty() {
            return;
        }
        let index = self.active_index();
        let group = &mut self.groups[index];
        // Pinned first, so browsing can never throw away unsaved work.
        for tab in &mut group.tabs {
            if tab.preview && is_dirty(&tab.key.path) {
                tab.preview = false;
            }
        }
        if group.position(&key).is_none() {
            let tab = Tab {
                key: key.clone(),
                preview: true,
            };
            match group.tabs.iter().position(|tab| tab.preview) {
                Some(at) => group.tabs[at] = tab,
                None => group.tabs.push(tab),
            }
        }
        group.active = Some(key);
    }

    /// Double-click: open `key` in the active group in a tab of its own.
    pub fn open_pinned(&mut self, key: TabKey) {
        if key.path.is_empty() {
            return;
        }
        let index = self.active_index();
        self.groups[index].put_pinned(key, None);
    }

    /// Pins a tab without changing what is active.
    pub fn pin(&mut self, id: GroupId, key: &TabKey) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        let group = &mut self.groups[index];
        match group.position(key) {
            Some(at) if group.tabs[at].preview => {
                group.tabs[at].preview = false;
                true
            }
            _ => false,
        }
    }

    /// Focuses the group and shows an open tab, leaving its preview state.
    pub fn activate(&mut self, id: GroupId, key: &TabKey) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        let group = &mut self.groups[index];
        if group.position(key).is_none() {
            return false;
        }
        group.active = Some(key.clone());
        self.active = id;
        true
    }

    /// Moves a tab within its group. Dragging a preview tab pins it.
    pub fn reorder(&mut self, id: GroupId, key: &TabKey, to: usize) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        let group = &mut self.groups[index];
        let Some(from) = group.position(key) else {
            return false;
        };
        let to = to.min(group.tabs.len() - 1);
        if from == to {
            return false;
        }
        let mut tab = group.tabs.remove(from);
        tab.preview = false;
        group.tabs.insert(to, tab);
        true
    }

    /// Moves a tab to another group and focuses it there, pinned. If that
    /// group already shows the file, the two become one tab. An emptied source
    /// group is removed.
    pub fn move_tab(
        &mut self,
        from: GroupId,
        key: &TabKey,
        to: GroupId,
        index: Option<usize>,
    ) -> bool {
        if from == to {
            return index.is_some_and(|index| self.reorder(from, key, index));
        }
        if !self.copy_tab(from, key, to, index) {
            return false;
        }
        if let Some(source) = self.index(from) {
            self.groups[source].take(key);
            self.remove_if_empty(source);
        }
        true
    }

    /// Opens a tab in another group too, pinned, and focuses it there.
    pub fn copy_tab(
        &mut self,
        from: GroupId,
        key: &TabKey,
        to: GroupId,
        index: Option<usize>,
    ) -> bool {
        let (Some(source), Some(target)) = (self.index(from), self.index(to)) else {
            return false;
        };
        if source == target || self.groups[source].position(key).is_none() {
            return false;
        }
        self.groups[target].put_pinned(key.clone(), index);
        self.active = to;
        true
    }

    /// Splits a group to the right, showing its active tab in both halves.
    pub fn split(&mut self, id: GroupId) -> Result<GroupId, SplitError> {
        let index = self.index(id).ok_or(SplitError::NothingToSplit)?;
        let key = self.groups[index]
            .active
            .clone()
            .ok_or(SplitError::NothingToSplit)?;
        if self.groups.len() >= MAX_GROUPS {
            return Err(SplitError::TooManyGroups);
        }
        let new_id = GroupId(self.next_id);
        self.next_id += 1;
        let half = self.groups[index].fraction / 2.0;
        self.groups[index].fraction = half;
        let mut group = EditorGroup::new(new_id, half);
        group.put_pinned(key, None);
        self.groups.insert(index + 1, group);
        // Halving a narrow group can go under the minimum a resize respects.
        if half < MIN_FRACTION {
            let even = 1.0 / self.groups.len() as f64;
            for group in &mut self.groups {
                group.fraction = even;
            }
        }
        self.active = new_id;
        Ok(new_id)
    }

    /// Drags the divider right of group `divider` by a share of the width,
    /// stopping at [`MIN_FRACTION`]. Returns the share actually moved.
    pub fn resize(&mut self, divider: usize, delta: f64) -> f64 {
        if divider + 1 >= self.groups.len() || !delta.is_finite() {
            return 0.0;
        }
        let left = self.groups[divider].fraction;
        let right = self.groups[divider + 1].fraction;
        let moved = delta.min(right - MIN_FRACTION).max(MIN_FRACTION - left);
        self.groups[divider].fraction = left + moved;
        self.groups[divider + 1].fraction = right - moved;
        moved
    }

    /// Closes a tab without asking; check [`Self::dirty_paths`] first.
    pub fn close(&mut self, id: GroupId, key: &TabKey) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        let Some(at) = self.groups[index].take(key) else {
            return false;
        };
        self.closed.push(ClosedTab {
            key: key.clone(),
            group: id,
            index: at,
        });
        if self.closed.len() > MAX_CLOSED_TABS {
            self.closed.remove(0);
            self.forgotten_closed += 1;
        }
        self.remove_if_empty(index);
        true
    }

    /// Closes exactly the tabs named. One opened while a save prompt was up is
    /// not among them and survives. Returns how many closed.
    pub fn close_many(&mut self, id: GroupId, keys: &[TabKey]) -> usize {
        // In tab order, so the neighbour that ends up active does not depend
        // on the order the caller listed them.
        let closing: Vec<TabKey> = self.group(id).map_or_else(Vec::new, |group| {
            group
                .tabs
                .iter()
                .filter(|tab| keys.contains(&tab.key))
                .map(|tab| tab.key.clone())
                .collect()
        });
        closing.iter().filter(|key| self.close(id, key)).count()
    }

    /// Among `keys`, the paths whose unsaved work closing would lose. A path
    /// still open in another tab or group keeps its draft, so it is left out.
    pub fn dirty_paths(
        &self,
        id: GroupId,
        keys: &[TabKey],
        is_dirty: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        for tab in self.group(id).map_or(&[][..], EditorGroup::tabs) {
            let path = &tab.key.path;
            if !keys.contains(&tab.key) || paths.contains(path) || !is_dirty(path) {
                continue;
            }
            let open_elsewhere = self.groups.iter().any(|group| {
                group.tabs.iter().any(|other| {
                    other.key.path == *path && (group.id != id || !keys.contains(&other.key))
                })
            });
            if !open_elsewhere {
                paths.push(path.clone());
            }
        }
        paths
    }

    fn remove_if_empty(&mut self, index: usize) {
        if self.groups.len() == 1 || !self.groups[index].tabs.is_empty() {
            return;
        }
        let gone = self.groups.remove(index);
        let heir = index.saturating_sub(1);
        self.groups[heir].fraction += gone.fraction;
        if self.active == gone.id {
            self.active = self.groups[heir].id;
        }
    }

    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    /// Closed tabs dropped because the history was full.
    pub fn forgotten_closed(&self) -> usize {
        self.forgotten_closed
    }

    /// Brings back the last closed tab, where it was if its group still
    /// exists, otherwise in the active group. Skips tabs open there again.
    pub fn reopen_last_closed(&mut self) -> Option<TabKey> {
        while let Some(tab) = self.closed.pop() {
            let (index, at) = match self.index(tab.group) {
                Some(index) => (index, Some(tab.index)),
                None => (self.active_index(), None),
            };
            let group = &mut self.groups[index];
            if group.position(&tab.key).is_some() {
                continue;
            }
            group.put_pinned(tab.key.clone(), at);
            self.active = group.id;
            return Some(tab.key);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(_: &str) -> bool {
        false
    }

    fn f(path: &str) -> TabKey {
        TabKey::file(path)
    }

    fn strip(group: &EditorGroup) -> String {
        group
            .tabs()
            .iter()
            .map(|tab| {
                let mut text = tab.name().to_string();
                if tab.preview {
                    text.push('?');
                }
                if group.active() == Some(&tab.key) {
                    text.push('*');
                }
                text
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn shape(state: &EditorGroups) -> Vec<String> {
        let sum: f64 = state.groups().iter().map(EditorGroup::fraction).sum();
        assert!((sum - 1.0).abs() < 1e-9, "fractions sum to {sum}");
        assert!(state.index(state.active).is_some());
        state.groups().iter().map(strip).collect()
    }

    fn with(paths: &[&str]) -> (EditorGroups, GroupId) {
        let mut state = EditorGroups::new();
        for path in paths {
            state.open_pinned(f(path));
        }
        let id = state.active_group().id();
        (state, id)
    }

    #[test]
    fn browsing_reuses_one_preview_tab_and_never_a_pinned_one() {
        let (mut state, id) = with(&["src/a"]);
        state.open_preview(f("b"), clean);
        state.open_preview(f("c"), clean);
        assert_eq!(shape(&state), ["a c?*"]);
        state.open_preview(f("src/a"), clean);
        assert_eq!(shape(&state), ["a* c?"]);
        assert!(state.pin(id, &f("c")));
        assert!(!state.pin(id, &f("c")));
        assert_eq!(shape(&state), ["a* c"]);
        state.open_preview(f(""), clean);
        state.open_pinned(f(""));
        assert_eq!(shape(&state), ["a* c"]);
    }

    #[test]
    fn a_dirty_preview_is_pinned_instead_of_replaced() {
        let mut state = EditorGroups::new();
        state.open_preview(f("a"), clean);
        state.open_preview(f("b"), |path| path == "a");
        assert_eq!(shape(&state), ["a b?*"]);
    }

    #[test]
    fn a_file_and_its_diff_are_separate_tabs() {
        let (mut state, id) = with(&["a"]);
        state.open_pinned(TabKey::diff("a"));
        assert_eq!(state.active_group().tabs().len(), 2);
        assert!(state.close(id, &f("a")));
        assert_eq!(state.active_group().active(), Some(&TabKey::diff("a")));
    }

    #[test]
    fn closing_the_active_tab_activates_its_neighbour() {
        let (mut state, id) = with(&["a", "b", "c"]);
        state.activate(id, &f("b"));
        state.close(id, &f("b"));
        assert_eq!(shape(&state), ["a c*"]);
        state.close(id, &f("c"));
        assert_eq!(shape(&state), ["a*"]);
        assert!(!state.close(id, &f("zzz")));
        state.close(id, &f("a"));
        assert_eq!(shape(&state), [""], "the only group stays");
    }

    #[test]
    fn splitting_stops_at_three_and_shares_the_width() {
        let mut state = EditorGroups::new();
        let first = state.active_group().id();
        assert_eq!(state.split(first), Err(SplitError::NothingToSplit));
        state.open_preview(f("a"), clean);
        let second = state.split(first).unwrap();
        assert_eq!(shape(&state), ["a?*", "a*"]);
        assert_eq!(state.active_group().id(), second);
        state.split(second).unwrap();
        assert_eq!(state.split(second), Err(SplitError::TooManyGroups));
        assert_eq!(shape(&state).len(), MAX_GROUPS);
    }

    #[test]
    fn resizing_and_splitting_respect_the_minimum_width() {
        let (mut state, first) = with(&["a"]);
        state.split(first).unwrap();
        assert!((state.resize(0, 0.9) - 0.35).abs() < 1e-9);
        assert!((state.resize(0, -9.0) + 0.70).abs() < 1e-9);
        assert!((state.groups()[0].fraction() - MIN_FRACTION).abs() < 1e-9);
        assert_eq!(state.resize(1, 0.1), 0.0);
        assert_eq!(state.resize(0, f64::NAN), 0.0);
        state.split(first).unwrap();
        assert!(state
            .groups()
            .iter()
            .all(|group| group.fraction() >= MIN_FRACTION));
        shape(&state);
    }

    #[test]
    fn moving_the_last_tab_removes_the_source_group() {
        let (mut state, first) = with(&["a", "b"]);
        let second = state.split(first).unwrap();
        assert!(state.move_tab(second, &f("b"), first, Some(0)));
        // Already open there: one tab, not two.
        assert_eq!(shape(&state), ["a b*"]);
        assert_eq!(state.active_group().id(), first);
        assert!(!state.move_tab(first, &f("a"), second, None));
    }

    #[test]
    fn moving_and_copying_pin_and_land_where_asked() {
        let (mut state, first) = with(&["a", "b"]);
        let second = state.split(first).unwrap();
        state.focus(first);
        state.open_preview(f("p"), clean);
        assert!(state.copy_tab(first, &f("a"), second, Some(0)));
        assert_eq!(shape(&state), ["a b p?*", "a* b"]);
        assert!(state.move_tab(first, &f("p"), second, Some(1)));
        assert_eq!(shape(&state), ["a b*", "a p* b"]);
        assert!(!state.copy_tab(first, &f("zzz"), second, None));
        assert!(!state.copy_tab(first, &f("a"), first, None));
    }

    #[test]
    fn reordering_pins_and_clamps() {
        let (mut state, id) = with(&["a", "b"]);
        state.open_preview(f("c"), clean);
        assert!(state.reorder(id, &f("c"), 0));
        assert_eq!(shape(&state), ["c* a b"]);
        assert!(state.reorder(id, &f("c"), 99));
        assert_eq!(shape(&state), ["a b c*"]);
        assert!(!state.reorder(id, &f("c"), 2));
    }

    #[test]
    fn a_closed_group_hands_its_width_to_the_neighbour_left_of_it() {
        let (mut state, first) = with(&["a"]);
        let second = state.split(first).unwrap();
        state.close(second, &f("a"));
        assert_eq!(shape(&state), ["a*"]);
        assert_eq!(state.active_group().id(), first);
        let second = state.split(first).unwrap();
        state.close(first, &f("a"));
        assert_eq!(state.active_group().id(), second);
        shape(&state);
    }

    #[test]
    fn reopening_restores_position_and_survives_a_removed_group() {
        let (mut state, first) = with(&["a", "b", "c"]);
        state.close(first, &f("b"));
        assert_eq!(state.reopen_last_closed(), Some(f("b")));
        assert_eq!(shape(&state), ["a b* c"]);
        let second = state.split(first).unwrap();
        state.open_pinned(f("d"));
        state.close(second, &f("d"));
        state.close(second, &f("b"));
        // `b` is still open in the surviving group, so `d` is what comes back.
        assert_eq!(state.reopen_last_closed(), Some(f("d")));
        assert_eq!(shape(&state), ["a b c d*"]);
        assert_eq!(state.reopen_last_closed(), None);
    }

    #[test]
    fn the_closed_history_is_bounded_and_says_so() {
        let mut state = EditorGroups::new();
        let id = state.active_group().id();
        for n in 0..MAX_CLOSED_TABS + 3 {
            state.open_pinned(f(&n.to_string()));
            state.close(id, &f(&n.to_string()));
        }
        assert_eq!(state.forgotten_closed(), 3);
        let mut reopened = 0;
        while state.reopen_last_closed().is_some() {
            reopened += 1;
        }
        assert_eq!(reopened, MAX_CLOSED_TABS);
    }

    #[test]
    fn close_many_spares_tabs_opened_meanwhile() {
        let (mut state, id) = with(&["a", "b"]);
        let captured = [f("b"), f("a"), f("gone")];
        state.open_pinned(f("late"));
        assert_eq!(state.close_many(id, &captured), 2);
        assert_eq!(shape(&state), ["late*"]);
    }

    #[test]
    fn only_work_that_would_be_lost_is_reported_dirty() {
        let (mut state, first) = with(&["a", "b", "clean"]);
        let dirty = |path: &str| path != "clean";
        let all = [f("clean"), f("b"), f("a")];
        assert_eq!(state.dirty_paths(first, &all, dirty), ["a", "b"]);
        state.activate(first, &f("a"));
        state.split(first).unwrap();
        assert_eq!(state.dirty_paths(first, &all, dirty), ["b"]);
    }
}
