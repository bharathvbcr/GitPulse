// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files marked as read, until they change. Ported from
//! `src/lib/diff/viewedFiles.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};
use waylode_gpui_views::diff::outline::DiffOutline;
use waylode_gpui_views::diff::parse::ParsedDiff;
use waylode_gpui_views::kit::Prefs;

use super::file_rail::{is_current, FileRail, RailEntry};
use super::patch_builder::shown_index_id_in;

pub const STORAGE_KEY: &str = "waylode.diff.viewed-files.v1";
const MAX_SCOPES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    path: String,
    /// What the file held when it was marked; empty when that is not known.
    id: String,
    /// The file changed since.
    stale: bool,
}

fn read_mark(value: &Value) -> Option<Mark> {
    let mark = |path: &str, id: &str, stale| {
        (!path.is_empty()).then(|| Mark {
            path: path.into(),
            id: id.into(),
            stale,
        })
    };
    if let Some(path) = value.as_str() {
        return mark(path, "", false);
    }
    let parts = value.as_array()?;
    let id = parts.get(1).and_then(Value::as_str).unwrap_or_default();
    let stale = !id.is_empty() && parts.get(2).and_then(Value::as_u64) == Some(1);
    mark(parts.first()?.as_str()?, id, stale)
}

fn write_mark(mark: &Mark) -> Value {
    match (mark.id.as_str(), mark.stale) {
        ("", _) => json!(mark.path),
        (id, false) => json!([mark.path, id]),
        (id, true) => json!([mark.path, id, 1]),
    }
}

/// Git prints ids as short as it can, so one may be the start of the other.
fn same_id(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub struct ViewedFiles {
    prefs: Arc<dyn Prefs>,
    /// Oldest first.
    scopes: Vec<(String, Vec<Mark>)>,
}

impl ViewedFiles {
    pub fn open(prefs: Arc<dyn Prefs>) -> Self {
        // Pairs keep their order; the web view's object is read as well.
        let entries: Vec<(String, Value)> = match prefs.read(STORAGE_KEY) {
            Some(Value::Object(map)) => map.into_iter().collect(),
            Some(Value::Array(pairs)) => pairs
                .into_iter()
                .filter_map(|pair| serde_json::from_value(pair).ok())
                .collect(),
            _ => Vec::new(),
        };
        let scopes = entries
            .into_iter()
            .filter_map(|(scope, marks)| {
                let marks = marks.as_array()?.iter().filter_map(read_mark).collect();
                Some((scope, marks))
            })
            .collect();
        Self { prefs, scopes }
    }

    fn save(&mut self) -> Result<(), String> {
        let over = self.scopes.len().saturating_sub(MAX_SCOPES);
        self.scopes.drain(..over);
        let pairs: Vec<Value> = self
            .scopes
            .iter()
            .map(|(scope, marks)| json!([scope, marks.iter().map(write_mark).collect::<Vec<_>>()]))
            .collect();
        self.prefs.write(STORAGE_KEY, Some(pairs.into()))
    }

    fn marks(&self, scope: &str) -> &[Mark] {
        let found = self.scopes.iter().find(|(key, _)| key == scope);
        found.map_or(&[], |(_, marks)| marks)
    }

    fn paths(&self, scope: &str, stale: bool) -> HashSet<String> {
        let marks = self.marks(scope).iter().filter(|mark| mark.stale == stale);
        marks.map(|mark| mark.path.clone()).collect()
    }

    pub fn viewed(&self, scope: &str) -> HashSet<String> {
        self.paths(scope, false)
    }

    /// Marked earlier and changed since.
    pub fn changed_since(&self, scope: &str) -> HashSet<String> {
        self.paths(scope, true)
    }

    /// The error says that the mark will not last, not that it was not made.
    pub fn set(&mut self, scope: &str, path: &str, viewed: bool, id: &str) -> Result<(), String> {
        let at = self.scopes.iter().position(|(key, _)| key == scope);
        let mut marks = at.map_or_else(Vec::new, |at| self.scopes.remove(at).1);
        marks.retain(|mark| mark.path != path);
        if viewed {
            marks.push(Mark {
                path: path.into(),
                id: id.into(),
                stale: false,
            });
        }
        if !marks.is_empty() {
            self.scopes.push((scope.into(), marks));
        }
        self.save()
    }

    /// Takes back marks on files whose content is not what was marked. Returns
    /// whether any mark moved.
    pub fn reconcile(&mut self, scope: &str, shown: &HashMap<String, String>) -> bool {
        let Some((_, marks)) = self.scopes.iter_mut().find(|(key, _)| key == scope) else {
            return false;
        };
        let mut changed = false;
        for mark in marks {
            let Some(id) = shown.get(&mark.path) else {
                continue;
            };
            if mark.id.is_empty() {
                mark.id.clone_from(id);
                changed = true;
                continue;
            }
            let stale = !same_id(&mark.id, id);
            changed |= stale != mark.stale;
            mark.stale = stale;
        }
        // A mark that could not be stored is still right on screen.
        let _ = changed.then(|| self.save());
        changed
    }
}

/// What each file of a diff holds: the blob id of its new side, or a digest of
/// its rows for a file Git has no id for.
pub fn shown_content_ids(diff: &ParsedDiff, outline: &DiffOutline) -> HashMap<String, String> {
    let mut ids = HashMap::new();
    for section in outline.named() {
        let body = section.hunks.first().map_or(section.end, |hunk| hunk.index);
        let mut id = shown_index_id_in(diff, section.index, body, false);
        if id.is_empty() && section.created && body < section.end {
            let (mut a, mut b) = (0x811c_9dc5_u32, 0x9e37_79b9_u32);
            for row in body..section.end {
                for byte in diff.content(row).bytes().chain(*b"\n") {
                    a = (a ^ u32::from(byte)).wrapping_mul(0x0100_0193);
                    b = (b ^ u32::from(byte))
                        .wrapping_mul(0x85eb_ca6b)
                        .wrapping_add(a);
                }
            }
            id = format!("text:{a:x}-{b:x}");
        }
        if !id.is_empty() {
            ids.insert(section.path.clone(), id);
        }
    }
    ids
}

/// The next file not marked, going round. `None` when there is no other.
pub fn step_unviewed<'a>(
    rail: &'a FileRail,
    path: Option<&str>,
    is_staged: bool,
    viewed: &HashSet<String>,
    forward: bool,
) -> Option<&'a RailEntry> {
    let entries = &rail.entries;
    let count = entries.len();
    let current = entries
        .iter()
        .position(|entry| is_current(entry, path, is_staged, rail.source));
    let unviewed = |at: &usize| !viewed.contains(&entries[*at].path) && Some(*at) != current;
    let found = match (current, forward) {
        (None, true) => (0..count).find(unviewed),
        (None, false) => (0..count).rev().find(unviewed),
        (Some(at), true) => (1..count).map(|by| (at + by) % count).find(unviewed),
        (Some(at), false) => (1..count)
            .map(|by| (at + count - by) % count)
            .find(unviewed),
    };
    found.map(|at| &entries[at])
}

