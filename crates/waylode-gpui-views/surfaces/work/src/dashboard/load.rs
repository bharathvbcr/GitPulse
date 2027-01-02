// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turns the two reads of the dashboard, the local snapshot and GitHub, into
//! the input of the join. Ported from `work/load.ts` and `githubGlance.ts`.
//! A part that failed is named; the others stand.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::projection::{Inputs, Source, Sources};
use crate::text::count;
use crate::wire::{
    CollisionRisk, FacetResult, GitHubContext, GrantView, IssueInfo, PullRequestInfo, TaskView,
    WorkSnapshot,
};

/// Newest ledger events the join reads.
pub const LEDGER_WINDOW: u32 = 500;
/// One deadline for the whole refresh.
pub const DEADLINE: Duration = Duration::from_secs(20);
pub const LATE: &str = "Dashboard refresh deadline exceeded";

fn why<T>(facet: &FacetResult<T>, or: &str) -> String {
    facet.error.clone().unwrap_or_else(|| or.into())
}

/// Where a store stands that can be missing, and its value when it answered.
fn store<T>(
    facet: FacetResult<T>,
    what: &str,
    state: impl Fn(&T) -> (bool, &str),
) -> (Source, Option<T>) {
    if !facet.ok {
        return (Source::failed(why(&facet, &format!("{what} failed"))), None);
    }
    let Some(value) = facet.value else {
        return (Source::failed(format!("{what} missing")), None);
    };
    match state(&value) {
        // A store that is there and could not be opened is not an absent one.
        (_, error) if !error.is_empty() => (Source::failed(error), None),
        (false, _) => (Source::absent(), None),
        _ => (Source::read(), Some(value)),
    }
}

/// What the collision scan said, and why it could not say all of it.
pub type Collisions = (Option<CollisionRisk>, Option<String>);

fn collisions(facet: FacetResult<CollisionRisk>) -> Collisions {
    let said = facet.error.clone().filter(|error| !error.is_empty());
    let Some(risk) = facet.value else {
        return (
            None,
            Some(said.unwrap_or_else(|| "collision check failed".into())),
        );
    };
    let error = (!facet.ok || !risk.ok).then(|| {
        let own = (!risk.error.is_empty()).then(|| risk.error.clone());
        said.or(own)
            .unwrap_or_else(|| "collision check failed".into())
    });
    (Some(risk), error)
}

fn because(first: &Option<String>) -> String {
    first
        .as_ref()
        .map(|error| format!(" ({error})"))
        .unwrap_or_default()
}

