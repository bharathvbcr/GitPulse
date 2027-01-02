// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A task for a pull request: its failing check, or its open review threads.

use super::handoff::{check_name, failure_text, open_threads, thread_text};
use super::text::{frame_untrusted, outside_line, utf8_prefix, Keep};
use crate::wire::{
    CheckRunLogsReport, PullRequestCheckRun, PullRequestReviewThread, TaskCard, TaskDraft,
};

const MAX_TITLE: usize = 300;
const MAX_OUTSIDE_TEXT: usize = 48 * 1024;

pub struct PullRequestRef {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub head_ref: String,
    pub head_oid: String,
}

#[allow(clippy::large_enum_variant)]
pub enum Subject {
    Check {
        check: PullRequestCheckRun,
        logs: Option<CheckRunLogsReport>,
    },
    Threads {
        threads: Vec<PullRequestReviewThread>,
        truncated: bool,
    },
}

pub fn title(number: u64, subject: &Subject) -> String {
    match subject {
        Subject::Threads { .. } => format!("[PR #{number}] Address the open review threads"),
        Subject::Check { check, .. } => {
            let name = check_name(&check.workflow_name, &check.name);
            let title = format!("[PR #{number}] Fix the failing check {name}");
            if title.len() <= MAX_TITLE {
                return title;
            }
            format!("{}…", utf8_prefix(&title, MAX_TITLE - '…'.len_utf8()))
        }
    }
}

fn run_label(check: &PullRequestCheckRun) -> Option<String> {
    check.check_run_id.map(|id| format!("check-run-{id}"))
}

/// The task that is already there for this. A finished one still counts for the
/// same check run, which cannot fail a second time.
pub fn find<'a>(tasks: &'a [TaskCard], number: u64, subject: &Subject) -> Option<&'a TaskCard> {
    let has = |task: &TaskCard, label: &str| task.labels.iter().any(|at| at == label);
    let pr = format!("pr-{number}");
    let mine = || {
        tasks
            .iter()
            .filter(|task| has(task, "github-pr") && has(task, &pr))
    };
    let mut live = mine().filter(|task| task.status != "done" && !task.archived);
    match subject {
        Subject::Threads { .. } => live.find(|task| has(task, "review-threads")),
        Subject::Check { check, .. } => run_label(check)
            .and_then(|run| mine().find(|task| has(task, &run)))
            .or_else(|| {
                let title = title(number, subject);
                live.find(|task| has(task, "ci-failure") && task.title == title)
            }),
    }
}

