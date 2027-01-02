// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is asked before a pull request is changed, and what is said after.

use waylode_gpui_views::kit::format::short_hash;

use super::lists::head_label;
use super::runs::{compare_head, compare_url, Question};
use crate::wire::{
    EditAction, GitHubRemoteOption, GitHubWriteTarget, PolicyStatus, PolicyVerdict, PrAction,
    PrMergeMethod, PrReviewVerdict, PrWorktreeOpened, PullRequestDetail, PushDestination,
    WorktreeCreated,
};

pub fn verdict_label(policy: &PolicyVerdict) -> &'static str {
    match policy.status {
        PolicyStatus::Allowed => "Policy: clean",
        PolicyStatus::Demoted => "Policy: allowed (no task scope)",
        PolicyStatus::Granted => "Policy: allowed by grant",
        PolicyStatus::Widened => "Policy: allowed by widened scope",
        PolicyStatus::Degraded => "Policy: allowed, not fully checked",
        PolicyStatus::Warned => "Policy: allowed with a warning",
        PolicyStatus::Blocked => "Policy: blocked",
        PolicyStatus::Unchecked => "Policy: not checked",
    }
}

pub fn with_verdict(message: &str, policy: &PolicyVerdict) -> String {
    format!("{message} — {}", verdict_label(policy))
}

/// Steps of a worktree's setup that did not happen.
pub fn worktree_setup_notices(created: &WorktreeCreated) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(error) = &created.cache_error {
        out.push(format!(
            "The worktree was created, but its build caches were not copied: {error}"
        ));
    }
    out.extend(created.clone_budget.clone());
    if let Some(error) = &created.hook_error {
        out.push(format!("The worktree was created, but its post-create hook did not finish, so it may not be set up: {error}"));
    }
    out.extend(created.hook_notice.clone());
    out
}

pub fn describe_worktree(opened: &PrWorktreeOpened) -> String {
    let verb = if opened.reused { "Reused" } else { "Opened" };
    let mut parts = vec![format!(
        "{verb} worktree {} at {}",
        opened.branch, opened.path
    )];
    if let Some(error) = &opened.update_error {
        parts.push(format!(
            "{} was not brought up to the pull request head: {error}",
            opened.branch
        ));
    }
    if let Some(created) = &opened.created {
        parts.extend(worktree_setup_notices(created));
        if let Some(low) = &created.low_disk {
            parts.push(format!(
                "Build caches were not copied for want of disk: {}",
                low.skipped.join(", ")
            ));
        }
        if created.disk_unknown {
            parts.push(
                "Free disk space couldn't be read, so no cache copy was limited on its account"
                    .into(),
            );
        }
        if let Some(seed) = &created.devmap {
            let why = |text: &Option<String>| text.clone().unwrap_or_default();
            match seed.status.as_str() {
                "failed" => parts.push(format!("Code map setup failed: {}", why(&seed.error))),
                "skipped" => {
                    parts.push(format!("Code map setup was skipped: {}", why(&seed.reason)));
                }
                _ => {}
            }
        }
    }
    parts.join("; ")
}

/// How a repository is named on a host other than github.com.
pub fn repository_ref(host: &str, owner: &str, repo: &str) -> String {
    if host.is_empty() || host.eq_ignore_ascii_case("github.com") {
        format!("{owner}/{repo}")
    } else {
        format!("{host}/{owner}/{repo}")
    }
}

pub fn elsewhere_notice(target: Option<&GitHubWriteTarget>) -> String {
    target
        .filter(|target| target.apart_from_origin)
        .map(|target| format!("This goes to {}, not to origin.", target.repository))
        .unwrap_or_default()
}

/// What an edit form holds.
pub struct EditForm<'a> {
    pub title: &'a str,
    pub base: &'a str,
    pub body: &'a str,
}

