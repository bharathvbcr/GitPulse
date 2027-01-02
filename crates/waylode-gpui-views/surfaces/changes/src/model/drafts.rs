// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A comment being written, kept when its box closes or the app does. Ported
//! from the diff part of `src/lib/stores/composerDraftStore.ts`.

use std::sync::Arc;

use waylode_gpui_views::kit::Prefs;

use super::review_comments::NewComment;

pub const STORAGE_KEY: &str = "waylode.diff.comment-drafts.v1";
const MAX_DRAFTS: usize = 64;
const MAX_BYTES: usize = 64 * 1024;

pub fn draft_key(at: &NewComment) -> String {
    let NewComment {
        scope_key,
        file_path,
        side,
        start_line,
        end_line,
        ..
    } = at;
    format!(
        "diff-comment:{scope_key}\0{file_path}\0{}\0{start_line}-{end_line}",
        side.key()
    )
}

pub struct Drafts {
    prefs: Arc<dyn Prefs>,
    /// Oldest first.
    drafts: Vec<(String, String)>,
}

impl Drafts {
    pub fn open(prefs: Arc<dyn Prefs>) -> Self {
        Self {
            drafts: prefs.get(STORAGE_KEY).unwrap_or_default(),
            prefs,
        }
    }

    pub fn get(&self, key: &str) -> &str {
        let found = self.drafts.iter().find(|(other, _)| other == key);
        found.map_or("", |(_, text)| text)
    }

    /// An empty text forgets the draft. The newest that fit are stored.
    pub fn set(&mut self, key: &str, text: &str) -> Result<(), String> {
        self.drafts.retain(|(other, _)| other != key);
        if !text.trim().is_empty() {
            self.drafts.push((key.into(), text.into()));
        }
        let over = self.drafts.len().saturating_sub(MAX_DRAFTS);
        self.drafts.drain(..over);
        let mut bytes = 0;
        let from = self.drafts.iter().rposition(|(key, text)| {
            bytes += key.len() + text.len();
            bytes > MAX_BYTES
        });
        let stored = &self.drafts[from.map_or(0, |at| at + 1)..];
        self.prefs.set(STORAGE_KEY, &stored)
    }
}

#[cfg(test)]
mod tests {
    use waylode_gpui_views::kit::MemoryPrefs;

    use super::*;

    #[test]
    fn a_draft_comes_back_for_its_own_lines() {
        let prefs = MemoryPrefs::shared();
        let mut drafts = Drafts::open(prefs.clone());
        let at = |start_line| NewComment {
            file_path: "a".into(),
            start_line,
            end_line: start_line,
            ..NewComment::default()
        };
        drafts
            .set(&draft_key(&at(1)), "half a tho")
            .expect("stored");
        let mut again = Drafts::open(prefs.clone());
        assert_eq!(again.get(&draft_key(&at(1))), "half a tho");
        assert_eq!(again.get(&draft_key(&at(2))), "");
        again.set(&draft_key(&at(1)), " ").expect("stored");
        assert_eq!(Drafts::open(prefs).get(&draft_key(&at(1))), "");
    }

    #[test]
    fn the_newest_drafts_that_fit_are_stored() {
        let prefs = MemoryPrefs::shared();
        let mut drafts = Drafts::open(prefs.clone());
        for at in 0..70 {
            drafts.set(&format!("k{at}"), "text").expect("stored");
        }
        drafts
            .set("big", &"x".repeat(MAX_BYTES - 20))
            .expect("stored");
        assert_eq!(drafts.get("k69"), "text", "still held here");
        let again = Drafts::open(prefs);
        assert!(!again.get("big").is_empty());
        assert_eq!((again.get("k69"), again.get("k60")), ("text", ""));
    }
}