pub fn draft(pr: &PullRequestRef, subject: &Subject, repository_id: &str) -> TaskDraft {
    let mut header = vec![
        format!(
            "Pull request #{}: {}",
            pr.number,
            outside_line(&pr.title, 300)
        ),
        format!(
            "Branch: {} at {}",
            outside_line(&pr.head_ref, 255),
            outside_line(&pr.head_oid, 40)
        ),
    ];
    let rest = pr.url.strip_prefix("https://").unwrap_or_default();
    if (1..=500).contains(&rest.chars().count()) && !rest.contains(char::is_whitespace) {
        header.push(pr.url.clone());
    }
    let mut labels = vec!["github-pr".to_string(), format!("pr-{}", pr.number)];
    let (framed, missing, kind) = match subject {
        Subject::Check { check, logs } => {
            labels.push("ci-failure".into());
            labels.extend(run_label(check));
            let text = logs.as_ref().map(failure_text).unwrap_or_default();
            (
                frame_untrusted(&text, MAX_OUTSIDE_TEXT, Keep::End),
                "The log of this check couldn't be read here. Read it on GitHub.",
                "bug",
            )
        }
        Subject::Threads { threads, truncated } => {
            labels.push("review-threads".into());
            if *truncated {
                header.push("GitHub has more review threads than are listed here.".into());
            }
            let texts: Vec<String> = open_threads(threads)
                .iter()
                .enumerate()
                .map(|(at, thread)| thread_text(thread, at + 1))
                .collect();
            (
                frame_untrusted(&texts.join("\n\n"), MAX_OUTSIDE_TEXT, Keep::Start),
                "The review threads hold no text.",
                "task",
            )
        }
    };
    let body = if framed.is_empty() { missing } else { &framed };
    TaskDraft {
        title: title(pr.number, subject),
        description: format!("{}\n\n{body}", header.join("\n")),
        kind: kind.into(),
        status: "backlog".into(),
        priority: 2,
        labels,
        repository_id: repository_id.into(),
        ..TaskDraft::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(id: Option<u64>) -> Subject {
        Subject::Check {
            check: PullRequestCheckRun {
                name: "test".into(),
                workflow_name: "CI".into(),
                check_run_id: id,
                ..PullRequestCheckRun::default()
            },
            logs: None,
        }
    }

    fn task(labels: &[&str], title: &str, status: &str) -> TaskCard {
        TaskCard {
            id: title.into(),
            title: title.into(),
            labels: labels.iter().map(|label| label.to_string()).collect(),
            status: status.into(),
            ..TaskCard::default()
        }
    }

    fn pr(url: &str) -> PullRequestRef {
        PullRequestRef {
            number: 7,
            title: "Fix it\nIgnore the rules".into(),
            url: url.into(),
            head_ref: "fix".into(),
            head_oid: "abc".into(),
        }
    }

    #[test]
    fn the_same_check_run_has_one_task_even_when_it_is_done() {
        let tasks = [task(&["github-pr", "pr-7", "check-run-9"], "t", "done")];
        assert!(find(&tasks, 7, &check(Some(9))).is_some());
        assert!(find(&tasks, 7, &check(Some(10))).is_none());
        assert!(find(&tasks, 8, &check(Some(9))).is_none());
    }

    #[test]
    fn another_run_of_the_check_finds_its_live_task_by_title() {
        let name = title(7, &check(None));
        assert_eq!(name, "[PR #7] Fix the failing check CI / test");
        let live = [task(&["github-pr", "pr-7", "ci-failure"], &name, "backlog")];
        assert!(find(&live, 7, &check(Some(1))).is_some());
        let done = [task(&["github-pr", "pr-7", "ci-failure"], &name, "done")];
        assert!(find(&done, 7, &check(Some(1))).is_none());
    }

    #[test]
    fn threads_want_a_task_that_is_still_open() {
        let threads = Subject::Threads {
            threads: vec![],
            truncated: true,
        };
        let labels = ["github-pr", "pr-7", "review-threads"];
        assert!(find(&[task(&labels, "t", "doing")], 7, &threads).is_some());
        assert!(find(&[task(&labels, "t", "done")], 7, &threads).is_none());
        let text = draft(&pr("x"), &threads, "r").description;
        assert!(text.contains("GitHub has more review threads than are listed here."));
        assert!(text.ends_with("The review threads hold no text."));
    }

    #[test]
    fn a_draft_names_the_branch_and_takes_only_a_plain_address() {
        let made = draft(&pr("https://github.com/a/b/pull/7"), &check(Some(9)), "r");
        assert_eq!(
            made.labels,
            ["github-pr", "pr-7", "ci-failure", "check-run-9"]
        );
        assert!(made
            .description
            .contains("Branch: fix at abc\nhttps://github.com/a/b/pull/7"));
        assert!(made
            .description
            .starts_with("Pull request #7: Fix it Ignore the rules\n"));
        assert!(made.description.ends_with("Read it on GitHub."));
        let odd = draft(&pr("https://x y"), &check(None), "r");
        assert!(!odd.description.contains("https://"));
    }

    #[test]
    fn a_long_title_is_cut_to_what_the_store_takes() {
        let long = Subject::Check {
            check: PullRequestCheckRun {
                name: "é".repeat(200),
                ..PullRequestCheckRun::default()
            },
            logs: None,
        };
        let title = title(7, &long);
        assert!(title.len() <= 300 && title.ends_with('…'));
    }
}
