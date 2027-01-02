// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Other forges and trackers: names, and imported issues as tasks.

use crate::wire::{ForgeKind, TaskDraft, WorkbenchImportedTask};

pub fn kind_label(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "GitHub",
        ForgeKind::GitLab => "GitLab",
        ForgeKind::Bitbucket => "Bitbucket",
    }
}

pub fn pr_noun(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitLab => "Merge Request",
        _ => "Pull Request",
    }
}

pub fn count(shown: usize, truncated: bool) -> String {
    format!("{shown}{}", if truncated { "+" } else { "" })
}

pub fn task_status(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "done" => "done",
        "in_progress" => "in_progress",
        _ => "ready",
    }
}

pub fn task_priority(raw: &str) -> u8 {
    match raw.trim().to_lowercase().as_str() {
        "urgent" => 0,
        "high" => 1,
        "low" => 3,
        _ => 2,
    }
}

pub fn imported_draft(item: &WorkbenchImportedTask, repository_id: &str) -> TaskDraft {
    let source = if item.external_url.is_empty() {
        String::new()
    } else {
        format!("\n\nSource: {}", item.external_url)
    };
    TaskDraft {
        title: item.title.clone(),
        description: format!("{}{source}", item.description).trim().into(),
        kind: "task".into(),
        status: task_status(&item.status).into(),
        priority: task_priority(&item.priority),
        severity: None,
        labels: item.labels.clone(),
        repository_id: repository_id.into(),
        acceptance_criteria: Vec::new(),
    }
}

/// What one import did, issue by issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Import {
    pub imported: usize,
    /// On the board already, and left unchanged.
    pub skipped: usize,
    pub failed: Vec<String>,
}

impl Import {
    pub fn summary(&self) -> String {
        let kept = if self.skipped > 0 {
            format!(" {} imported before and left unchanged.", self.skipped)
        } else {
            String::new()
        };
        match self.failed.first() {
            Some(first) => format!(
                "Imported {} issue(s); {} failed ({first}).{kept}",
                self.imported,
                self.failed.len()
            ),
            None => format!(
                "Imported {} issue(s) onto the Task Board.{kept}",
                self.imported
            ),
        }
    }
}

/// Puts each issue on the board once. Only a clear "no such task" counts as
/// absent: after a failed look, writing could overwrite a task.
pub fn import(
    items: &[WorkbenchImportedTask],
    repository_id: &str,
    exists: impl Fn(&str) -> Result<bool, String>,
    put: impl Fn(&str, &TaskDraft) -> Result<(), String>,
) -> Import {
    let mut done = Import::default();
    for item in items {
        let result = match exists(&item.id) {
            Ok(true) => {
                done.skipped += 1;
                continue;
            }
            Ok(false) => put(&item.id, &imported_draft(item, repository_id)),
            Err(cause) => Err(cause),
        };
        match result {
            Ok(()) => done.imported += 1,
            Err(cause) => done.failed.push(cause),
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> WorkbenchImportedTask {
        WorkbenchImportedTask {
            id: id.into(),
            title: "Fix it".into(),
            description: "Broken.".into(),
            status: "In_Progress".into(),
            priority: " HIGH ".into(),
            external_url: "https://linear.app/x/ENG-1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn forges_have_their_own_words() {
        assert_eq!(kind_label(ForgeKind::GitLab), "GitLab");
        assert_eq!(pr_noun(ForgeKind::GitLab), "Merge Request");
        assert_eq!(pr_noun(ForgeKind::Bitbucket), "Pull Request");
        assert_eq!(count(20, true), "20+");
        assert_eq!(count(3, false), "3");
    }

    #[test]
    fn a_trackers_words_become_the_boards() {
        for (raw, status) in [("Done", "done"), ("todo", "ready"), ("", "ready")] {
            assert_eq!(task_status(raw), status);
        }
        for (raw, priority) in [("urgent", 0), ("low", 3), ("none", 2)] {
            assert_eq!(task_priority(raw), priority);
        }
        let draft = imported_draft(&item("a"), "repo");
        assert_eq!((draft.status.as_str(), draft.priority), ("in_progress", 1));
        assert_eq!(
            draft.description,
            "Broken.\n\nSource: https://linear.app/x/ENG-1"
        );
    }

    #[test]
    fn a_second_import_changes_nothing() {
        let done = import(
            &[item("new"), item("old"), item("unsure"), item("refused")],
            "repo",
            |id| match id {
                "unsure" => Err("store busy".into()),
                id => Ok(id == "old"),
            },
            |id, _| {
                if id == "refused" {
                    Err("no".into())
                } else {
                    assert_eq!(id, "new");
                    Ok(())
                }
            },
        );
        assert_eq!((done.imported, done.skipped, done.failed.len()), (1, 1, 2));
        assert_eq!(
            done.summary(),
            "Imported 1 issue(s); 2 failed (store busy). 1 imported before and left unchanged."
        );
        assert_eq!(
            Import::default().summary(),
            "Imported 0 issue(s) onto the Task Board."
        );
    }
}
