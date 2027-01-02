// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs a stack sync: pushes, pull requests and their tables, in the order of
//! `executeSubmitStack` in `CodeStackViewer.svelte`.

use std::collections::HashMap;

use super::submit::{
    create_action, created_pull_request, fill_stack_tables, push_remotes, stack_read_note, Created,
    PlanItem, StackPrPlan, SyncAction,
};
use crate::backend::WorkBackend;
use crate::ui::Progress;
use crate::wire::{GitHubWriteTarget, PrAction, PullRequestInfo};

/// What GitHub said before a plan: its open pull requests, where a change goes,
/// and what could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitHubRead {
    pub prs: Vec<PullRequestInfo>,
    /// `None` when the repository could not be confirmed: then nothing is sent.
    pub target: Option<GitHubWriteTarget>,
    pub note: Option<String>,
}

pub fn repository_ref(host: &str, owner: &str, repo: &str) -> String {
    if host.is_empty() || host.eq_ignore_ascii_case("github.com") {
        format!("{owner}/{repo}")
    } else {
        format!("{host}/{owner}/{repo}")
    }
}

pub fn read_github(backend: &dyn WorkBackend, repo: &str) -> GitHubRead {
    let target = backend.github_write_target(repo).ok();
    match backend.github_context(repo) {
        Ok(context) => {
            // Numbers from a listing of another repository would be retargeted
            // in this one.
            let listed = repository_ref(&context.host, &context.owner, &context.repo);
            let same = |t: &GitHubWriteTarget| !context.owner.is_empty() && t.repository == listed;
            GitHubRead {
                target: target.filter(same),
                note: stack_read_note(Ok(&context)),
                prs: context.pull_requests,
            }
        }
        Err(error) => GitHubRead {
            note: stack_read_note(Err(&error)),
            ..Default::default()
        },
    }
}

/// What the person chose in the preview.
#[derive(Clone, Debug)]
pub struct Sync {
    pub repo: String,
    /// The repository the preview named; the pull requests go nowhere else.
    pub repository: String,
    pub plan: StackPrPlan,
    pub titles: HashMap<String, String>,
    pub push: bool,
    pub draft: bool,
    /// Opened by an earlier run of this preview, and not opened again.
    pub created: Created,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncEnd {
    pub created: Created,
    pub summary: Option<String>,
    pub error: Option<String>,
}

impl Sync {
    /// Where each branch goes. One that would be refused refuses the sync,
    /// before any is pushed.
    pub fn remotes(&self, backend: &dyn WorkBackend) -> Result<HashMap<String, String>, String> {
        if !self.push {
            return Ok(HashMap::new());
        }
        push_remotes(&self.plan, |branch, remote| {
            let to = backend.push_destination(&self.repo, branch, Some(true), remote)?;
            Ok(to.remote)
        })
    }

    fn create(&self, item: &PlanItem, created: &Created, to: &HashMap<String, String>) -> PrAction {
        let title = self.titles.get(&item.branch).map(String::as_str);
        let to = to.get(&item.branch).map(String::as_str);
        create_action(&self.plan, item, created, title, self.draft, to)
    }

    pub fn run(
        &self,
        backend: &dyn WorkBackend,
        to: &HashMap<String, String>,
        progress: &Progress,
    ) -> SyncEnd {
        let mut end = SyncEnd {
            created: self.created.clone(),
            ..Default::default()
        };
        let (mut pushed, mut opened, mut moved) = (0, 0, 0);
        let ran = self.steps(backend, to, progress, &mut end.created, |step| match step {
            Step::Pushed => pushed += 1,
            Step::Opened => opened += 1,
            Step::Moved => moved += 1,
        });
        let filled = match ran {
            Ok(()) => {
                progress.set("Updating the stack tables\u{2026}");
                let (repo, repository) = (&self.repo, &self.repository);
                fill_stack_tables(
                    &self.plan,
                    &end.created,
                    |number| backend.github_pr_view(repo, number),
                    |action| {
                        backend
                            .github_pr_action(repo, &action, repository)
                            .map(drop)
                    },
                )
            }
            Err(error) => {
                end.error = Some(error);
                Default::default()
            }
        };
        let parts = [
            (pushed, "Pushed", "branch(es)"),
            (opened, "Created", "chained PR(s)"),
            (moved, "Retargeted", "PR(s)"),
            (filled.updated, "Updated", "stack table(s)"),
        ];
        let parts: Vec<String> = parts
            .iter()
            .filter(|(n, _, _)| *n > 0)
            .map(|(n, did, what)| format!("{did} {n} {what}"))
            .collect();
        if !parts.is_empty() {
            end.summary = Some(parts.join(" \u{b7} "));
        } else if end.error.is_none() && filled.failed.is_empty() {
            end.summary = Some("Stack is already in sync.".into());
        }
        if !filled.failed.is_empty() {
            end.error = Some(format!(
                "Couldn't update the stack table of {}",
                filled.failed.join("; ")
            ));
        }
        end
    }

