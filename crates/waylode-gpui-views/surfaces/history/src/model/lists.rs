// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The three lists of History. Ported from `src/lib/views/historyList.ts`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryList {
    #[default]
    Commits,
    Moves,
    Suspects,
}

impl HistoryList {
    pub const ALL: [Self; 3] = [Self::Commits, Self::Moves, Self::Suspects];

    pub fn label(self) -> &'static str {
        match self {
            Self::Commits => "Commits",
            Self::Moves => "HEAD moves",
            Self::Suspects => "Suspects",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Commits => "The commit graph: branches, merges and the selected commit",
            Self::Moves => "Reflog: every movement of HEAD, with recovery points after a reset, checkout or amend",
            Self::Suspects => "Regression suspects: which commit since a known-good ref could have caused a symptom, ranked by what the call graph reaches",
        }
    }

    /// The list a saved or linked name opens; an unknown one opens the graph.
    pub fn named(name: &str) -> Self {
        match name {
            "moves" | "reflog" => Self::Moves,
            "suspects" => Self::Suspects,
            _ => Self::Commits,
        }
    }
}

/// A commit a list picked that the graph may not have, and what the list
/// calls it: `HEAD@{3}`, "Suspect #2".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub commit: String,
    pub label: Option<String>,
    pub summary: String,
}

/// The list's name for a commit; never lent to another commit.
pub fn label_for<'a>(pinned: Option<&'a Pinned>, commit: Option<&str>) -> Option<&'a str> {
    pinned
        .filter(|pinned| !pinned.commit.is_empty() && Some(pinned.commit.as_str()) == commit)
        .and_then(|pinned| pinned.label.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_only_the_commit_the_list_picked() {
        let pinned = |commit: &str| Pinned {
            commit: commit.into(),
            label: Some("HEAD@{3}".into()),
            summary: String::new(),
        };
        let held = pinned("aaaa");
        assert_eq!(label_for(Some(&held), Some("aaaa")), Some("HEAD@{3}"));
        assert_eq!(label_for(Some(&held), Some("bbbb")), None);
        assert_eq!(label_for(Some(&held), None), None);
        assert_eq!(label_for(None, Some("aaaa")), None);
        assert_eq!(label_for(Some(&pinned("")), Some("")), None);
    }

    #[test]
    fn old_and_unknown_names_still_open_a_list() {
        assert_eq!(HistoryList::named("reflog"), HistoryList::Moves);
        assert_eq!(HistoryList::named("suspects"), HistoryList::Suspects);
        assert_eq!(HistoryList::named("anything"), HistoryList::Commits);
    }
}
