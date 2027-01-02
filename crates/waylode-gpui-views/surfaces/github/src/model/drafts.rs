// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What was typed and not sent, kept across restarts under the keys and shapes
//! of the Svelte app.

use std::sync::Arc;

use serde_json::{json, Map, Value};
use waylode_gpui_views::kit::prefs::Prefs;

use super::comments::ReviewComment;
use super::diff::Side;

const STORAGE_KEY: &str = "gitpulse.composer-drafts.v1";
const MAX_DRAFTS: usize = 64;
/// The Svelte app reads back at most this much.
const MAX_BYTES: usize = 64 * 1024;

pub fn review_key(repo: &str, number: u64) -> String {
    format!("pr-review:{repo}\0{number}")
}

/// `thread` is a thread's id, or "conversation" for a comment.
pub fn reply_key(repo: &str, number: u64, thread: &str) -> String {
    format!("pr-reply:{repo}\0{number}\0{thread}")
}

pub fn create_key(repo: &str, head: &str) -> String {
    format!("pr-create:{repo}\0{head}")
}

pub fn line_key(scope: &str, path: &str, side: Side, start: u64, end: u64) -> String {
    let side = match side {
        Side::Old => "old",
        Side::New => "new",
        Side::Ctx => "ctx",
    };
    format!("diff-comment:{scope}\0{path}\0{side}\0{start}-{end}")
}

#[derive(Clone)]
pub struct Drafts(pub Arc<dyn Prefs>);

impl Drafts {
    fn all(&self) -> Map<String, Value> {
        match self.0.read(STORAGE_KEY) {
            Some(Value::Object(all)) => all,
            _ => Map::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.all().remove(key)
    }

    /// The words of a review, a reply or a line comment.
    pub fn words(&self, key: &str) -> String {
        let draft = self.get(key).unwrap_or_default();
        let words = draft.get("body").or_else(|| draft.get("note"));
        words.and_then(Value::as_str).unwrap_or_default().into()
    }

    /// Keeps a draft, or forgets it with `None`. The answer warns when it could
    /// not be kept: what was typed is still on screen.
    pub fn set(&self, key: &str, draft: Option<Value>) -> Option<String> {
        let mut all = self.all();
        match draft {
            Some(draft) if all.get(key) != Some(&draft) => {
                let size = |key: &str, value: &Value| key.len() + value.to_string().len();
                let others: usize = all
                    .iter()
                    .filter(|(at, _)| *at != key)
                    .map(|(at, value)| size(at, value))
                    .sum();
                let full = all.len() >= MAX_DRAFTS && !all.contains_key(key);
                if full || others + size(key, &draft) > MAX_BYTES {
                    return Some(
                        "This draft is over the storage limit and will be lost when Waylode quits."
                            .into(),
                    );
                }
                all.insert(key.into(), draft);
            }
            Some(_) => return None,
            None => {
                all.remove(key)?;
            }
        }
        let written = self.0.write(STORAGE_KEY, Some(Value::Object(all)));
        written.err().map(|cause| {
            format!("Couldn't save the draft; it will be lost when Waylode quits. {cause}")
        })
    }

    /// Keeps the words of a review (`pr-review`) or a reply (`pr-reply`).
    pub fn set_body(&self, key: &str, kind: &str, body: &str) -> Option<String> {
        self.set(
            key,
            (!body.is_empty()).then(|| json!({"kind": kind, "body": body})),
        )
    }

    pub fn set_note(&self, key: &str, note: &str) -> Option<String> {
        let draft = json!({"kind": "diff-comment", "note": note});
        self.set(key, (!note.is_empty()).then_some(draft))
    }

    /// Takes out the line comments that were being typed on other commits of a
    /// pull request: their place is gone, their words are not.
    pub fn take_line_notes(&self, prefix: &str, except: &str) -> Vec<ReviewComment> {
        let prefix = format!("diff-comment:{prefix}");
        let except = format!("diff-comment:{except}\0");
        let mut taken = Vec::new();
        for (key, draft) in self.all() {
            if !key.starts_with(&prefix) || key.starts_with(&except) {
                continue;
            }
            let mut parts = key["diff-comment:".len()..].split('\0');
            let (Some(scope), Some(path), Some(side), Some(lines)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Some((start, end)) = lines.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (start.parse(), end.parse()) else {
                continue;
            };
            taken.push(ReviewComment {
                scope_key: scope.into(),
                file_path: path.into(),
                start_line: start,
                end_line: end,
                side: match side {
                    "old" => Side::Old,
                    "ctx" => Side::Ctx,
                    _ => Side::New,
                },
                note: draft["note"].as_str().unwrap_or_default().into(),
                ..ReviewComment::default()
            });
            self.set(&key, None);
        }
        taken
    }
}

#[cfg(test)]
mod tests {
    use waylode_gpui_views::kit::MemoryPrefs;

    use super::*;

    #[test]
    fn a_draft_is_kept_until_it_is_empty() {
        let drafts = Drafts(MemoryPrefs::shared());
        let key = review_key("/r", 7);
        assert_eq!(drafts.set_body(&key, "pr-review", "half"), None);
        assert_eq!(drafts.words(&key), "half");
        assert_eq!(drafts.set_body(&key, "pr-review", ""), None);
        assert_eq!(drafts.get(&key), None);
    }

    #[test]
    fn a_draft_that_does_not_fit_is_said_and_the_others_stay() {
        let drafts = Drafts(MemoryPrefs::shared());
        drafts.set_body("a", "pr-reply", "kept");
        assert!(drafts
            .set_body("b", "pr-reply", &"x".repeat(MAX_BYTES))
            .is_some());
        assert_eq!(drafts.words("a"), "kept");
        assert_eq!(drafts.words("b"), "");
    }

    #[test]
    fn line_notes_of_other_commits_are_taken_out_with_their_place() {
        let drafts = Drafts(MemoryPrefs::shared());
        drafts.set_note(&line_key("pr:/r:7:old", "a.rs", Side::Old, 3, 5), "why");
        drafts.set_note(&line_key("pr:/r:7:new", "a.rs", Side::New, 3, 3), "here");
        drafts.set_note(&line_key("pr:/r:70:x", "a.rs", Side::New, 3, 3), "other");
        let taken = drafts.take_line_notes("pr:/r:7:", "pr:/r:7:new");
        assert_eq!(taken.len(), 1);
        assert_eq!((taken[0].start_line, taken[0].end_line), (3, 5));
        assert_eq!((taken[0].side, taken[0].note.as_str()), (Side::Old, "why"));
        assert!(drafts.take_line_notes("pr:/r:7:", "pr:/r:7:new").is_empty());
        assert_eq!(drafts.all().len(), 2);
    }
}