    fn steps(
        &self,
        backend: &dyn WorkBackend,
        to: &HashMap<String, String>,
        progress: &Progress,
        created: &mut Created,
        mut did: impl FnMut(Step),
    ) -> Result<(), String> {
        let (repo, repository) = (&self.repo, &self.repository);
        // Every pull request is checked before the first push, so a refusal
        // leaves none of the stack published.
        for item in &self.plan.items {
            if item.action != SyncAction::Create || created.contains_key(&item.branch) {
                continue;
            }
            progress.set(format!(
                "Checking {} \u{2192} {}\u{2026}",
                item.branch, item.base_branch
            ));
            let action = self.create(item, created, to);
            let base = to.contains_key(&item.base_branch);
            backend.github_pr_create_check(repo, &action, repository, base)?;
        }
        for item in &self.plan.items {
            if self.push && item.needs_push {
                progress.set(format!("Pushing {}\u{2026}", item.branch));
                let remote = item.rewrites.as_ref().map(|r| r.remote.as_str());
                let force = Some(remote.is_some());
                backend.push(repo, remote, Some(&item.branch), force, None)?;
                did(Step::Pushed);
            }
            match (&item.action, &item.existing_pr) {
                (SyncAction::Create, _) if !created.contains_key(&item.branch) => {
                    progress.set(format!(
                        "Creating PR for {} \u{2192} {}\u{2026}",
                        item.branch, item.base_branch
                    ));
                    let action = self.create(item, created, to);
                    let told = backend.github_pr_action(repo, &action, repository)?;
                    if let Some(link) = created_pull_request(&told.output) {
                        created.insert(item.branch.clone(), link);
                    }
                    did(Step::Opened);
                }
                (SyncAction::UpdateBase, Some(pr)) => {
                    let number = pr.number;
                    progress.set(format!(
                        "Retargeting #{number} to {}\u{2026}",
                        item.base_branch
                    ));
                    let action = PrAction::Edit {
                        number,
                        title: None,
                        base: Some(item.base_branch.clone()),
                        body: None,
                        expected_body: None,
                    };
                    backend.github_pr_action(repo, &action, repository)?;
                    did(Step::Moved);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

enum Step {
    Pushed,
    Opened,
    Moved,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Scripted;
    use crate::stack::submit::{plan_stack_pr_chain, PrLink};
    use crate::stack::tree::tests::node;
    use crate::wire::{GitHubContext, Guarded, PullRequestDetail, PushDestination};
    use serde_json::json;

    fn sync() -> Sync {
        let nodes = [
            node("main", None, &["a"]),
            node("a", Some("main"), &["b"]),
            node("b", Some("a"), &[]),
        ];
        Sync {
            repo: "/r".into(),
            repository: "o/r".into(),
            plan: plan_stack_pr_chain(&nodes, "main", &[], &[], None),
            titles: HashMap::from([("a".into(), "First".into())]),
            push: true,
            draft: true,
            created: Created::new(),
        }
    }

    fn host() -> std::sync::Arc<Scripted> {
        let host = Scripted::new();
        let to = PushDestination {
            remote: "origin".into(),
            url: "u".into(),
        };
        host.on("push_destination", to)
            .on("github_pr_create_check", ())
            .on("push", Guarded::allowed("ok".to_string()))
            .on(
                "github_pr_action",
                Guarded::allowed("https://github.com/o/r/pull/1"),
            )
            .then(
                "github_pr_action",
                Guarded::allowed("https://github.com/o/r/pull/2"),
            )
            .on("github_pr_view", PullRequestDetail::default());
        host
    }

    #[test]
    fn everything_is_checked_before_the_first_push() {
        let (host, sync) = (host(), sync());
        let to = sync.remotes(host.as_ref()).unwrap();
        let end = sync.run(host.as_ref(), &to, &Progress::default());
        assert_eq!(end.error, None);
        assert_eq!(
            end.summary.unwrap(),
            "Pushed 2 branch(es) \u{b7} Created 2 chained PR(s)"
        );
        assert_eq!(end.created["b"].number, 2);
        let order = host.order();
        let first = |name| order.iter().position(|n| *n == name).unwrap();
        let last_check = order
            .iter()
            .rposition(|n| *n == "github_pr_create_check")
            .unwrap();
        assert!(last_check < first("push") && first("push") < first("github_pr_action"));
        let opened = &host.calls("github_pr_action")[0];
        assert_eq!(opened["action"]["title"], "First");
        assert_eq!(opened["action"]["draft"], json!(true));
        assert_eq!(opened["action"]["head_remote"], "origin");
        assert_eq!(opened["repository"], "o/r");
    }

    #[test]
    fn a_refused_check_pushes_nothing() {
        let host = host();
        host.fail("github_pr_create_check", "GitHub can't use that fork");
        let end = sync().run(host.as_ref(), &HashMap::new(), &Progress::default());
        assert_eq!(end.error.as_deref(), Some("GitHub can't use that fork"));
        assert_eq!(end.summary, None);
        assert!(host.calls("push").is_empty() && host.calls("github_pr_action").is_empty());
    }

    #[test]
    fn a_second_run_does_not_open_a_pull_request_twice() {
        let host = host();
        host.on(
            "github_pr_action",
            Guarded::allowed("https://github.com/o/r/pull/2"),
        );
        let mut sync = sync();
        let link = PrLink {
            number: 1,
            url: "https://github.com/o/r/pull/1".into(),
        };
        sync.created.insert("a".into(), link);
        sync.run(host.as_ref(), &HashMap::new(), &Progress::default());
        let calls = host.calls("github_pr_action");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["action"]["head"], "b");
    }

    #[test]
    fn a_listing_of_another_repository_confirms_no_target() {
        let host = Scripted::new();
        let target = GitHubWriteTarget {
            repository: "o/r".into(),
            apart_from_origin: false,
        };
        let context = GitHubContext {
            available: true,
            owner: "o".into(),
            repo: "other".into(),
            ..Default::default()
        };
        host.on("github_write_target", target)
            .on("github_context", &context);
        assert_eq!(read_github(host.as_ref(), "/r").target, None);
        host.on(
            "github_context",
            GitHubContext {
                repo: "r".into(),
                ..context
            },
        );
        assert!(read_github(host.as_ref(), "/r").target.is_some());
        host.fail("github_context", "offline");
        let read = read_github(host.as_ref(), "/r");
        assert!(read.target.is_none() && read.note.unwrap().contains("offline"));
    }
}
