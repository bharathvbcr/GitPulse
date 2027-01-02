// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The open files: what each close takes, and how tabs are kept for the next
//! start. The groups themselves are `waylode_explorer::groups`.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use waylode_explorer::groups::{EditorGroup, EditorGroups, TabKey, TabKind, MAX_GROUPS};
use waylode_gpui_views::kit::Prefs;

/// The key and the shape the Svelte app keeps its open files in.
pub const TABS_PREF: &str = "gitpulse_editor_tabs_v1";
pub const MAX_KEPT_TABS: usize = 40;
pub const MAX_KEPT_REPOS: usize = 24;
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    This,
    Others,
    Right,
    Saved,
    All,
}

pub fn tabs_to_close(
    group: &EditorGroup,
    close: Close,
    key: &TabKey,
    is_dirty: impl Fn(&str) -> bool,
) -> Vec<TabKey> {
    let all = group.tabs().iter().map(|it| it.key.clone());
    let at = group.position(key);
    match close {
        Close::This => at.map(|_| key.clone()).into_iter().collect(),
        Close::Others if at.is_some() => all.filter(|it| it != key).collect(),
        Close::Right => at.map_or(Vec::new(), |at| all.skip(at + 1).collect()),
        // A tab of changes holds no edits of its own.
        Close::Saved => all
            .filter(|it| it.kind == TabKind::Diff || !is_dirty(&it.path))
            .collect(),
        Close::All => all.collect(),
        Close::Others => Vec::new(),
    }
}