/// Only what the form changed, or `None` when there is nothing to send. The
/// description it was edited from goes along, so an edit made on GitHub in the
/// meantime is not overwritten.
pub fn pull_request_edit(before: &PullRequestDetail, form: &EditForm) -> Option<EditAction> {
    let title = form.title.trim();
    let base = form.base.trim();
    if title.is_empty() || base.is_empty() {
        return None;
    }
    let lines = |text: &str| text.replace("\r\n", "\n");
    let body_changed = !before.body_truncated && lines(form.body) != lines(&before.body);
    let body = if before.body.contains("\r\n") {
        lines(form.body).replace('\n', "\r\n")
    } else {
        form.body.to_string()
    };
    let new_title = (title != before.title.trim()).then(|| title.to_string());
    let new_base = (base != before.base_ref).then(|| base.to_string());
    if new_title.is_none() && new_base.is_none() && !body_changed {
        return None;
    }
    Some(EditAction {
        number: before.number,
        title: new_title,
        base: new_base,
        expected_body: body_changed.then(|| before.body.clone()),
        body: body_changed.then_some(body),
    })
}

/// The number an action is about. A new pull request has none yet.
pub fn action_number(action: &PrAction) -> Option<u64> {
    Some(match action {
        PrAction::Create(_) => return None,
        PrAction::Edit(edit) => edit.number,
        PrAction::Review { number, .. }
        | PrAction::Merge { number, .. }
        | PrAction::Comment { number, .. }
        | PrAction::ToggleChecklistItem { number, .. }
        | PrAction::ReplyThread { number, .. }
        | PrAction::ResolveThread { number, .. }
        | PrAction::Ready { number, .. }
        | PrAction::Close { number }
        | PrAction::Reopen { number }
        | PrAction::UpdateBranch { number, .. }
        | PrAction::EnableAutoMerge { number, .. }
        | PrAction::DisableAutoMerge { number }
        | PrAction::SetFileViewed { number, .. } => *number,
    })
}

/// For "Could not …": the verb, and what it was about.
pub fn action_failure(action: &PrAction) -> (&'static str, String) {
    let number = action_number(action).unwrap_or_default();
    let it = format!("#{number}");
    match action {
        PrAction::Create(_) => ("open", "the pull request".into()),
        PrAction::Review { .. } => ("submit", "the review".into()),
        PrAction::Merge { .. } => ("merge", it),
        PrAction::Comment { .. } => ("post", "the comment".into()),
        PrAction::ToggleChecklistItem { .. } => ("update", "the checklist".into()),
        PrAction::ReplyThread { .. } => ("reply to", "the review thread".into()),
        PrAction::ResolveThread { resolved, .. } => (
            if *resolved { "resolve" } else { "unresolve" },
            "the review thread".into(),
        ),
        PrAction::Ready { undo: true, .. } => ("convert", format!("{it} to a draft")),
        PrAction::Ready { .. } => ("mark", format!("{it} ready for review")),
        PrAction::Edit(_) => ("edit", it),
        PrAction::Close { .. } => ("close", it),
        PrAction::Reopen { .. } => ("reopen", it),
        PrAction::UpdateBranch { .. } => ("update", format!("the branch of {it}")),
        PrAction::EnableAutoMerge { .. } => ("enable auto-merge on", it),
        PrAction::DisableAutoMerge { .. } => ("disable auto-merge on", it),
        PrAction::SetFileViewed { path, .. } => ("mark", format!("{path} as viewed")),
    }
}

/// What the question can name besides the action itself.
#[derive(Default)]
pub struct ActionContext<'a> {
    pub pr: Option<&'a PullRequestDetail>,
    pub head_branch: Option<&'a str>,
    /// The branch is pushed here first.
    pub push_to: Option<&'a PushDestination>,
}

pub fn method_words(method: PrMergeMethod) -> &'static str {
    match method {
        PrMergeMethod::Merge => "a merge commit",
        PrMergeMethod::Squash => "one squashed commit",
        PrMergeMethod::Rebase => "rebased commits",
    }
}

fn detail_head(pr: &PullRequestDetail) -> String {
    head_label(&pr.head_ref, pr.is_cross_repository, &pr.head_owner)
}

fn ask(title: &str, lines: Vec<String>, confirm: &str, destructive: bool) -> Question {
    Question {
        title: title.into(),
        message: lines.join("\n\n"),
        confirm: confirm.into(),
        destructive,
    }
}

