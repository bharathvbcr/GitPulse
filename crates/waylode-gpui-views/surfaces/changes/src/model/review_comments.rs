// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Notes anchored to lines of a diff, kept until they are sent. Ported from
//! the store in `src/lib/diff/reviewComments.ts`; what an agent is sent is in
//! [`super::review_batches`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use waylode_gpui_views::kit::Prefs;

pub const STORAGE_KEY: &str = "waylode.diff.review-comments.v1";
pub const MAX_STORED_SCOPES: usize = 64;
pub const MAX_STORED_COMMENTS: usize = 300;
pub const MAX_STORED_CHARS: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Old,
    #[default]
    New,
    Ctx,
}

impl Side {
    pub fn key(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
            Self::Ctx => "ctx",
        }
    }

    /// Both numbers are of the same version of the file.
    pub fn is_with(self, other: Self) -> bool {
        (self == Self::Old) == (other == Self::Old)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub scope_key: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub side: Side,
    pub snippet: String,
    pub note: String,
    /// Milliseconds since 1970.
    pub created_at: i64,
}

/// The place and text of a comment that is not stored yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewComment {
    pub scope_key: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub side: Side,
    pub snippet: String,
    pub note: String,
}

type Scopes = Vec<(String, Vec<ReviewComment>)>;

fn stored_comment(value: &Value, scope: &str) -> Option<ReviewComment> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let line = |key: &str| {
        let line = value.get(key).and_then(Value::as_u64)?;
        u32::try_from(line).ok().filter(|line| *line > 0)
    };
    let start = line("startLine")?;
    Some(ReviewComment {
        id: text("id").filter(|id| !id.is_empty())?.into(),
        scope_key: scope.into(),
        file_path: text("filePath").filter(|path| !path.is_empty())?.into(),
        start_line: start,
        end_line: line("endLine").unwrap_or(start).max(start),
        side: match text("side") {
            Some("old") => Side::Old,
            Some("ctx") => Side::Ctx,
            _ => Side::New,
        },
        snippet: text("snippet").unwrap_or_default().into(),
        note: text("note").filter(|note| !note.trim().is_empty())?.into(),
        created_at: value.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
    })
}

/// Scopes oldest first. They are stored as pairs, because an object here does
/// not keep its order; the web view's object is read as well.
fn read_scopes(prefs: &dyn Prefs) -> Scopes {
    let entries: Vec<(String, Value)> = match prefs.read(STORAGE_KEY) {
        Some(Value::Object(map)) => map.into_iter().collect(),
        Some(Value::Array(pairs)) => pairs
            .into_iter()
            .filter_map(|pair| serde_json::from_value(pair).ok())
            .collect(),
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .filter_map(|(scope, list)| {
            let list: Vec<_> = list
                .as_array()?
                .iter()
                .filter_map(|comment| stored_comment(comment, &scope))
                .collect();
            (!scope.is_empty() && !list.is_empty()).then_some((scope, list))
        })
        .collect()
}

fn list_of<'a>(scopes: &'a Scopes, scope: &str) -> Option<&'a Vec<ReviewComment>> {
    let (_, list) = scopes.iter().find(|(key, _)| key == scope)?;
    Some(list)
}

/// The newest comments that fit, in their old order.
fn within_caps(scopes: &Scopes) -> Scopes {
    let (mut count, mut chars) = (0, 0);
    let mut kept: Scopes = Vec::new();
    for (scope, list) in scopes.iter().rev() {
        if kept.len() == MAX_STORED_SCOPES {
            break;
        }
        let mut fits: Vec<ReviewComment> = Vec::new();
        for comment in list.iter().rev() {
            let size = serde_json::to_string(comment).map_or(0, |json| json.chars().count());
            if count < MAX_STORED_COMMENTS && chars + size <= MAX_STORED_CHARS {
                (count, chars) = (count + 1, chars + size);
                fits.push(comment.clone());
            }
        }
        if !fits.is_empty() {
            fits.reverse();
            kept.push((scope.clone(), fits));
        }
    }
    kept.reverse();
    kept
}