/// The local half of the join.
pub fn read_snapshot(answer: Result<WorkSnapshot, String>) -> (Inputs, Collisions) {
    let mut input = Inputs::default();
    let snapshot = match answer {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let failed = || Source::failed(error.clone());
            input.sources = Sources {
                tasks: failed(),
                worktrees: failed(),
                ledger: failed(),
                grants: failed(),
                github: Source::absent(),
            };
            return (input, (None, Some(error)));
        }
    };
    let sources = &mut input.sources;

    let (source, tasks) = store(snapshot.tasks, "task view", |v: &TaskView| {
        (v.available, &v.error)
    });
    sources.tasks = source;
    input.leases = tasks.map(|view| view.leases).unwrap_or_default();

    match snapshot.worktrees {
        FacetResult {
            ok: true,
            value: Some(list),
            ..
        } => {
            sources.worktrees = Source::read();
            input.worktrees = list.into_iter().map(Arc::new).collect();
            let source = &mut sources.worktrees;
            if let Some(ops) = snapshot.operations.value {
                if ops.truncated {
                    source.note(&format!(
                        "only the first {} of {} worktrees were probed for parked operations",
                        ops.probed, ops.total_candidates
                    ));
                }
                if ops.failed > 0 {
                    let of = count(ops.failed, "worktree");
                    source.note(&format!(
                        "couldn't read parked operations for {of}{}",
                        because(&ops.first_error)
                    ));
                } else if let Some(error) = snapshot
                    .operations
                    .error
                    .filter(|_| !snapshot.operations.ok)
                {
                    source.note(&error);
                }
                input.operations = ops.by_path;
            } else if !snapshot.operations.ok {
                source.note(&why(&snapshot.operations, "parked operations failed"));
            }
            if input.worktrees.is_empty() {
                // Nothing to bind.
            } else if let Some(binds) = snapshot.bindings.value {
                if binds.failed > 0 {
                    let of = count(binds.failed, "worktree");
                    source.note(&format!(
                        "couldn't read task binding for {of}{}",
                        because(&binds.first_error)
                    ));
                } else if let Some(error) =
                    snapshot.bindings.error.filter(|_| !snapshot.bindings.ok)
                {
                    source.note(&error);
                }
                if binds.truncated {
                    source.note(&format!(
                        "only the first {} of {} worktrees had their task binding resolved",
                        binds.looked_up, binds.total_worktrees
                    ));
                }
                input.bindings = binds.by_path;
                input.bindings.retain(|_, task| !task.is_empty());
            } else if !snapshot.bindings.ok {
                source.note(&why(&snapshot.bindings, "task bindings failed"));
            }
        }
        failed => sources.worktrees = Source::failed(why(&failed, "worktree listing failed")),
    }

    match snapshot.ledger {
        FacetResult {
            ok: true,
            value: Some(events),
            ..
        } => {
            sources.ledger = Source::read();
            input.events = events;
        }
        failed => sources.ledger = Source::failed(why(&failed, "ledger tail failed")),
    }

    let (source, grants) = store(snapshot.grants, "grants view", |v: &GrantView| {
        (v.available, &v.error)
    });
    sources.grants = source;
    input.grants = grants.map(|view| view.grants).unwrap_or_default();

    let error = (!snapshot.scopes.ok).then(|| why(&snapshot.scopes, "task scopes failed"));
    if let Some(scopes) = snapshot.scopes.value {
        if scopes.truncated {
            sources.tasks.note(&format!(
                "titles loaded for {} of {} tasks; other rows use task IDs",
                scopes.requested, scopes.total_task_ids
            ));
        }
        if error.is_none() {
            let named = scopes
                .items
                .into_iter()
                .filter(|scope| !scope.title.is_empty());
            input.titles = named
                .map(|scope| (scope.id, scope.title))
                .collect::<HashMap<_, _>>();
        }
    }
    if let Some(error) = error {
        sources.tasks.note(&format!(
            "task titles couldn't be read ({error}); using task IDs"
        ));
    }
    (input, collisions(snapshot.collisions))
}

/// The GitHub half of the join. A list that failed inside a good answer makes
/// this source incomplete: no runs and runs nobody could read are two things.
pub fn read_github(answer: &Result<GitHubContext, String>, input: &mut Inputs) {
    let github = match answer {
        Ok(github) => github,
        Err(error) => return input.sources.github = Source::failed(error.clone()),
    };
    if let Some(error) = github.error.as_ref().filter(|error| !error.is_empty()) {
        input.sources.github = Source::failed(error.clone());
        return;
    }
    if !github.available {
        input.sources.github = Source::absent();
        return;
    }
    let cut = |is_cut: bool, what: &str| is_cut.then(|| format!("{what} list truncated"));
    let mut details: Vec<String> = [&github.prs_error, &github.runs_error]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    details.extend(github.warnings.iter().cloned());
    details.extend(cut(github.prs_truncated, "pull request"));
    details.extend(cut(github.runs_truncated, "workflow run"));
    details.retain(|detail| !detail.is_empty());
    input.sources.github = if details.is_empty() {
        Source::read()
    } else {
        Source::failed(details.join("; "))
    };
    input.pull_requests = github.pull_requests.iter().cloned().map(Arc::new).collect();
    input.runs = github.workflow_runs.iter().cloned().map(Arc::new).collect();
}