/// The question put before an action is published. `None` for marking a file
/// viewed, which changes only the reader's own progress.
pub fn describe_action(
    action: &PrAction,
    repository: &str,
    context: &ActionContext,
) -> Option<Question> {
    let published = format!("This is published on GitHub ({repository}) under your account.");
    let pr = context.pr;
    let subject = |number: u64| match pr {
        Some(pr) => format!("#{number} {}", pr.title),
        None => format!("#{number}"),
    };
    Some(match action {
        PrAction::SetFileViewed { .. } => return None,
        PrAction::Create(create) => {
            let head = create
                .head
                .as_deref()
                .map(str::trim)
                .filter(|head| !head.is_empty())
                .or(context.head_branch.filter(|head| !head.is_empty()))
                .unwrap_or("the current branch");
            let a = if create.draft { "a draft" } else { "a" };
            let mut lines = vec![
                format!("Open {a} pull request from {head} into {}?", create.base),
                format!("Title: {}", create.title.trim()),
            ];
            for (name, people) in [
                ("Reviewers", &create.reviewers),
                ("Labels", &create.labels),
                ("Assignees", &create.assignees),
            ] {
                if !people.is_empty() {
                    lines.push(format!("{name}: {}", people.join(", ")));
                }
            }
            lines.push(match context.push_to {
                Some(to) => format!("{head} does not track an existing remote branch, so Waylode first pushes it to {} ({}).", to.remote, to.url),
                None => "Waylode does not push: the branch must already be on GitHub, or gh refuses.".into(),
            });
            lines.push(published);
            let confirm = if context.push_to.is_some() {
                "Push and Open Pull Request"
            } else {
                "Open Pull Request"
            };
            ask("Open Pull Request", lines, confirm, false)
        }
        PrAction::Review {
            number,
            verdict,
            body,
            commit_id,
            comments,
        } => {
            let verb = match verdict {
                PrReviewVerdict::Approve => "Approve",
                PrReviewVerdict::RequestChanges => "Request changes on",
                PrReviewVerdict::Comment => "Comment on",
            };
            let approves = *verdict == PrReviewVerdict::Approve;
            let commit = commit_id
                .as_deref()
                .or(pr.map(|pr| pr.head_oid.as_str()))
                .unwrap_or_default();
            let mut lines = vec![format!("{verb} {}?", subject(*number))];
            if !comments.is_empty() {
                let count = comments.len();
                let s = if count == 1 { "" } else { "s" };
                let pinned = if commit.is_empty() {
                    String::new()
                } else {
                    format!(" pinned to {}", short_hash(commit))
                };
                lines.push(format!("Includes {count} inline comment{s}{pinned}."));
            }
            if approves && !commit.is_empty() {
                lines.push(format!(
                    "Approves commit {}. If the head has moved past it, nothing is approved.",
                    short_hash(commit)
                ));
            }
            let text = body.trim();
            lines.push(if !text.is_empty() {
                format!("Review text:\n{text}")
            } else if comments.is_empty() {
                "No review text.".into()
            } else {
                "No summary text.".into()
            });
            lines.push(published);
            if approves {
                ask("Approve Pull Request", lines, "Approve", false)
            } else {
                ask("Submit Review", lines, "Submit Review", false)
            }
        }
        PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid,
            ..
        } => {
            let route = pr
                .map(|pr| format!(" from {} into {}", detail_head(pr), pr.base_ref))
                .unwrap_or_default();
            let mut lines = vec![
                format!("Merge {}{route} as {}?", subject(*number), method_words(*method)),
                format!("Only if its head is still {} — a newer push makes gh refuse rather than merge commits not shown here.", short_hash(head_oid)),
            ];
            if *delete_branch {
                lines.push(match pr {
                    Some(pr) if pr.is_cross_repository => format!(
                        "The branch {} is in a fork, so it is not deleted.",
                        detail_head(pr)
                    ),
                    _ => {
                        let name = pr.map(|pr| format!(" {}", pr.head_ref)).unwrap_or_default();
                        format!("The branch{name} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.")
                    }
                });
            }
            lines.push(format!("{published} A merge cannot be undone from here."));
            ask("Merge Pull Request", lines, "Merge", true)
        }
        PrAction::Comment { number, body } => ask(
            "Post Pull Request Comment",
            vec![
                format!("Post a comment on {}?", subject(*number)),
                format!("Comment text:\n{}", body.trim()),
                published,
            ],
            "Post Comment",
            false,
        ),
        PrAction::ToggleChecklistItem {
            number,
            item_index,
            expected_checked,
            item_label,
            ..
        } => {
            let verb = if *expected_checked {
                "Uncheck"
            } else {
                "Check off"
            };
            let item = match item_label.trim() {
                "" => format!("checklist item #{}", item_index + 1),
                label => format!("\"{label}\""),
            };
            ask(
                "Update Pull Request Checklist",
                vec![
                    format!("{verb} {item} in {}?", subject(*number)),
                    "Waylode re-fetches the pull request description first and refuses to save if it changed on GitHub.".into(),
                    published,
                ],
                if *expected_checked { "Uncheck Item" } else { "Check Off Item" },
                false,
            )
        }
        PrAction::ReplyThread { number, body, .. } => ask(
            "Reply to Review Thread",
            vec![
                format!("Post a reply in a review thread on {}?", subject(*number)),
                format!("Reply text:\n{}", body.trim()),
                published,
            ],
            "Post Reply",
            false,
        ),
        PrAction::ResolveThread {
            number, resolved, ..
        } => {
            let verb = if *resolved { "Resolve" } else { "Unresolve" };
            ask(
                &format!("{verb} Review Thread"),
                vec![
                    format!("{verb} this review thread on {}?", subject(*number)),
                    published,
                ],
                verb,
                false,
            )
        }
        PrAction::Ready { number, undo: true } => ask(
            "Convert to Draft",
            vec![
                format!("Convert {} back to a draft?", subject(*number)),
                "It can't be merged until it is marked ready again.".into(),
                published,
            ],
            "Convert to Draft",
            false,
        ),
        PrAction::Ready { number, .. } => ask(
            "Mark Ready for Review",
            vec![
                format!("Mark {} ready for review?", subject(*number)),
                "GitHub then asks any code owners to review it.".into(),
                published,
            ],
            "Mark Ready",
            false,
        ),
        PrAction::Edit(edit) => {
            let mut lines = vec![format!("Save these changes to {}?", subject(edit.number))];
            if let Some(title) = &edit.title {
                lines.push(format!("New title: {}", title.trim()));
            }
            if let Some(base) = &edit.base {
                let from = pr
                    .map(|pr| format!("{} → ", pr.base_ref))
                    .unwrap_or_default();
                lines.push(format!("Base branch: {from}{base}"));
            }
            if let Some(body) = &edit.body {
                lines.push(
                    if body.trim().is_empty() {
                        "The description is removed."
                    } else {
                        "The description is replaced with your text."
                    }
                    .into(),
                );
                lines.push("Waylode reads the description again first and refuses to save if it changed on GitHub.".into());
            }
            lines.push(published);
            ask("Edit Pull Request", lines, "Save Changes", false)
        }
        PrAction::Close { number } => {
            let branch = pr
                .map(|pr| format!(" {}", detail_head(pr)))
                .unwrap_or_default();
            ask(
                "Close Pull Request",
                vec![
                    format!("Close {} without merging it?", subject(*number)),
                    format!("The branch{branch} is kept, and the pull request can be reopened."),
                    published,
                ],
                "Close Pull Request",
                true,
            )
        }
        PrAction::Reopen { number } => ask(
            "Reopen Pull Request",
            vec![format!("Reopen {}?", subject(*number)), published],
            "Reopen",
            false,
        ),
        PrAction::UpdateBranch { number, rebase } => {
            let head = pr.map_or_else(|| format!("the branch of #{number}"), detail_head);
            let base = pr.map_or("its base branch", |pr| pr.base_ref.as_str());
            let (title, body, confirm) = if *rebase {
                (
                    "Rebase Pull Request Branch",
                    format!(
                        "Rebase {head} onto {base} on GitHub? This rewrites the commits of {head}."
                    ),
                    "Rebase Branch",
                )
            } else {
                (
                    "Update Pull Request Branch",
                    format!("Merge {base} into {head} on GitHub?"),
                    "Update Branch",
                )
            };
            ask(
                title,
                vec![
                    body,
                    "Local copies of the branch are not changed: pull before you commit to it again."
                        .into(),
                    published,
                ],
                confirm,
                *rebase,
            )
        }
        PrAction::EnableAutoMerge {
            number,
            method,
            head_oid,
            ..
        } => {
            let route = pr
                .map(|pr| format!(" from {} into {}", detail_head(pr), pr.base_ref))
                .unwrap_or_default();
            ask(
                "Enable Auto-Merge",
                vec![
                    format!("Enable auto-merge on {}{route} as {}?", subject(*number), method_words(*method)),
                    "GitHub then merges it by itself once the base branch's requirements are met. If they are met already, it may merge right away.".into(),
                    format!("Turned on only if its head is still {}. Commits pushed later are merged with it.", short_hash(head_oid)),
                    "Waylode does not delete the branch.".into(),
                    format!("{published} A merge cannot be undone from here."),
                ],
                "Enable Auto-Merge",
                true,
            )
        }
        PrAction::DisableAutoMerge { number } => ask(
            "Disable Auto-Merge",
            vec![
                format!("Disable auto-merge on {}?", subject(*number)),
                published,
            ],
            "Disable Auto-Merge",
            false,
        ),
    })
}

