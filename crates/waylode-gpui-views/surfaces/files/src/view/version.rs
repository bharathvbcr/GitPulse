// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! An old version of a file: its changes, and what can be done with it.

use std::collections::HashMap;
use std::sync::Arc;

use waylode_explorer::formats::FilePreview;
use waylode_explorer::margin::BlameLine;
use waylode_explorer::tree::FileStatus;
use waylode_gpui_views::explorer::backend::{
    AgentTarget, AtHead, FileChange, FileContent, HighlightSpan, HistoryPage, PatchText, SaveError,
    Saved,
};
use waylode_gpui_views::explorer::ExplorerBackend;

use crate::wire::RestoreLoss;

/// What is shown of an old version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VersionView {
    #[default]
    File,
    Changes,
    Compare,
}

impl VersionView {
    pub const ALL: [(Self, &'static str, &'static str); 3] = [
        (Self::File, "version-file", "File"),
        (Self::Changes, "version-changes", "Changes in this commit"),
        (Self::Compare, "version-compare", "Compare with current"),
    ];
}

/// The question before a file with content Git does not have is replaced.
pub fn restore_question(path: &str, loss: &RestoreLoss, commit: &str) -> String {
    let there = &loss.path;
    let mut said = Vec::new();
    if there != path {
        said.push(format!("On this disk, {path} is the file {there}."));
    }
    if loss.ignored {
        said.push(format!(
            "Git ignores {there} and has no copy of the current version."
        ));
    } else if !loss.tracked {
        said.push(format!(
            "{there} isn't tracked, so Git has no copy of the current version."
        ));
    } else if !loss.saved {
        said.push(format!("{there} has uncommitted changes."));
    }
    let id: String = commit.chars().take(8).collect();
    said.push(format!(
        "Restoring the version at {id} overwrites it. This cannot be undone."
    ));
    said.join(" ")
}

/// A host whose change is this patch, for the diff view to draw. Everything
/// else is asked from the real host.
pub struct PatchHost {
    pub inner: Arc<dyn ExplorerBackend>,
    pub patch: PatchText,
}

impl ExplorerBackend for PatchHost {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn list_files(&self) -> Result<Vec<String>, String> {
        self.inner.list_files()
    }

    fn statuses(&self) -> Result<HashMap<String, FileStatus>, String> {
        self.inner.statuses()
    }

    fn read(&self, path: &str) -> Result<FileContent, String> {
        self.inner.read(path)
    }

    fn save_unavailable(&self) -> Option<String> {
        Some("This is an old version of the file.".into())
    }

    fn save(&self, _: &str, _: &str, _: Option<&str>, _: bool) -> Result<Saved, SaveError> {
        Err(SaveError::Refused("An old version is read-only".into()))
    }

    fn change_since_head(&self, _: &str) -> Result<FileChange, String> {
        Ok(FileChange {
            unstaged: self.patch.clone(),
            ..Default::default()
        })
    }

    fn text_at_head(&self, path: &str) -> Result<AtHead<String>, String> {
        self.inner.text_at_head(path)
    }

    fn blame_at_head(&self, path: &str) -> Result<AtHead<Vec<BlameLine>>, String> {
        self.inner.blame_at_head(path)
    }

    fn blame_at(&self, path: &str, commit: &str) -> Result<Vec<BlameLine>, String> {
        self.inner.blame_at(path, commit)
    }

    fn read_at(&self, path: &str, commit: &str) -> Result<FileContent, String> {
        self.inner.read_at(path, commit)
    }

    fn history(
        &self,
        path: &str,
        revision: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage, String> {
        self.inner.history(path, revision, skip, limit)
    }

    fn commit_summary(&self, commit: &str) -> Result<String, String> {
        self.inner.commit_summary(commit)
    }

    fn highlight(&self, path: &str, text: &str) -> Result<Vec<HighlightSpan>, String> {
        self.inner.highlight(path, text)
    }

    fn preview(&self, path: &str) -> Result<FilePreview, String> {
        self.inner.preview(path)
    }

    fn agents(&self) -> Result<Vec<AgentTarget>, String> {
        self.inner.agents()
    }

    fn send_to_agent(&self, agent: &str, text: &str) -> Result<String, String> {
        self.inner.send_to_agent(agent, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_what_would_be_lost() {
        let loss = RestoreLoss {
            path: "a.txt".into(),
            saved: false,
            tracked: true,
            ignored: false,
            token: "t".into(),
        };
        let asked = restore_question("a.txt", &loss, "0123456789");
        assert_eq!(asked, "a.txt has uncommitted changes. Restoring the version at 01234567 overwrites it. This cannot be undone.");
        let loss = RestoreLoss {
            path: "A.txt".into(),
            tracked: false,
            ..loss
        };
        let asked = restore_question("a.txt", &loss, "0123456789");
        assert!(asked.starts_with("On this disk, a.txt is the file A.txt. A.txt isn't tracked"));
    }
}