#[cfg(test)]
mod tests {
    use waylode_gpui_views::kit::MemoryPrefs;

    use super::*;
    use crate::model::file_rail::{commit_rail, RailSource};
    use crate::wire::CommitFileChange;

    const SCOPE: &str = "/repo/a\0\0\x000";

    fn names(set: HashSet<String>) -> Vec<String> {
        let mut names: Vec<_> = set.into_iter().collect();
        names.sort();
        names
    }

    fn shows(path: &str, id: &str) -> HashMap<String, String> {
        HashMap::from([(path.to_string(), id.to_string())])
    }

    fn mark(store: &mut ViewedFiles, scope: &str, path: &str, on: bool, id: &str) {
        store.set(scope, path, on, id).expect("stored");
    }

    #[test]
    fn marks_come_back_for_their_own_diff() {
        let prefs = MemoryPrefs::shared();
        let mut store = ViewedFiles::open(prefs.clone());
        mark(&mut store, "one", "a.ts", true, "");
        mark(&mut store, "one", "b.ts", true, "");
        mark(&mut store, "two", "c.ts", true, "");
        mark(&mut store, "one", "a.ts", false, "");
        let again = ViewedFiles::open(prefs);
        assert_eq!(names(again.viewed("one")), ["b.ts"]);
        assert_eq!(names(again.viewed("two")), ["c.ts"]);
        assert!(again.viewed("three").is_empty());
    }

