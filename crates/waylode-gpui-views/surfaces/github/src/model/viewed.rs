// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which files of a pull request were viewed: kept here, and on GitHub.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use serde_json::{json, Map, Value};
use waylode_gpui_views::kit::prefs::Prefs;

use crate::wire::PullRequestViewedFiles;

const STORAGE_KEY: &str = "waylode.diff.viewed-files.v1";
const MAX_SCOPES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    path: String,
    /// The content that was viewed. Empty when it was not known.
    id: String,
    /// The content changed since.
    stale: bool,
}

fn read_mark(value: &Value) -> Option<Mark> {
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (path, id, stale) = match value {
        Value::Array(parts) => (
            text(parts.first()),
            text(parts.get(1)),
            parts.get(2).and_then(Value::as_i64) == Some(1),
        ),
        other => (text(Some(other)), String::new(), false),
    };
    (!path.is_empty()).then_some(Mark {
        path,
        stale: stale && !id.is_empty(),
        id,
    })
}

fn write_mark(mark: &Mark) -> Value {
    match (mark.id.as_str(), mark.stale) {
        ("", _) => json!(mark.path),
        (id, false) => json!([mark.path, id]),
        (id, true) => json!([mark.path, id, 1]),
    }
}

/// A listing may abbreviate a blob's name.
fn same_id(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The marks kept on this computer for one pull request.
pub struct LocalMarks {
    prefs: Arc<dyn Prefs>,
    scope: String,
}

impl LocalMarks {
    pub fn new(prefs: Arc<dyn Prefs>, scope: String) -> Self {
        Self { prefs, scope }
    }

    fn all(&self) -> Map<String, Value> {
        match self.prefs.read(STORAGE_KEY) {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }

    fn marks(&self) -> Vec<Mark> {
        match self.all().get(&self.scope) {
            Some(Value::Array(marks)) => marks.iter().filter_map(read_mark).collect(),
            _ => Vec::new(),
        }
    }

    fn store(&self, marks: &[Mark]) {
        let mut all = self.all();
        all.remove(&self.scope);
        // The newest scopes are kept. `Map` is sorted, so age is not known and
        // others go first.
        while all.len() >= MAX_SCOPES {
            let Some(first) = all.keys().next().cloned() else {
                break;
            };
            all.remove(&first);
        }
        if !marks.is_empty() {
            all.insert(
                self.scope.clone(),
                marks.iter().map(write_mark).collect::<Value>(),
            );
        }
        // A failed write loses only the marks made since the last good one.
        let _ = self.prefs.write(STORAGE_KEY, Some(Value::Object(all)));
    }

    pub fn paths(&self) -> BTreeSet<String> {
        let marks = self.marks().into_iter();
        marks.filter(|m| !m.stale).map(|m| m.path).collect()
    }

    pub fn stale(&self) -> BTreeSet<String> {
        let marks = self.marks().into_iter();
        marks.filter(|m| m.stale).map(|m| m.path).collect()
    }

    pub fn set(&self, path: &str, viewed: bool, id: &str) {
        let mut marks = self.marks();
        marks.retain(|mark| mark.path != path);
        if viewed {
            marks.push(Mark {
                path: path.into(),
                id: id.into(),
                stale: false,
            });
        }
        self.store(&marks);
    }

    /// Holds each mark to the content it was made on.
    pub fn reconcile(&self, ids: &BTreeMap<String, String>) {
        let before = self.marks();
        let mut marks = before.clone();
        for mark in &mut marks {
            let Some(shown) = ids.get(&mark.path).filter(|id| !id.is_empty()) else {
                continue;
            };
            if mark.id.is_empty() {
                mark.id.clone_from(shown);
            } else {
                mark.stale = !same_id(&mark.id, shown);
            }
        }
        if marks != before {
            self.store(&marks);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncError {
    Read(String),
    Write(String),
}

/// A mark to write on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub pull_request_id: String,
    pub path: String,
    pub viewed: bool,
}

/// What the view draws.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Viewed {
    pub viewed: BTreeSet<String>,
    /// Viewed once, and changed since.
    pub changed: BTreeSet<String>,
    /// Kept here, and not on GitHub.
    pub local_only: Vec<String>,
}

struct Remote {
    id: String,
    states: BTreeMap<String, String>,
}

/// Keeps the marks here and on GitHub in step. It starts no work itself: each
/// call answers the writes to do next.
pub struct ViewedSync {
    local: LocalMarks,
    remote: Option<Remote>,
    wanted: BTreeMap<String, bool>,
    shas: BTreeMap<String, String>,
    writing: BTreeSet<String>,
    queue: VecDeque<String>,
    /// The file of the queue that is being written.
    draining: Option<String>,
    pub loading: bool,
    pub error: Option<SyncError>,
}

impl ViewedSync {
    pub fn new(local: LocalMarks) -> Self {
        Self {
            local,
            remote: None,
            wanted: BTreeMap::new(),
            shas: BTreeMap::new(),
            writing: BTreeSet::new(),
            queue: VecDeque::new(),
            draining: None,
            loading: false,
            error: None,
        }
    }

    pub fn is_synced(&self) -> bool {
        self.remote.is_some()
    }

    fn is_on_github(&self, path: &str) -> bool {
        let state = self.remote.as_ref().and_then(|r| r.states.get(path));
        state.is_some_and(|state| state == "VIEWED")
    }

    fn sha(&self, path: &str) -> &str {
        self.shas.get(path).map_or("", String::as_str)
    }

    pub fn shown(&self) -> Viewed {
        let local = self.local.paths();
        let mut viewed = local.clone();
        let mut changed = self.local.stale();
        for (path, state) in self.remote.iter().flat_map(|r| &r.states) {
            match state.as_str() {
                "VIEWED" => viewed.insert(path.clone()),
                "DISMISSED" => changed.insert(path.clone()),
                _ => false,
            };
        }
        for (path, want) in &self.wanted {
            if *want {
                viewed.insert(path.clone());
            } else {
                viewed.remove(path);
            }
        }
        Viewed {
            changed: changed.difference(&viewed).cloned().collect(),
            local_only: local
                .into_iter()
                .filter(|path| !self.is_on_github(path) && !self.wanted.contains_key(path))
                .collect(),
            viewed,
        }
    }

    /// The next write for one file, or the end of its turn.
    fn advance(&mut self, path: &str) -> Option<Write> {
        let want = self.wanted.get(path).copied()?;
        let id = self.remote.as_ref()?.id.clone();
        if want != self.is_on_github(path) {
            self.writing.insert(path.into());
            return Some(Write {
                pull_request_id: id,
                path: path.into(),
                viewed: want,
            });
        }
        if self.local.paths().contains(path) {
            self.local.set(path, false, "");
        }
        self.wanted.remove(path);
        self.writing.remove(path);
        None
    }

    fn drain(&mut self) -> Option<Write> {
        self.draining = None;
        while let Some(path) = self.queue.pop_front() {
            if self.writing.contains(&path) {
                continue;
            }
            if let Some(write) = self.advance(&path) {
                self.draining = Some(path);
                return Some(write);
            }
        }
        None
    }

    fn send_waiting(&mut self) -> Option<Write> {
        self.queue = self.wanted.keys().cloned().collect();
        if self.draining.is_some() {
            return None;
        }
        self.drain()
    }

    pub fn start(&mut self) {
        self.loading = true;
        self.error = None;
    }

    pub fn loaded(&mut self, answer: Result<PullRequestViewedFiles, String>) -> Option<Write> {
        self.loading = false;
        match answer {
            Ok(next) => {
                let states = next.files.into_iter().map(|file| (file.path, file.state));
                self.remote = Some(Remote {
                    id: next.pull_request_id,
                    states: states.collect(),
                });
            }
            Err(cause) => {
                self.error = Some(SyncError::Read(cause));
                self.keep_here();
            }
        }
        self.send_waiting()
    }

    /// Without GitHub, what was pressed is kept on this computer.
    pub fn keep_here(&mut self) {
        if self.remote.is_none() {
            for (path, want) in std::mem::take(&mut self.wanted) {
                self.local.set(&path, want, self.sha(&path));
            }
        }
    }

    pub fn toggle(&mut self, path: &str, viewed: bool, sha: &str) -> Option<Write> {
        if !sha.is_empty() {
            self.shas.insert(path.into(), sha.into());
        }
        if matches!(self.error, Some(SyncError::Write(_))) {
            self.error = None;
        }
        if self.remote.is_none() && !self.loading {
            self.local.set(path, viewed, self.sha(path));
            return None;
        }
        self.wanted.insert(path.into(), viewed);
        if self.writing.contains(path) {
            return None;
        }
        self.advance(path)
    }

    pub fn wrote(&mut self, path: &str, answer: Result<(), String>) -> Option<Write> {
        let on_github = self.is_on_github(path);
        let more = match answer {
            Ok(()) => {
                if let Some(remote) = &mut self.remote {
                    let state = if on_github { "UNVIEWED" } else { "VIEWED" };
                    remote.states.insert(path.into(), state.into());
                }
                self.advance(path)
            }
            Err(cause) => {
                self.error = Some(SyncError::Write(cause));
                if self.wanted.remove(path) == Some(true) {
                    self.local.set(path, true, self.sha(path));
                }
                self.writing.remove(path);
                None
            }
        };
        if more.is_some() || self.draining.as_deref() != Some(path) {
            return more;
        }
        self.drain()
    }

    pub fn reconcile(&mut self, shas: BTreeMap<String, String>) {
        if !shas.is_empty() {
            self.local.reconcile(&shas);
            self.shas
                .extend(shas.into_iter().filter(|(_, sha)| !sha.is_empty()));
        }
    }

    /// Writes the marks kept here on GitHub, one after another.
    pub fn send_local(&mut self) -> Option<Write> {
        self.remote.as_ref()?;
        self.error = None;
        for path in self.local.paths() {
            if !self.is_on_github(&path) {
                self.wanted.insert(path, true);
            }
        }
        self.send_waiting()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::PullRequestFileViewed;
    use waylode_gpui_views::kit::prefs::MemoryPrefs;

    fn marks(files: &[(&str, &str)]) -> Result<PullRequestViewedFiles, String> {
        Ok(PullRequestViewedFiles {
            number: 7,
            pull_request_id: "PR_1".into(),
            files: files
                .iter()
                .map(|(path, state)| PullRequestFileViewed {
                    path: path.to_string(),
                    state: state.to_string(),
                })
                .collect(),
            truncated: false,
        })
    }

    fn sync(kept: &[&str]) -> ViewedSync {
        let local = LocalMarks::new(MemoryPrefs::shared(), "pr:/repo#7".into());
        for path in kept {
            local.set(path, true, "");
        }
        ViewedSync::new(local)
    }

    fn loaded(kept: &[&str], files: &[(&str, &str)]) -> ViewedSync {
        let mut sync = sync(kept);
        sync.start();
        assert_eq!(sync.loaded(marks(files)), None);
        sync
    }

    fn paths(set: &BTreeSet<String>) -> Vec<&str> {
        set.iter().map(String::as_str).collect()
    }

    fn write(path: &str, viewed: bool) -> Option<Write> {
        Some(Write {
            pull_request_id: "PR_1".into(),
            path: path.into(),
            viewed,
        })
    }

    #[test]
    fn github_marks_are_shown_with_what_changed_since() {
        let sync = loaded(
            &[],
            &[
                ("a.ts", "VIEWED"),
                ("b.ts", "DISMISSED"),
                ("c.ts", "UNVIEWED"),
            ],
        );
        let shown = sync.shown();
        assert_eq!(paths(&shown.viewed), ["a.ts"]);
        assert_eq!(paths(&shown.changed), ["b.ts"]);
        assert!(shown.local_only.is_empty() && sync.is_synced() && !sync.loading);
    }

    #[test]
    fn a_press_shows_at_once_and_is_written() {
        let mut sync = loaded(&[], &[("b.ts", "DISMISSED")]);
        assert_eq!(sync.toggle("b.ts", true, ""), write("b.ts", true));
        assert_eq!(paths(&sync.shown().viewed), ["b.ts"]);
        assert!(sync.shown().changed.is_empty());
        assert_eq!(sync.wrote("b.ts", Ok(())), None);
        assert_eq!(paths(&sync.shown().viewed), ["b.ts"]);
        assert!(sync.local.paths().is_empty());
    }

    #[test]
    fn one_write_at_a_time_and_the_last_press_wins() {
        let mut sync = loaded(&[], &[("a.ts", "UNVIEWED")]);
        assert_eq!(sync.toggle("a.ts", true, ""), write("a.ts", true));
        for viewed in [false, true, false] {
            assert_eq!(sync.toggle("a.ts", viewed, ""), None);
        }
        assert_eq!(sync.wrote("a.ts", Ok(())), write("a.ts", false));
        assert_eq!(sync.wrote("a.ts", Ok(())), None);
        assert!(sync.shown().viewed.is_empty());
    }

    #[test]
    fn without_github_marks_stay_here_until_they_are_sent() {
        let mut sync = sync(&[]);
        sync.start();
        sync.loaded(Err("offline".into()));
        assert_eq!(sync.error, Some(SyncError::Read("offline".into())));
        assert_eq!(sync.toggle("a.ts", true, ""), None);
        assert_eq!(paths(&sync.local.paths()), ["a.ts"]);
        sync.start();
        assert_eq!(sync.loaded(marks(&[("a.ts", "UNVIEWED")])), None);
        assert_eq!(sync.shown().local_only, ["a.ts"]);
        assert_eq!(paths(&sync.shown().viewed), ["a.ts"]);
        assert_eq!(sync.send_local(), write("a.ts", true));
        sync.wrote("a.ts", Ok(()));
        assert!(sync.shown().local_only.is_empty());
        assert!(sync.local.paths().is_empty());
    }

    #[test]
    fn many_kept_marks_go_one_after_another() {
        let mut sync = loaded(&["a.ts", "b.ts", "c.ts"], &[]);
        assert_eq!(sync.send_local(), write("a.ts", true));
        assert_eq!(sync.toggle("b.ts", true, ""), write("b.ts", true));
        assert_eq!(sync.wrote("b.ts", Err("not permitted".into())), None);
        assert_eq!(sync.wrote("a.ts", Ok(())), write("c.ts", true));
        assert_eq!(sync.wrote("c.ts", Ok(())), None);
        assert_eq!(paths(&sync.local.paths()), ["b.ts"]);
        assert_eq!(sync.shown().local_only, ["b.ts"]);
    }

    #[test]
    fn a_refused_mark_is_kept_here_and_a_refused_unmark_comes_back() {
        let mut sync = loaded(&[], &[("a.ts", "UNVIEWED"), ("b.ts", "VIEWED")]);
        sync.toggle("a.ts", true, "");
        sync.wrote("a.ts", Err("not permitted".into()));
        assert!(matches!(sync.error, Some(SyncError::Write(_))));
        assert_eq!(sync.shown().local_only, ["a.ts"]);
        sync.toggle("b.ts", false, "");
        sync.wrote("b.ts", Err("not permitted".into()));
        assert!(sync.shown().viewed.contains("b.ts"));
    }

    #[test]
    fn a_press_before_the_answer_is_not_lost() {
        let mut ok = sync(&[]);
        ok.start();
        assert_eq!(ok.toggle("a.ts", true, ""), None);
        assert!(ok.shown().viewed.contains("a.ts"));
        assert_eq!(
            ok.loaded(marks(&[("a.ts", "UNVIEWED")])),
            write("a.ts", true)
        );
        let mut offline = sync(&[]);
        offline.start();
        offline.toggle("a.ts", true, "");
        offline.loaded(Err("offline".into()));
        assert_eq!(paths(&offline.local.paths()), ["a.ts"]);
        let mut closed = sync(&[]);
        closed.start();
        closed.toggle("a.ts", true, "");
        closed.keep_here();
        assert_eq!(paths(&closed.local.paths()), ["a.ts"]);
    }

    #[test]
    fn a_failed_refresh_keeps_the_marks() {
        let mut sync = loaded(&[], &[("a.ts", "VIEWED")]);
        sync.start();
        sync.loaded(Err("offline".into()));
        assert!(sync.is_synced() && sync.shown().viewed.contains("a.ts"));
    }

    fn ids(id: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("src/a.ts".to_string(), id.to_string())])
    }

    #[test]
    fn a_mark_is_for_the_content_it_was_made_on() {
        let prefs = MemoryPrefs::shared();
        let marks = LocalMarks::new(prefs.clone(), "scope".into());
        marks.set("src/a.ts", true, "1111111");
        marks.set("src/b.ts", true, "2222222");
        marks.reconcile(&ids("11111119ab"));
        assert_eq!(marks.paths().len(), 2);
        marks.reconcile(&ids("3333333"));
        assert_eq!(paths(&marks.paths()), ["src/b.ts"]);
        assert_eq!(paths(&marks.stale()), ["src/a.ts"]);
        let again = LocalMarks::new(prefs.clone(), "scope".into());
        assert_eq!(paths(&again.stale()), ["src/a.ts"]);
        again.reconcile(&ids("1111111"));
        assert_eq!(again.paths().len(), 2);
        assert!(LocalMarks::new(prefs, "other".into()).paths().is_empty());
    }

    #[test]
    fn marks_without_an_id_are_held_to_what_is_shown_next() {
        let prefs = MemoryPrefs::shared();
        prefs
            .write(
                STORAGE_KEY,
                Some(json!({"scope": ["src/a.ts", "", 7, [], ["src/b.ts", 3]]})),
            )
            .unwrap();
        let marks = LocalMarks::new(prefs, "scope".into());
        assert_eq!(paths(&marks.paths()), ["src/a.ts", "src/b.ts"]);
        marks.reconcile(&ids("1111111"));
        marks.reconcile(&ids("3333333"));
        assert_eq!(paths(&marks.paths()), ["src/b.ts"]);
    }

    #[test]
    fn the_number_of_scopes_is_bounded() {
        let prefs = MemoryPrefs::shared();
        for at in 0..MAX_SCOPES + 5 {
            LocalMarks::new(prefs.clone(), format!("{at:03}")).set("a", true, "");
        }
        let Some(Value::Object(all)) = prefs.read(STORAGE_KEY) else {
            panic!("nothing stored")
        };
        assert_eq!(all.len(), MAX_SCOPES);
        assert!(all.contains_key(&format!("{:03}", MAX_SCOPES + 4)));
    }
}