/// The question before drafts are thrown away.
pub fn discard_words(paths: &[String]) -> String {
    let names = if paths.len() <= 3 {
        let all: Vec<String> = paths.iter().map(|it| format!("• {it}")).collect();
        all.join("\n")
    } else {
        format!("{} files", paths.len())
    };
    format!("These editor drafts have not been saved:\n{names}")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeptTab {
    pub path: String,
    #[serde(default)]
    pub preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl KeptTab {
    fn key(&self) -> TabKey {
        if self.kind.as_deref() == Some("diff") {
            TabKey::diff(&self.path)
        } else {
            TabKey::file(&self.path)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeptGroup {
    pub tabs: Vec<KeptTab>,
    pub active: usize,
    pub size: f64,
}

/// A path that may be opened: inside the folder, and nothing hostile in it.
fn clean_path(path: &str) -> Option<String> {
    let path = path.replace('\\', "/").trim().to_string();
    let bad = path.is_empty()
        || path.len() > MAX_PATH
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.split('/').any(|it| it == "..");
    (!bad).then_some(path)
}

fn clean_tabs(value: &Value) -> Vec<KeptTab> {
    let mut seen = HashSet::new();
    let mut has_preview = false;
    let all = value.as_array().map_or(&[][..], Vec::as_slice);
    all.iter()
        .filter_map(|it| {
            let path = clean_path(it.get("path")?.as_str()?)?;
            let is_diff = it.get("kind").and_then(Value::as_str) == Some("diff");
            let mut tab = KeptTab {
                path,
                preview: it.get("preview") == Some(&Value::Bool(true)),
                kind: is_diff.then(|| "diff".into()),
            };
            if !seen.insert(tab.key()) {
                return None;
            }
            tab.preview &= !has_preview;
            has_preview |= tab.preview;
            Some(tab)
        })
        .take(MAX_KEPT_TABS)
        .collect()
}

/// The groups of one stored record, each with at least one tab.
fn clean_groups(record: &Value) -> Vec<KeptGroup> {
    let stored = record.get("groups").and_then(Value::as_array);
    let mut out: Vec<KeptGroup> = stored
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|it| {
            let tabs = clean_tabs(it.get("tabs")?);
            let active = it.get("active").and_then(Value::as_u64).unwrap_or(0) as usize;
            let size = it.get("size").and_then(Value::as_f64);
            let size = size.filter(|it| *it > 0. && *it <= 1.);
            (!tabs.is_empty()).then(|| KeptGroup {
                active: if active < tabs.len() { active } else { 0 },
                tabs,
                size: size.unwrap_or(1. / MAX_GROUPS as f64),
            })
        })
        .take(MAX_GROUPS)
        .collect();
    if out.is_empty() {
        // A record from before there were groups.
        let tabs = record.get("tabs").map(clean_tabs).unwrap_or_default();
        let active = record.get("active").and_then(Value::as_str);
        let active = tabs.iter().position(|it| Some(it.path.as_str()) == active);
        if !tabs.is_empty() {
            out.push(KeptGroup {
                active: active.unwrap_or(0),
                tabs,
                size: 1.,
            });
        }
    }
    out
}

fn repo_key(repo: &str) -> String {
    repo.replace('\\', "/")
}

/// The groups that were open in this repository.
pub fn load_groups(prefs: &(dyn Prefs + 'static), repo: &str) -> Option<EditorGroups> {
    let all: Value = prefs.get(TABS_PREF)?;
    let record = all.get("repos")?.get(repo_key(repo))?;
    let kept = clean_groups(record);
    let first = kept.first()?;
    let mut groups = EditorGroups::new();
    open_tabs(&mut groups, first);
    let mut ids = vec![groups.active_group().id()];
    for group in &kept[1..] {
        let from = *ids.last()?;
        let Ok(id) = groups.split(from) else { break };
        // The split shows a tab of its neighbour too; it goes back there.
        let copied = groups.group(id)?.active()?.clone();
        open_tabs(&mut groups, group);
        if !group.tabs.iter().any(|it| it.key() == copied) {
            groups.move_tab(id, &copied, from, None);
        }
        ids.push(id);
    }
    for (id, group) in ids.iter().zip(&kept) {
        groups.focus(*id);
        if let Some(at) = group.tabs.iter().position(|it| it.preview) {
            groups.open_preview(group.tabs[at].key(), |_| false);
            // Moving the preview would pin it, so the tabs after it move.
            for tab in &group.tabs[at + 1..] {
                groups.reorder(*id, &tab.key(), group.tabs.len() - 1);
            }
        }
        groups.activate(*id, &group.tabs[group.active].key());
    }
    let total: f64 = kept.iter().map(|it| it.size).sum();
    for (at, group) in kept.iter().enumerate().take(ids.len().saturating_sub(1)) {
        let now = groups.groups()[at].fraction();
        groups.resize(at, group.size / total - now);
    }
    let active = record.get("activeGroup").and_then(Value::as_u64);
    let active = ids.get(active.unwrap_or(0) as usize).unwrap_or(&ids[0]);
    groups.focus(*active);
    Some(groups)
}

/// Opens all but the preview, or all when there is nothing else.
fn open_tabs(groups: &mut EditorGroups, group: &KeptGroup) {
    let only_one = group.tabs.len() == 1;
    for tab in &group.tabs {
        if only_one || !tab.preview {
            groups.open_pinned(tab.key());
        }
    }
}

/// Keeps the open files of a repository; says how many tabs it left out.
pub fn save_groups(
    prefs: &(dyn Prefs + 'static),
    repo: &str,
    groups: &EditorGroups,
) -> Result<usize, String> {
    let mut omitted = 0;
    let mut kept = Vec::new();
    let (mut active_group, mut active_file) = (0, None);
    for group in groups.groups() {
        let usable = group.tabs().iter().filter_map(|tab| {
            Some(KeptTab {
                path: clean_path(&tab.key.path)?,
                preview: tab.preview,
                kind: (tab.key.kind == TabKind::Diff).then(|| "diff".into()),
            })
        });
        let tabs: Vec<KeptTab> = usable.take(MAX_KEPT_TABS).collect();
        omitted += group.tabs().len() - tabs.len();
        if tabs.is_empty() {
            continue;
        }
        let active = tabs.iter().position(|it| Some(&it.key()) == group.active());
        let active = active.unwrap_or(0);
        if group.id() == groups.active_group().id() {
            active_group = kept.len();
            active_file = (tabs[active].kind.is_none()).then(|| tabs[active].path.clone());
        }
        kept.push(KeptGroup {
            tabs,
            active,
            size: group.fraction(),
        });
    }
    let mut files: Vec<KeptTab> = Vec::new();
    for tab in kept.iter().flat_map(|it| &it.tabs) {
        match files.iter_mut().find(|it| it.path == tab.path) {
            _ if tab.kind.is_some() => {}
            Some(known) => known.preview &= tab.preview,
            None => files.push(tab.clone()),
        }
    }
    let stored: Option<Value> = prefs.get(TABS_PREF);
    let mut repos: BTreeMap<String, Value> = stored
        .and_then(|it| serde_json::from_value(it.get("repos")?.clone()).ok())
        .unwrap_or_default();
    let key = repo_key(repo);
    let newest = |repos: &BTreeMap<String, Value>| {
        let epochs = repos.values().filter_map(|it| it.get("epoch")?.as_u64());
        epochs.max().unwrap_or(0)
    };
    let record = serde_json::json!({
        // Counts up, so the repository left alone longest is dropped first.
        "epoch": newest(&repos) + 1,
        "tabs": files,
        "active": active_file.or_else(|| files.first().map(|it| it.path.clone())),
        "groups": kept,
        "activeGroup": active_group,
    });
    repos.insert(key, record);
    while repos.len() > MAX_KEPT_REPOS {
        let epoch = |it: &Value| it.get("epoch").and_then(Value::as_u64).unwrap_or(0);
        let oldest = repos.iter().min_by_key(|(_, it)| epoch(it));
        let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
            break;
        };
        repos.remove(&oldest);
    }
    let all = serde_json::json!({ "version": 1, "repos": repos });
    prefs.set(TABS_PREF, &all).map(|()| omitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_explorer::groups::Tab;
    use waylode_gpui_views::kit::MemoryPrefs;

    const REPO: &str = "/repo/demo";

    fn names(groups: &EditorGroups) -> Vec<Vec<String>> {
        let name = |key: &TabKey| match key.kind {
            TabKind::File => key.path.clone(),
            TabKind::Diff => format!("{} changes", key.path),
        };
        let all = groups.groups().iter();
        all.map(|it| it.tabs().iter().map(|tab| name(&tab.key)).collect())
            .collect()
    }

    #[test]
    fn each_close_takes_the_tabs_it_names() {
        let mut groups = EditorGroups::new();
        for path in ["a", "b", "c"] {
            groups.open_pinned(TabKey::file(path));
        }
        groups.open_pinned(TabKey::diff("b"));
        let group = groups.active_group();
        let close = |what| {
            let all = tabs_to_close(group, what, &TabKey::file("b"), |path| path == "b");
            all.iter()
                .map(|it| (it.path.clone(), it.kind))
                .collect::<Vec<_>>()
        };
        let file = |path: &str| (path.to_string(), TabKind::File);
        let diff = ("b".to_string(), TabKind::Diff);
        assert_eq!(close(Close::This), [file("b")]);
        assert_eq!(close(Close::Others), [file("a"), file("c"), diff.clone()]);
        assert_eq!(close(Close::Right), [file("c"), diff.clone()]);
        assert_eq!(close(Close::Saved), [file("a"), file("c"), diff]);
        assert_eq!(close(Close::All).len(), 4);
        let gone = TabKey::file("gone");
        assert!(tabs_to_close(group, Close::Others, &gone, |_| false).is_empty());
    }

    #[test]
    fn the_question_names_up_to_three_files() {
        let some = |count: usize| (0..count).map(|i| format!("f{i}")).collect::<Vec<_>>();
        assert!(discard_words(&some(2)).ends_with(":\n• f0\n• f1"));
        assert!(discard_words(&some(4)).ends_with(":\n4 files"));
    }

    #[test]
    fn groups_come_back_with_their_tabs_shares_and_active_tab() {
        let prefs = MemoryPrefs::shared();
        let mut groups = EditorGroups::new();
        groups.open_pinned(TabKey::file("a"));
        groups.open_pinned(TabKey::file("b"));
        let first = groups.active_group().id();
        let second = groups.split(first).unwrap();
        groups.open_pinned(TabKey::diff("c"));
        groups.close(second, &TabKey::file("b"));
        groups.activate(first, &TabKey::file("a"));
        groups.open_preview(TabKey::file("p"), |_| false);
        groups.resize(0, 0.2);
        assert_eq!(save_groups(&*prefs, REPO, &groups), Ok(0));
        let back = load_groups(&*prefs, REPO).unwrap();
        assert_eq!(names(&back), names(&groups));
        assert_eq!(names(&back)[1], ["c changes"]);
        assert!((back.groups()[0].fraction() - 0.7).abs() < 1e-6);
        assert_eq!(back.active_group().active(), Some(&TabKey::file("p")));
        let preview = back.groups()[0].tabs().iter().find(|it| it.preview);
        assert_eq!(preview.map(Tab::name), Some("p"));
        assert!(!back.can_reopen());
    }

    #[test]
    fn a_record_from_before_groups_is_one_group() {
        let prefs = MemoryPrefs::shared();
        let record = serde_json::json!({"version": 1, "repos": {REPO: {"epoch": 0, "active": "b",
            "tabs": [{"path": "a", "preview": false}, {"path": "b", "preview": false}]}}});
        prefs.set(TABS_PREF, &record).unwrap();
        let back = load_groups(&*prefs, REPO).unwrap();
        assert_eq!(names(&back), [["a", "b"]]);
        assert_eq!(back.active_group().active(), Some(&TabKey::file("b")));
    }

    #[test]
    fn hostile_paths_and_damaged_groups_are_dropped() {
        let prefs = MemoryPrefs::shared();
        let record = serde_json::json!({"version": 1, "repos": {REPO: {"groups": [
            {"tabs": "no"},
            {"active": 9, "size": 7, "tabs": [{"path": "../up"}, {"path": "/etc/passwd"}, {"path": "a\u{1b}"},
                {"path": "ok", "preview": true}, {"path": "ok"}, {"path": "two", "preview": true}]},
        ]}}});
        prefs.set(TABS_PREF, &record).unwrap();
        let back = load_groups(&*prefs, REPO).unwrap();
        assert_eq!(names(&back), [["ok", "two"]]);
        assert_eq!(back.active_group().active(), Some(&TabKey::file("ok")));
        let previews: Vec<bool> = back.groups()[0]
            .tabs()
            .iter()
            .map(|it| it.preview)
            .collect();
        assert_eq!(previews, [true, false]);
        prefs.set(TABS_PREF, &serde_json::json!([1, 2])).unwrap();
        assert!(load_groups(&*prefs, REPO).is_none());
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let prefs = MemoryPrefs::shared();
        let mut groups = EditorGroups::new();
        for i in 0..MAX_KEPT_TABS + 3 {
            groups.open_pinned(TabKey::file(format!("f{i}")));
        }
        assert_eq!(save_groups(&*prefs, REPO, &groups), Ok(3));
        for i in 0..MAX_KEPT_REPOS {
            save_groups(&*prefs, &format!("/repo/{i}"), &groups).unwrap();
        }
        assert!(load_groups(&*prefs, REPO).is_none());
        assert!(load_groups(&*prefs, "/repo/0").is_some());
    }
}