    #[test]
    fn a_changed_file_is_unread_again_until_it_changes_back() {
        let prefs = MemoryPrefs::shared();
        let mut store = ViewedFiles::open(prefs.clone());
        mark(&mut store, SCOPE, "a.ts", true, "1111111");
        mark(&mut store, SCOPE, "b.ts", true, "2222222");
        assert!(!store.reconcile(SCOPE, &shows("a.ts", "1111111")));
        assert!(
            !store.reconcile(SCOPE, &shows("a.ts", "11111119ab")),
            "the same id, longer"
        );
        assert!(store.reconcile(SCOPE, &shows("a.ts", "3333333")));
        let again = ViewedFiles::open(prefs);
        assert_eq!(names(again.viewed(SCOPE)), ["b.ts"]);
        assert_eq!(names(again.changed_since(SCOPE)), ["a.ts"]);
        assert!(store.reconcile(SCOPE, &shows("a.ts", "1111111")));
        assert_eq!(names(store.viewed(SCOPE)), ["a.ts", "b.ts"]);
        assert!(!store.reconcile(SCOPE, &HashMap::new()));
        assert!(!store.reconcile("other", &shows("a.ts", "9999999")));
    }

    #[test]
    fn a_mark_without_an_id_takes_the_one_on_screen() {
        let prefs = MemoryPrefs::shared();
        let raw = json!({SCOPE: ["a.ts", "", 7, [], ["b.ts", 3]]});
        prefs.write(STORAGE_KEY, Some(raw)).expect("written");
        let mut store = ViewedFiles::open(prefs);
        assert_eq!(names(store.viewed(SCOPE)), ["a.ts", "b.ts"]);
        store.reconcile(SCOPE, &shows("a.ts", "1111111"));
        assert_eq!(store.viewed(SCOPE).len(), 2);
        store.reconcile(SCOPE, &shows("a.ts", "3333333"));
        assert_eq!(names(store.viewed(SCOPE)), ["b.ts"]);
    }

    #[test]
    fn only_the_latest_scopes_are_kept() {
        let prefs = MemoryPrefs::shared();
        let mut store = ViewedFiles::open(prefs.clone());
        for at in 0..MAX_SCOPES {
            mark(&mut store, &format!("s{at}"), "a", true, "");
        }
        mark(&mut store, "s0", "b", true, "");
        mark(&mut store, "last", "a", true, "");
        let again = ViewedFiles::open(prefs);
        assert_eq!(again.viewed("s0").len(), 2);
        assert!(again.viewed("s1").is_empty());
    }

    #[test]
    fn content_is_known_by_its_blob_or_its_rows() {
        let ids = |text: &str| {
            let diff = ParsedDiff::parse(Arc::from(text));
            shown_content_ids(&diff, &DiffOutline::build(&diff))
        };
        let found = ids("diff --git a/a.ts b/a.ts\nindex 1111111..2222222 100644\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-old\n+new\ndiff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\ndiff --git a/logo.png b/logo.png\nindex 3333333..4444444 100644\nBinary files a/logo.png and b/logo.png differ");
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found["a.ts"].as_str(), found["logo.png"].as_str()),
            ("2222222", "4444444")
        );
        let untracked = |body: &str| {
            let text = format!("diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+{body}");
            ids(&text)["n"].clone()
        };
        assert!(untracked("one").starts_with("text:"));
        assert_eq!(untracked("one"), untracked("one"));
        assert_ne!(untracked("one"), untracked("two"));
    }

    #[test]
    fn stepping_goes_round_the_files_not_read() {
        let files: Vec<_> = ["a", "b", "c", "d"]
            .map(|path| CommitFileChange {
                path: path.into(),
                ..CommitFileChange::default()
            })
            .to_vec();
        let rail = commit_rail(RailSource::Commit, Some(&files), false, 0);
        let step = |from: Option<&str>, viewed: &[&str], forward| {
            let viewed = viewed.iter().map(|path| path.to_string()).collect();
            step_unviewed(&rail, from, false, &viewed, forward).map(|e| e.path.clone())
        };
        let read = ["b", "d"];
        assert_eq!(step(Some("a"), &read, true).as_deref(), Some("c"));
        assert_eq!(step(Some("c"), &read, true).as_deref(), Some("a"));
        assert_eq!(step(Some("c"), &read, false).as_deref(), Some("a"));
        assert_eq!(step(Some("a"), &read, false).as_deref(), Some("c"));
        assert_eq!(step(None, &["a"], true).as_deref(), Some("b"));
        assert_eq!(step(None, &["d"], false).as_deref(), Some("c"));
        assert_eq!(step(Some("a"), &["a", "b", "c", "d"], true), None);
        assert_eq!(step(Some("a"), &["b", "c", "d"], true), None);
    }
}