/// The comments of every diff. Two windows may hold one each over the same
/// settings: a save changes only what its own window changed.
pub struct ReviewComments {
    prefs: Arc<dyn Prefs>,
    scopes: Scopes,
    /// Changed here and not stored yet, by scope.
    unsaved: Vec<(String, HashSet<String>)>,
    /// Held here but left out of the settings for lack of room.
    dropped: HashSet<String>,
    left_out: usize,
    next_id: u64,
}

impl ReviewComments {
    pub fn open(prefs: Arc<dyn Prefs>) -> Self {
        Self {
            scopes: read_scopes(&*prefs),
            prefs,
            unsaved: Vec::new(),
            dropped: HashSet::new(),
            left_out: 0,
            next_id: 0,
        }
    }

    pub fn in_scope(&self, scope: &str) -> &[ReviewComment] {
        list_of(&self.scopes, scope).map_or(&[], Vec::as_slice)
    }

    fn touch(&mut self, scope: &str, ids: impl IntoIterator<Item = String>) {
        let at = self.unsaved.iter().position(|(key, _)| key == scope);
        let mut set = at.map_or_else(HashSet::new, |at| self.unsaved.remove(at).1);
        set.extend(ids);
        self.unsaved.push((scope.to_string(), set));
    }

    /// `None` without a note or a place. `Some(Some(..))` warns that comments
    /// will be lost when the app quits.
    pub fn add(&mut self, new: NewComment) -> Option<Option<String>> {
        let note = new.note.trim();
        if note.is_empty() || new.scope_key.is_empty() || new.file_path.is_empty() {
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        self.next_id += 1;
        let start = new.start_line.max(1);
        let comment = ReviewComment {
            id: format!(
                "rc-{}-{}-{}",
                now.as_nanos(),
                std::process::id(),
                self.next_id
            ),
            scope_key: new.scope_key.clone(),
            file_path: new.file_path,
            start_line: start,
            end_line: new.end_line.max(start),
            side: new.side,
            snippet: new.snippet.trim().to_string(),
            note: note.to_string(),
            created_at: now.as_millis() as i64,
        };
        let id = comment.id.clone();
        match self
            .scopes
            .iter_mut()
            .find(|(key, _)| *key == new.scope_key)
        {
            Some((_, list)) => list.push(comment),
            None => self.scopes.push((new.scope_key.clone(), vec![comment])),
        }
        self.touch(&new.scope_key, [id]);
        Some(self.save())
    }

    pub fn update(&mut self, scope: &str, id: &str, note: &str) -> Option<String> {
        let note = note.trim();
        if note.is_empty() {
            return self.remove(scope, id);
        }
        let list = self.scopes.iter_mut().find(|(key, _)| key == scope);
        let comment = list.and_then(|(_, list)| list.iter_mut().find(|c| c.id == id))?;
        comment.note = note.to_string();
        self.touch(scope, [id.to_string()]);
        self.save()
    }

    pub fn remove(&mut self, scope: &str, id: &str) -> Option<String> {
        let at = self.scopes.iter().position(|(key, _)| key == scope)?;
        self.scopes[at].1.retain(|comment| comment.id != id);
        if self.scopes[at].1.is_empty() {
            self.scopes.remove(at);
        }
        self.touch(scope, [id.to_string()]);
        self.save()
    }

    pub fn clear(&mut self, scope: &str) -> Option<String> {
        let at = self.scopes.iter().position(|(key, _)| key == scope)?;
        let (_, list) = self.scopes.remove(at);
        self.touch(scope, list.into_iter().map(|comment| comment.id));
        self.save()
    }

    /// Takes comments along when a worktree moves.
    pub fn follow(&mut self, from: &str, to: &str) -> Option<String> {
        let old = format!("diff:{from}\0");
        let moved: Vec<String> = self
            .scopes
            .iter()
            .filter(|(key, _)| key.starts_with(&old))
            .map(|(key, _)| key.clone())
            .collect();
        for key in moved {
            let next = format!("diff:{to}\0{}", &key[old.len()..]);
            let at = self.scopes.iter().position(|(other, _)| *other == key)?;
            let (_, mut list) = self.scopes.remove(at);
            let ids: Vec<String> = list.iter().map(|comment| comment.id.clone()).collect();
            for comment in &mut list {
                comment.scope_key.clone_from(&next);
            }
            match self.scopes.iter_mut().find(|(other, _)| *other == next) {
                Some((_, there)) => there.extend(list),
                None => self.scopes.push((next.clone(), list)),
            }
            self.touch(&key, ids.clone());
            self.touch(&next, ids);
        }
        self.save()
    }

    /// Stores what changed. Says how many comments there was no room for, when
    /// that number grew. A failed write keeps everything for the next one.
    fn save(&mut self) -> Option<String> {
        let mut stored = read_scopes(&*self.prefs);
        for (scope, ids) in &self.unsaved {
            let mine: HashMap<&str, &ReviewComment> = list_of(&self.scopes, scope)
                .into_iter()
                .flatten()
                .map(|comment| (comment.id.as_str(), comment))
                .collect();
            let at = stored.iter().position(|(key, _)| key == scope);
            let before = at.map_or_else(Vec::new, |at| stored.remove(at).1);
            let known: HashSet<String> = before.iter().map(|c| c.id.clone()).collect();
            let mut next: Vec<ReviewComment> = before
                .into_iter()
                .filter_map(|comment| {
                    if ids.contains(&comment.id) {
                        mine.get(comment.id.as_str()).map(|mine| (*mine).clone())
                    } else {
                        Some(comment)
                    }
                })
                .collect();
            let list = list_of(&self.scopes, scope).into_iter().flatten();
            next.extend(
                list.filter(|c| ids.contains(&c.id) && !known.contains(&c.id))
                    .cloned(),
            );
            if !next.is_empty() {
                stored.push((scope.clone(), next));
            }
        }
        // What was pushed out earlier comes back once there is room.
        let mut gone = Vec::new();
        for (scope, mine) in &self.scopes {
            let there = stored.iter_mut().find(|(key, _)| key == scope);
            let has = |id: &str| {
                there
                    .as_ref()
                    .is_some_and(|(_, list)| list.iter().any(|c| c.id == id))
            };
            let mut back: Vec<_> = mine
                .iter()
                .filter(|c| self.dropped.contains(&c.id) && !has(&c.id))
                .cloned()
                .collect();
            if back.is_empty() {
                continue;
            }
            match there {
                Some((_, list)) => {
                    back.append(list);
                    *list = back;
                }
                None => gone.push((scope.clone(), back)),
            }
        }
        gone.append(&mut stored);
        let kept = within_caps(&gone);
        let value = serde_json::to_value(&kept).ok()?;
        self.prefs.write(STORAGE_KEY, Some(value)).ok()?;
        self.unsaved.clear();

        let ids = |scopes: &Scopes| -> Vec<String> {
            let lists = scopes.iter().flat_map(|(_, list)| list);
            lists.map(|comment| comment.id.clone()).collect()
        };
        self.dropped.extend(ids(&gone));
        for id in ids(&kept) {
            self.dropped.remove(&id);
        }
        let now = ids(&self.scopes)
            .iter()
            .filter(|id| self.dropped.contains(*id))
            .count();
        let grew = now > self.left_out;
        self.left_out = now;
        grew.then(|| {
            let what = if now == 1 { "comment is" } else { "comments are" };
            format!("{now} unsent review {what} over the storage limit and will be lost when Waylode quits. Send or remove some.")
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use waylode_gpui_views::kit::MemoryPrefs;

    use super::*;

    const SCOPE: &str = "diff:/repo\0\0";

    fn new(note: &str, scope: &str) -> NewComment {
        NewComment {
            scope_key: scope.into(),
            file_path: "src/a.ts".into(),
            start_line: 5,
            end_line: 8,
            note: note.into(),
            ..NewComment::default()
        }
    }

    fn notes(store: &ReviewComments, scope: &str) -> Vec<String> {
        store
            .in_scope(scope)
            .iter()
            .map(|c| c.note.clone())
            .collect()
    }

    fn add(store: &mut ReviewComments, note: &str, scope: &str) -> Option<String> {
        store.add(new(note, scope)).expect("added")
    }

    #[test]
    fn comments_are_added_changed_and_removed() {
        let mut store = ReviewComments::open(MemoryPrefs::shared());
        add(&mut store, " a ", SCOPE);
        add(&mut store, "b", SCOPE);
        assert!(store.add(new("  ", SCOPE)).is_none());
        let id = store.in_scope(SCOPE)[0].id.clone();
        store.update(SCOPE, &id, "Updated");
        assert_eq!(notes(&store, SCOPE), ["Updated", "b"]);
        store.update(SCOPE, &id, "  ");
        assert_eq!(notes(&store, SCOPE), ["b"]);
        store.clear(SCOPE);
        assert!(store.in_scope(SCOPE).is_empty());
    }

    #[test]
    fn unsent_comments_come_back_as_last_edited() {
        let prefs = MemoryPrefs::shared();
        let mut store = ReviewComments::open(prefs.clone());
        add(&mut store, "draft", SCOPE);
        add(&mut store, "removed", SCOPE);
        add(&mut store, "cleared", "other");
        let ids: Vec<_> = store.in_scope(SCOPE).iter().map(|c| c.id.clone()).collect();
        store.update(SCOPE, &ids[0], "reworded");
        store.remove(SCOPE, &ids[1]);
        store.clear("other");
        let again = ReviewComments::open(prefs);
        assert_eq!(again.in_scope(SCOPE), store.in_scope(SCOPE));
        assert_eq!(notes(&again, SCOPE), ["reworded"]);
        assert!(again.in_scope("other").is_empty());
    }

    #[test]
    fn a_window_does_not_erase_what_another_saved() {
        let prefs = MemoryPrefs::shared();
        let mut main = ReviewComments::open(prefs.clone());
        add(&mut main, "shared", SCOPE);
        let shared = main.in_scope(SCOPE)[0].id.clone();
        let mut other = ReviewComments::open(prefs.clone());
        add(&mut other, "from the other", SCOPE);
        add(&mut main, "from main", SCOPE);
        main.remove(SCOPE, &shared);
        let again = ReviewComments::open(prefs);
        assert_eq!(notes(&again, SCOPE), ["from the other", "from main"]);
    }

    #[test]
    fn a_moved_worktree_keeps_its_comments() {
        let prefs = MemoryPrefs::shared();
        let mut store = ReviewComments::open(prefs.clone());
        add(&mut store, "why?", SCOPE);
        store.follow("/repo", "/moved");
        let again = ReviewComments::open(prefs);
        assert!(again.in_scope(SCOPE).is_empty());
        let moved = &again.in_scope("diff:/moved\0\0")[0];
        assert_eq!(
            (moved.note.as_str(), moved.scope_key.as_str()),
            ("why?", "diff:/moved\0\0")
        );
    }

    #[test]
    fn the_newest_are_stored_and_the_rest_are_counted() {
        let prefs = MemoryPrefs::shared();
        let mut store = ReviewComments::open(prefs.clone());
        for at in 0..MAX_STORED_COMMENTS {
            assert_eq!(add(&mut store, &format!("n{at}"), SCOPE), None);
        }
        for over in 1..=3 {
            let said = add(&mut store, "over", SCOPE).expect("a warning");
            let what = if over == 1 {
                "comment is"
            } else {
                "comments are"
            };
            assert!(
                said.starts_with(&format!("{over} unsent review {what} over")),
                "{said}"
            );
        }
        let again = ReviewComments::open(prefs.clone());
        assert_eq!(again.in_scope(SCOPE).len(), MAX_STORED_COMMENTS);
        assert_eq!(notes(&again, SCOPE)[0], "n3");
        assert_eq!(store.in_scope(SCOPE).len(), MAX_STORED_COMMENTS + 3);
        // Removing others makes room, and the first ones are stored again.
        let ids: Vec<_> = store.in_scope(SCOPE)[10..15]
            .iter()
            .map(|c| c.id.clone())
            .collect();
        for id in ids {
            assert_eq!(store.remove(SCOPE, &id), None);
        }
        let again = ReviewComments::open(prefs);
        assert_eq!(again.in_scope(SCOPE), store.in_scope(SCOPE));
    }

    #[test]
    fn old_scopes_give_way_and_come_back() {
        let prefs = MemoryPrefs::shared();
        let mut store = ReviewComments::open(prefs.clone());
        for at in 0..MAX_STORED_SCOPES {
            add(&mut store, "n", &format!("s{at}"));
        }
        add(&mut store, "again", "s0");
        add(&mut store, "n", "last");
        let again = ReviewComments::open(prefs.clone());
        assert_eq!(
            notes(&again, "s0"),
            ["n", "again"],
            "a change makes a scope recent"
        );
        assert!(again.in_scope("s1").is_empty());
        store.clear("s5");
        assert_eq!(notes(&ReviewComments::open(prefs), "s1"), ["n"]);
    }

    #[test]
    fn long_snippets_are_bounded() {
        let prefs = MemoryPrefs::shared();
        let mut store = ReviewComments::open(prefs.clone());
        for at in 0..6 {
            store.add(NewComment {
                snippet: "x".repeat(MAX_STORED_CHARS / 4),
                ..new(&format!("n{at}"), SCOPE)
            });
        }
        assert_eq!(
            notes(&ReviewComments::open(prefs), SCOPE),
            ["n3", "n4", "n5"]
        );
    }

    #[test]
    fn damaged_entries_are_skipped_and_the_web_shape_is_read() {
        let good = serde_json::json!({"id": "a", "filePath": "f", "startLine": 2, "note": "good"});
        let with = |key: &str, value: Value| {
            let mut bad = good.clone();
            bad[key] = value;
            bad
        };
        let prefs = MemoryPrefs::shared();
        let raw = serde_json::json!({
            "s": [null, 4, {}, with("note", " ".into()), with("startLine", 0.into()), with("id", "".into()), good],
            "t": "no",
            "u": [],
        });
        prefs.write(STORAGE_KEY, Some(raw)).expect("written");
        let store = ReviewComments::open(prefs.clone());
        assert_eq!(notes(&store, "s"), ["good"]);
        assert_eq!(store.in_scope("s")[0].end_line, 2);
        for bad in [Value::Null, 7.into(), serde_json::json!([[]])] {
            prefs.write(STORAGE_KEY, Some(bad)).expect("written");
            assert!(ReviewComments::open(prefs.clone()).scopes.is_empty());
        }
    }

    #[test]
    fn a_failed_write_is_made_good_by_the_next() {
        #[derive(Default)]
        struct Full(MemoryPrefs, AtomicBool);
        impl Prefs for Full {
            fn read(&self, key: &str) -> Option<Value> {
                self.0.read(key)
            }
            fn write(&self, key: &str, value: Option<Value>) -> Result<(), String> {
                if self.1.load(Ordering::Relaxed) {
                    return Err("full".into());
                }
                self.0.write(key, value)
            }
        }
        let prefs = Arc::new(Full::default());
        let mut store = ReviewComments::open(prefs.clone());
        prefs.1.store(true, Ordering::Relaxed);
        add(&mut store, "first", SCOPE);
        assert!(ReviewComments::open(prefs.clone())
            .in_scope(SCOPE)
            .is_empty());
        prefs.1.store(false, Ordering::Relaxed);
        add(&mut store, "second", SCOPE);
        assert_eq!(
            notes(&ReviewComments::open(prefs), SCOPE),
            ["first", "second"]
        );
    }
}