/// One list of GitHub for the cards: the last good answer, and why the latest
/// read failed.
#[derive(Clone, Debug, PartialEq)]
pub struct GlanceList<T> {
    /// `None` until a read answered.
    pub items: Option<Vec<T>>,
    /// The host cut the list, so its length is a lower bound.
    pub truncated: bool,
    pub at: Option<i64>,
    pub error: Option<String>,
}

impl<T> Default for GlanceList<T> {
    fn default() -> Self {
        Self {
            items: None,
            truncated: false,
            at: None,
            error: None,
        }
    }
}

impl<T: Clone> GlanceList<T> {
    fn next(&mut self, error: Option<String>, items: &[T], truncated: bool, at: i64) {
        self.error = error.filter(|error| !error.is_empty());
        if self.error.is_none() {
            (self.items, self.truncated, self.at) = (Some(items.to_vec()), truncated, Some(at));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Glance {
    pub pull_requests: GlanceList<PullRequestInfo>,
    pub issues: GlanceList<IssueInfo>,
    /// An ordinary state, not a failure.
    pub no_remote: bool,
    /// The login that is signed in.
    pub viewer: Option<String>,
}

/// What the host says for a repository without a GitHub remote (`github/mod.rs`).
const NO_REMOTE: &str = "No GitHub remote configured";

impl Glance {
    pub fn note(&mut self, answer: &Result<GitHubContext, String>, at: i64) {
        let whole = match answer {
            Ok(github) if github.error.as_deref() == Some(NO_REMOTE) => {
                *self = Self {
                    no_remote: true,
                    ..Default::default()
                };
                return;
            }
            Ok(github) => github
                .error
                .clone()
                .filter(|error| !error.is_empty())
                .or_else(|| (!github.available).then(|| "GitHub isn't available here.".into())),
            Err(error) if error.is_empty() => Some("The read failed.".into()),
            Err(error) => Some(error.clone()),
        };
        self.no_remote = false;
        match answer {
            Ok(github) if whole.is_none() => {
                self.pull_requests.next(
                    github.prs_error.clone(),
                    &github.pull_requests,
                    github.prs_truncated,
                    at,
                );
                self.issues.next(
                    github.issues_error.clone(),
                    &github.issues,
                    github.issues_truncated,
                    at,
                );
                self.viewer = github
                    .viewer_login
                    .clone()
                    .filter(|login| !login.is_empty());
            }
            // The login is kept as the lists are: they belong together.
            _ => {
                self.pull_requests.next(whole.clone(), &[], false, at);
                self.issues.next(whole, &[], false, at);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::projection::tests::{parked, pr, run, worktree};
    use super::super::projection::{project, Projection};
    use super::*;
    use crate::wire::{BindingsFacet, OperationsFacet, ScopesFacet, TaskLease, TaskScope};

    pub fn snapshot() -> WorkSnapshot {
        let lease = TaskLease {
            task_id: "TASK-1".into(),
            status: "in_progress".into(),
            ..Default::default()
        };
        let scope = TaskScope {
            id: "TASK-1".into(),
            title: "Close the gate bypass".into(),
            ..Default::default()
        };
        WorkSnapshot {
            tasks: FacetResult::ok(TaskView {
                available: true,
                leases: vec![lease],
                ..Default::default()
            }),
            worktrees: FacetResult::ok(vec![worktree("/repo", Some("main"))]),
            operations: FacetResult::ok(OperationsFacet {
                by_path: [("/repo".to_string(), None)].into(),
                total_candidates: 1,
                probed: 1,
                ..Default::default()
            }),
            bindings: FacetResult::ok(BindingsFacet {
                total_worktrees: 1,
                looked_up: 1,
                ..Default::default()
            }),
            scopes: FacetResult::ok(ScopesFacet {
                items: vec![scope],
                total_task_ids: 1,
                requested: 1,
                ..Default::default()
            }),
            ledger: FacetResult::ok(Vec::new()),
            grants: FacetResult::ok(GrantView {
                available: true,
                ..Default::default()
            }),
            collisions: FacetResult::ok(CollisionRisk {
                ok: true,
                sessions_ok: true,
                scanned_worktrees: 1,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub fn github() -> GitHubContext {
        GitHubContext {
            available: true,
            cli_present: true,
            ..Default::default()
        }
    }

    fn load(snapshot: WorkSnapshot, github: Result<GitHubContext, String>) -> Projection {
        let (mut input, _) = read_snapshot(Ok(snapshot));
        read_github(&github, &mut input);
        project(input)
    }

    #[test]
    fn every_source_lands_in_the_rows() {
        let mut all = snapshot();
        all.bindings
            .value
            .as_mut()
            .unwrap()
            .by_path
            .insert("/repo".into(), "TASK-1".into());
        all.operations
            .value
            .as_mut()
            .unwrap()
            .by_path
            .insert("/repo".into(), Some(parked()));
        let p = load(all, Ok(github()));
        assert!(!p.sources.degraded());
        assert_eq!(
            (p.rows.len(), p.rows[0].title.as_str()),
            (1, "Close the gate bypass")
        );
        assert!(p.rows[0].operation.is_some() && p.rows[0].worktrees[0].operation.is_some());
    }

    #[test]
    fn a_failed_title_read_leaves_the_rows_under_their_ids() {
        let mut all = snapshot();
        all.scopes.ok = false;
        all.scopes.error = Some("store is locked".into());
        let p = load(all, Ok(github()));
        assert!(p.sources.tasks.detail.contains("store is locked"));
        assert!(p
            .rows
            .iter()
            .any(|row| row.task_id == "TASK-1" && row.title.is_empty()));
    }

    #[test]
    fn one_source_can_fail_alone() {
        let p = load(snapshot(), Err("gh: not found".into()));
        assert!(!p.sources.github.ok && p.sources.tasks.ok && !p.rows.is_empty());
        assert_eq!(p.sources.github.detail, "gh: not found");

        let mut all = snapshot();
        all.worktrees = FacetResult {
            ok: true,
            value: None,
            error: None,
        };
        let p = load(all, Ok(github()));
        assert!(!p.sources.worktrees.ok && p.sources.tasks.ok);

        let (input, collisions) = read_snapshot(Err("everything is on fire".into()));
        let p = project(input);
        let all = [
            &p.sources.tasks,
            &p.sources.worktrees,
            &p.sources.ledger,
            &p.sources.grants,
        ];
        assert!(all.iter().all(|source| !source.ok) && p.rows.is_empty());
        assert_eq!(collisions, (None, Some("everything is on fire".into())));
    }

    #[test]
    fn absent_and_unreadable_are_two_things() {
        let mut all = snapshot();
        all.tasks = FacetResult::ok(TaskView::default());
        all.grants = FacetResult::ok(GrantView::default());
        all.scopes = FacetResult::ok(ScopesFacet::default());
        let p = load(all.clone(), Ok(GitHubContext::default()));
        assert!(!p.sources.degraded());
        assert!(!p.sources.tasks.present && !p.sources.grants.present && !p.sources.github.present);

        for available in [true, false] {
            let error = "database is locked".to_string();
            all.tasks = FacetResult::ok(TaskView {
                available,
                error: error.clone(),
                ..Default::default()
            });
            all.grants = FacetResult::ok(GrantView {
                available,
                error: error.clone(),
                ..Default::default()
            });
            let broken = GitHubContext {
                available,
                error: Some(error.clone()),
                ..Default::default()
            };
            let p = load(all.clone(), Ok(broken));
            for source in [&p.sources.tasks, &p.sources.grants, &p.sources.github] {
                assert_eq!(
                    (source.ok, source.present, &source.detail),
                    (false, true, &error)
                );
            }
        }
    }

    #[test]
    fn a_part_of_github_that_failed_is_said() {
        let partial = GitHubContext {
            runs_error: Some("gh run list: HTTP 502".into()),
            warnings: vec!["PR response could not be parsed".into()],
            prs_truncated: true,
            runs_truncated: true,
            pull_requests: vec![pr(1, "main")],
            workflow_runs: vec![run(1, "main")],
            ..github()
        };
        let p = load(snapshot(), Ok(partial));
        let want = "gh run list: HTTP 502; PR response could not be parsed; pull request list truncated; workflow run list truncated";
        assert_eq!(p.sources.github.detail, want);
        assert!(p
            .rows
            .iter()
            .any(|row| !row.pull_requests.is_empty() && !row.runs.is_empty()));
    }

    #[test]
    fn a_probe_or_binding_nobody_read_makes_the_worktrees_incomplete() {
        let mut all = snapshot();
        all.operations = FacetResult {
            ok: false,
            value: Some(OperationsFacet {
                failed: 1,
                first_error: Some("git dir is locked".into()),
                ..Default::default()
            }),
            error: Some("the same".into()),
        };
        all.bindings.value = Some(BindingsFacet {
            failed: 2,
            first_error: Some("ledger is locked".into()),
            total_worktrees: 131,
            looked_up: 128,
            truncated: true,
            ..Default::default()
        });
        let p = load(all, Ok(github()));
        let want = "couldn't read parked operations for 1 worktree (git dir is locked); \
                    couldn't read task binding for 2 worktrees (ledger is locked); \
                    only the first 128 of 131 worktrees had their task binding resolved";
        assert_eq!(p.sources.worktrees.detail, want);
        assert!(p.sources.summary().contains("task binding"));
        assert!(p
            .rows
            .iter()
            .flat_map(|row| &row.worktrees)
            .all(|b| !b.operation_checked));

        let mut all = snapshot();
        let ops = all.operations.value.as_mut().unwrap();
        (ops.truncated, ops.probed, ops.total_candidates) = (true, 128, 132);
        let p = load(all, Ok(github()));
        assert!(p
            .sources
            .worktrees
            .detail
            .contains("first 128 of 132 worktrees were probed for parked operations"));
    }

    #[test]
    fn collisions_keep_what_was_seen_beside_the_error() {
        let risk = CollisionRisk {
            ok: false,
            error: "two failed".into(),
            overlapping_files: 1,
            ..Default::default()
        };
        assert_eq!(
            collisions(FacetResult::ok(risk.clone())),
            (Some(risk), Some("two failed".into()))
        );
        let fine = CollisionRisk {
            ok: true,
            ..Default::default()
        };
        assert_eq!(collisions(FacetResult::ok(fine)).1, None);
        assert_eq!(
            collisions(FacetResult::default()).1.as_deref(),
            Some("collision check failed")
        );
    }

    #[test]
    fn a_failed_read_keeps_the_last_lists_of_the_cards() {
        let mut glance = Glance::default();
        glance.note(&Err("offline".into()), 5);
        assert_eq!(glance.pull_requests.items, None);
        let good = GitHubContext {
            pull_requests: vec![pr(1, "a")],
            issues_error: Some("no issues scope".into()),
            viewer_login: Some("ada".into()),
            ..github()
        };
        glance.note(&Ok(good), 10);
        assert_eq!(
            (glance.pull_requests.at, glance.viewer.as_deref()),
            (Some(10), Some("ada"))
        );
        assert_eq!(
            (&glance.issues.items, glance.issues.error.as_deref()),
            (&None, Some("no issues scope"))
        );
        glance.note(&Err("offline".into()), 20);
        assert_eq!(glance.pull_requests.items.as_ref().unwrap().len(), 1);
        assert_eq!(
            (glance.pull_requests.at, glance.viewer.as_deref()),
            (Some(10), Some("ada"))
        );
        assert_eq!(glance.pull_requests.error.as_deref(), Some("offline"));
        let none = GitHubContext {
            error: Some(NO_REMOTE.into()),
            ..Default::default()
        };
        glance.note(&Ok(none), 30);
        assert!(glance.no_remote && glance.pull_requests == GlanceList::default());
    }
}