pub const MANVI_REFUSED: &str = "Manvi refuses this change from Waylode, so nothing was sent. You can make it on GitHub, if your organization allows it.";

/// The branch as GitHub names it, or `None` when the remotes do not say.
pub fn compare_ref(
    branch: &str,
    remotes: &[GitHubRemoteOption],
    pushed_to: &str,
) -> Option<String> {
    let known = remotes.is_empty()
        || (remotes.iter().any(|r| r.selected) && remotes.iter().any(|r| r.name == pushed_to));
    (known && !branch.is_empty()).then(|| compare_head(branch, remotes, pushed_to))
}

/// A change Manvi refused, for the page where a person can make it.
pub enum Change<'a> {
    Issue,
    Create {
        base: &'a str,
        head: Option<&'a str>,
    },
    Number(u64),
}

pub fn change_page(repository: &str, change: &Change) -> Option<String> {
    let host = match repository.split('/').count() {
        0 | 1 => return None,
        2 => "github.com/",
        _ => "",
    };
    let repo = format!("https://{host}{repository}");
    match change {
        Change::Issue => Some(format!("{repo}/issues/new")),
        Change::Create { base, head } => compare_url(&repo, base, head.unwrap_or_default()),
        Change::Number(number) => Some(format!("{repo}/pull/{number}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{CreateAction, DevmapSeed, LowDisk, PrReviewComment};

    const REPO: &str = "acme/gitpulse";

    fn pr() -> PullRequestDetail {
        PullRequestDetail {
            number: 7,
            title: "Add search".into(),
            state: "OPEN".into(),
            head_ref: "feat/search".into(),
            base_ref: "main".into(),
            head_oid: "c".repeat(40),
            ..Default::default()
        }
    }

    fn asked(action: PrAction, pr: &PullRequestDetail) -> Question {
        let context = ActionContext {
            pr: Some(pr),
            head_branch: Some("feat/x"),
            push_to: None,
        };
        describe_action(&action, REPO, &context).unwrap()
    }

    fn create() -> CreateAction {
        CreateAction {
            title: "t".into(),
            base: "main".into(),
            ..Default::default()
        }
    }

    fn review(
        verdict: PrReviewVerdict,
        body: &str,
        commit: Option<&str>,
        comments: usize,
    ) -> PrAction {
        PrAction::Review {
            number: 7,
            verdict,
            body: body.into(),
            commit_id: commit.map(str::to_string),
            comments: vec![PrReviewComment::default(); comments],
        }
    }

    fn merge(delete_branch: bool) -> PrAction {
        PrAction::Merge {
            number: 7,
            method: PrMergeMethod::Squash,
            delete_branch,
            head_oid: "c".repeat(40),
            override_preflight: false,
            override_reason: None,
        }
    }

    #[test]
    fn every_question_says_it_is_published_and_where() {
        for action in [
            PrAction::Create(create()),
            review(PrReviewVerdict::Approve, "", None, 0),
            merge(false),
            PrAction::Comment {
                number: 7,
                body: "Looks good!".into(),
            },
            PrAction::ToggleChecklistItem {
                number: 7,
                item_index: 0,
                expected_checked: false,
                expected_body: "- [ ] Verify build".into(),
                item_label: "Verify build".into(),
            },
        ] {
            assert!(asked(action, &pr())
                .message
                .contains("published on GitHub (acme/gitpulse)"));
        }
    }

    #[test]
    fn a_merge_names_its_head_and_the_deletion() {
        let asked = asked(merge(true), &pr());
        assert!(asked.destructive);
        for says in [
            "Merge #7 Add search from feat/search into main as one squashed commit?",
            "Only if its head is still ccccccc",
            "deleted on GitHub and locally",
            "cannot be undone",
        ] {
            assert!(asked.message.contains(says), "{says}");
        }
    }

    #[test]
    fn a_forks_branch_has_its_owner_and_is_not_deleted() {
        let fork = PullRequestDetail {
            head_ref: "main".into(),
            is_cross_repository: true,
            head_owner: "contributor".into(),
            ..pr()
        };
        let message = asked(merge(true), &fork).message;
        assert!(message.contains("from contributor:main into main as one squashed commit?"));
        assert!(message.contains("The branch contributor:main is in a fork, so it is not deleted."));
        assert!(!message.contains("deleted on GitHub and locally"));
        assert!(asked(PrAction::Close { number: 7 }, &fork)
            .message
            .contains("contributor:main is kept"));
    }

    #[test]
    fn a_new_pull_request_says_whether_it_pushes() {
        let action = PrAction::Create(CreateAction {
            title: " Add search ".into(),
            draft: true,
            ..create()
        });
        let to = PushDestination {
            remote: "company".into(),
            url: "git@github.com:acme/app.git".into(),
        };
        let mut context = ActionContext {
            head_branch: Some("feat/search"),
            ..Default::default()
        };
        let asked = describe_action(&action, REPO, &context).unwrap();
        assert!(asked
            .message
            .contains("Open a draft pull request from feat/search into main?"));
        assert!(asked.message.contains("Waylode does not push"));
        context.push_to = Some(&to);
        let pushed = describe_action(&action, REPO, &context).unwrap();
        assert!(pushed.message.contains("feat/search does not track an existing remote branch, so Waylode first pushes it to company (git@github.com:acme/app.git)."));
        assert!(!pushed.message.contains("does not push"));
        assert_eq!(pushed.confirm, "Push and Open Pull Request");
    }

    #[test]
    fn a_new_pull_request_lists_who_is_asked() {
        let message = asked(
            PrAction::Create(CreateAction {
                base: "feat/b1".into(),
                head: Some("feat/b2".into()),
                reviewers: vec!["alice".into()],
                labels: vec!["enhancement".into()],
                assignees: vec!["bharath".into()],
                ..create()
            }),
            &pr(),
        )
        .message;
        for says in [
            "Open a pull request from feat/b2 into feat/b1?",
            "Reviewers: alice",
            "Labels: enhancement",
            "Assignees: bharath",
        ] {
            assert!(message.contains(says), "{says}");
        }
    }

    #[test]
    fn a_review_counts_its_comments_and_names_its_commit() {
        let request = asked(
            review(
                PrReviewVerdict::RequestChanges,
                "",
                Some("6b162b8ea8901228e2e6eca384eed34c40fbf3a7"),
                2,
            ),
            &pr(),
        );
        assert_eq!(request.title, "Submit Review");
        assert!(request
            .message
            .contains("Request changes on #7 Add search?"));
        assert!(request
            .message
            .contains("Includes 2 inline comments pinned to 6b162b8."));
        assert!(request.message.contains("No summary text."));
        let single = asked(
            review(PrReviewVerdict::Comment, "Looks close", None, 1),
            &pr(),
        );
        assert!(single
            .message
            .contains("Includes 1 inline comment pinned to ccccccc."));
        assert!(single.message.contains("Review text:\nLooks close"));
        let approve = asked(
            review(PrReviewVerdict::Approve, "", Some(&"d".repeat(40)), 0),
            &pr(),
        );
        assert!(approve.message.contains(
            "Approves commit ddddddd. If the head has moved past it, nothing is approved."
        ));
    }

    #[test]
    fn threads_comments_and_checklists_are_quoted() {
        let reply = asked(
            PrAction::ReplyThread {
                number: 7,
                thread_id: "PRRT_1".into(),
                body: " Fixed in the last commit. ".into(),
            },
            &pr(),
        );
        assert!(reply
            .message
            .contains("Reply text:\nFixed in the last commit.\n"));
        for (resolved, verb) in [(true, "Resolve"), (false, "Unresolve")] {
            let asked = asked(
                PrAction::ResolveThread {
                    number: 7,
                    thread_id: "PRRT_1".into(),
                    resolved,
                },
                &pr(),
            );
            assert_eq!(asked.confirm, verb);
            assert!(asked
                .message
                .contains(&format!("{verb} this review thread on #7 Add search?")));
        }
        let toggle = asked(
            PrAction::ToggleChecklistItem {
                number: 7,
                item_index: 1,
                expected_checked: false,
                expected_body: "- [ ] A\n- [ ] Verify tests".into(),
                item_label: "Verify tests".into(),
            },
            &pr(),
        );
        assert_eq!(toggle.confirm, "Check Off Item");
        assert!(toggle
            .message
            .contains("Check off \"Verify tests\" in #7 Add search?"));
        assert!(toggle
            .message
            .contains("refuses to save if it changed on GitHub"));
    }

    #[test]
    fn lifecycle_questions_name_the_pull_request() {
        for (action, says) in [
            (
                PrAction::Ready {
                    number: 7,
                    undo: false,
                },
                "Mark #7 Add search ready for review?",
            ),
            (
                PrAction::Ready {
                    number: 7,
                    undo: true,
                },
                "Convert #7 Add search back to a draft?",
            ),
            (PrAction::Reopen { number: 7 }, "Reopen #7 Add search?"),
            (
                PrAction::UpdateBranch {
                    number: 7,
                    rebase: false,
                },
                "Merge main into feat/search on GitHub?",
            ),
            (
                PrAction::Edit(EditAction {
                    number: 7,
                    base: Some("develop".into()),
                    ..Default::default()
                }),
                "Base branch: main → develop",
            ),
            (
                PrAction::DisableAutoMerge { number: 7 },
                "Disable auto-merge on #7 Add search?",
            ),
        ] {
            let asked = asked(action, &pr());
            assert!(asked.message.contains(says), "{says}");
            assert!(!asked.destructive);
        }
        let close = asked(PrAction::Close { number: 7 }, &pr());
        assert!(close.destructive);
        assert!(close.message.contains("The branch feat/search is kept"));
        let rebase = asked(
            PrAction::UpdateBranch {
                number: 7,
                rebase: true,
            },
            &pr(),
        );
        assert!(rebase.destructive);
        assert!(rebase
            .message
            .contains("rewrites the commits of feat/search"));
        let auto = asked(
            PrAction::EnableAutoMerge {
                number: 7,
                method: PrMergeMethod::Squash,
                head_oid: "a".repeat(40),
                override_preflight: false,
                override_reason: None,
            },
            &pr(),
        );
        assert!(auto.destructive);
        for says in [
            "as one squashed commit?",
            "it may merge right away",
            "aaaaaaa",
            "Waylode does not delete the branch.",
            "A merge cannot be undone from here.",
        ] {
            assert!(auto.message.contains(says), "{says}");
        }
    }

    #[test]
    fn an_edit_sends_only_what_changed() {
        let before = PullRequestDetail {
            body: "One\r\nTwo".into(),
            ..pr()
        };
        let edit = |title, base, body| pull_request_edit(&before, &EditForm { title, base, body });
        assert_eq!(edit("Add search", "main", "One\nTwo"), None);
        assert_eq!(edit(" ", "main", "One\nTwo"), None);
        assert_eq!(edit("Add search", "", "One\nTwo"), None);
        assert_eq!(
            edit("Search ", "main", "One\nTwo").unwrap(),
            EditAction {
                number: 7,
                title: Some("Search".into()),
                ..Default::default()
            }
        );
        let body = edit("Add search", "main", "One\nThree").unwrap();
        assert_eq!(body.body.as_deref(), Some("One\r\nThree"));
        assert_eq!(body.expected_body.as_deref(), Some("One\r\nTwo"));
        let cut = PullRequestDetail {
            body_truncated: true,
            ..before.clone()
        };
        let form = EditForm {
            title: "Add search",
            base: "main",
            body: "Three",
        };
        assert_eq!(pull_request_edit(&cut, &form), None);
    }

    #[test]
    fn a_failure_names_what_did_not_go_through() {
        let of = |action: PrAction| {
            let (verb, object) = action_failure(&action);
            format!("{verb} {object}")
        };
        assert_eq!(of(PrAction::Close { number: 7 }), "close #7");
        assert_eq!(
            of(PrAction::Ready {
                number: 7,
                undo: false
            }),
            "mark #7 ready for review"
        );
        assert_eq!(
            of(PrAction::UpdateBranch {
                number: 7,
                rebase: false
            }),
            "update the branch of #7"
        );
        assert_eq!(
            of(PrAction::DisableAutoMerge { number: 7 }),
            "disable auto-merge on #7"
        );
    }

    #[test]
    fn a_write_away_from_origin_is_said() {
        let target = |apart| GitHubWriteTarget {
            repository: "acme/app".into(),
            apart_from_origin: apart,
        };
        assert_eq!(
            elsewhere_notice(Some(&target(true))),
            "This goes to acme/app, not to origin."
        );
        assert_eq!(elsewhere_notice(Some(&target(false))), "");
        assert_eq!(elsewhere_notice(None), "");
    }

    fn opened() -> PrWorktreeOpened {
        PrWorktreeOpened {
            path: "/work/gitpulse.pr-7".into(),
            branch: "pr/7".into(),
            created: Some(WorktreeCreated::default()),
            ..Default::default()
        }
    }

    #[test]
    fn a_worktree_answer_says_each_step_that_did_not_happen() {
        assert_eq!(
            describe_worktree(&opened()),
            "Opened worktree pr/7 at /work/gitpulse.pr-7"
        );
        let reused = PrWorktreeOpened {
            reused: true,
            created: None,
            update_error: Some("The local branch cannot fast-forward".into()),
            ..opened()
        };
        let text = describe_worktree(&reused);
        assert!(text.starts_with("Reused worktree pr/7"));
        assert!(text.contains("pr/7 was not brought up to the pull request head: The local"));
        let poor = PrWorktreeOpened {
            created: Some(WorktreeCreated {
                cache_error: Some("node_modules: permission denied".into()),
                hook_error: Some("exit 1".into()),
                low_disk: Some(LowDisk {
                    skipped: vec!["target".into()],
                }),
                disk_unknown: true,
                devmap: Some(DevmapSeed {
                    status: "failed".into(),
                    error: Some("no store".into()),
                    reason: None,
                }),
                ..Default::default()
            }),
            ..opened()
        };
        let text = describe_worktree(&poor);
        for says in [
            "build caches were not copied: node_modules: permission denied",
            "post-create hook did not finish",
            "for want of disk: target",
            "Free disk space couldn't be read",
            "Code map setup failed: no store",
        ] {
            assert!(text.contains(says), "{says}");
        }
    }

    #[test]
    fn a_refused_change_has_a_page_on_github() {
        assert_eq!(
            change_page("acme/app", &Change::Number(7)).unwrap(),
            "https://github.com/acme/app/pull/7"
        );
        assert_eq!(
            change_page("ghe.example.com/acme/app", &Change::Issue).unwrap(),
            "https://ghe.example.com/acme/app/issues/new"
        );
        let create = Change::Create {
            base: "main",
            head: Some("feat/x"),
        };
        assert!(change_page("acme/app", &create)
            .unwrap()
            .contains("/compare/main...feat%2Fx"));
        let unknown = Change::Create {
            base: "main",
            head: None,
        };
        assert_eq!(change_page("acme/app", &unknown), None);
        assert_eq!(change_page("app", &Change::Issue), None);
    }

    #[test]
    fn a_branch_is_named_only_when_the_remotes_say_whose_it_is() {
        assert_eq!(compare_ref("feat", &[], "origin").as_deref(), Some("feat"));
        let only = [GitHubRemoteOption {
            name: "upstream".into(),
            selected: true,
            ..Default::default()
        }];
        assert_eq!(compare_ref("feat", &only, "origin"), None);
        assert_eq!(compare_ref("", &[], "origin"), None);
    }

    #[test]
    fn a_verdict_is_added_to_what_was_done() {
        let clean = PolicyVerdict {
            status: PolicyStatus::Allowed,
            ..Default::default()
        };
        assert_eq!(
            with_verdict("Checked out", &clean),
            "Checked out — Policy: clean"
        );
    }
}
