// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Joins tasks, worktrees, pull requests, runs, the ledger and grants into the
//! rows of "Work in flight". Ported from `work/projection.ts`.
//!
//! Each source says for itself whether it could be read, so that a join made
//! from a failed source never looks like one made from an empty source.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use waylode_gpui_views::kit::format::parse_rfc3339;

use crate::agent_worktree::{agent_layout, kinds_on};
use crate::text::by_name;
use crate::wire::{
    Grant, LedgerEvent, PolicyStatus, PullRequestInfo, RepoOperation, RunOutcome, TaskLease,
    WorkflowRunInfo, WorktreeInfo,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// It answered, also when the answer was "nothing".
    pub ok: bool,
    /// Whether the repository has this source at all.
    pub present: bool,
    /// Empty when `ok`.
    pub detail: String,
}

impl Source {
    pub fn read() -> Self {
        Self {
            ok: true,
            present: true,
            detail: String::new(),
        }
    }

    pub fn absent() -> Self {
        Self {
            present: false,
            ..Self::read()
        }
    }

    pub fn failed(detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            present: true,
            detail: detail.into(),
        }
    }

    /// One more failure of the same source.
    pub fn note(&mut self, detail: &str) {
        let had = if self.ok { "" } else { self.detail.as_str() };
        let joined = if had.is_empty() {
            detail.to_string()
        } else {
            format!("{had}; {detail}")
        };
        *self = Self::failed(joined);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub tasks: Source,
    pub worktrees: Source,
    pub github: Source,
    pub ledger: Source,
    pub grants: Source,
}

impl Sources {
    fn named(&self) -> [(&'static str, &Source); 5] {
        [
            ("tasks", &self.tasks),
            ("worktrees", &self.worktrees),
            ("github", &self.github),
            ("ledger", &self.ledger),
            ("grants", &self.grants),
        ]
    }

    pub fn degraded(&self) -> bool {
        self.named().iter().any(|(_, source)| !source.ok)
    }

    /// What could not be read, each reason once. Empty when all could.
    pub fn summary(&self) -> String {
        let mut reasons: Vec<(&str, Vec<&str>)> = Vec::new();
        for (name, source) in self.named() {
            if source.ok {
                continue;
            }
            let why = if source.detail.is_empty() {
                "no reason given"
            } else {
                &source.detail
            };
            match reasons.iter_mut().find(|(reason, _)| *reason == why) {
                Some((_, names)) => names.push(name),
                None => reasons.push((why, vec![name])),
            }
        }
        if reasons.is_empty() {
            return String::new();
        }
        let parts = reasons
            .iter()
            .map(|(why, names)| format!("{} ({why})", names.join(", ")));
        format!(
            "This screen is incomplete: {}.",
            parts.collect::<Vec<_>>().join("; ")
        )
    }
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub worktree: Arc<WorktreeInfo>,
    pub operation: Option<RepoOperation>,
    /// False when nobody could look for a parked operation.
    pub operation_checked: bool,
}

/// The order of the chips.
pub const ALL_STATUSES: [PolicyStatus; 8] = [
    PolicyStatus::Allowed,
    PolicyStatus::Demoted,
    PolicyStatus::Granted,
    PolicyStatus::Widened,
    PolicyStatus::Degraded,
    PolicyStatus::Warned,
    PolicyStatus::Blocked,
    PolicyStatus::Unchecked,
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    counts: HashMap<PolicyStatus, usize>,
    /// Verdicts this build could not read. Never counted as allowed.
    pub unparsed: usize,
    pub events: usize,
}

impl Tally {
    pub fn of(&self, status: PolicyStatus) -> usize {
        self.counts.get(&status).copied().unwrap_or(0)
    }

    pub fn add(&mut self, status: PolicyStatus, count: usize) {
        *self.counts.entry(status).or_default() += count;
    }

    /// The statuses worth a chip: all but the plain "allowed".
    pub fn noteworthy(&self) -> Vec<(PolicyStatus, usize)> {
        let shown = ALL_STATUSES
            .iter()
            .filter(|status| **status != PolicyStatus::Allowed);
        shown
            .map(|status| (*status, self.of(*status)))
            .filter(|(_, n)| *n > 0)
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Task,
    Worktree,
    /// Everything bound to nothing else.
    Unbound,
}

#[derive(Clone, Debug)]
pub struct WorkRow {
    /// The task's id, the worktree's path, or empty for the catch-all.
    pub key: String,
    pub kind: RowKind,
    pub task_id: String,
    pub title: String,
    pub lease: Option<TaskLease>,
    pub worktrees: Vec<Binding>,
    pub pull_requests: Vec<Arc<PullRequestInfo>>,
    pub runs: Vec<Arc<WorkflowRunInfo>>,
    pub grants: usize,
    pub verdicts: Tally,
    /// The first operation parked in one of the worktrees.
    pub operation: Option<RepoOperation>,
}

#[derive(Clone)]
pub struct Inputs {
    pub leases: Vec<TaskLease>,
    /// Titles of tasks, by id.
    pub titles: HashMap<String, String>,
    pub worktrees: Vec<Arc<WorktreeInfo>>,
    /// Worktree to task, from the ledger's binding events.
    pub bindings: HashMap<String, String>,
    pub pull_requests: Vec<Arc<PullRequestInfo>>,
    pub runs: Vec<Arc<WorkflowRunInfo>>,
    pub events: Vec<LedgerEvent>,
    pub grants: Vec<Grant>,
    /// What is parked in each worktree that was looked at.
    pub operations: HashMap<String, Option<RepoOperation>>,
    pub sources: Sources,
}

impl Default for Inputs {
    fn default() -> Self {
        let absent = Source::absent;
        Self {
            leases: Vec::new(),
            titles: HashMap::new(),
            worktrees: Vec::new(),
            bindings: HashMap::new(),
            pull_requests: Vec::new(),
            runs: Vec::new(),
            events: Vec::new(),
            grants: Vec::new(),
            operations: HashMap::new(),
            sources: Sources {
                tasks: absent(),
                worktrees: absent(),
                github: absent(),
                ledger: absent(),
                grants: absent(),
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Projection {
    pub rows: Vec<WorkRow>,
    pub sources: Sources,
}

const UNBOUND: &str = "";
/// Many worktrees can share one branch, so the product of both lists is capped
/// as well as each list.
const MAX_ROW_LINKS: usize = 20_000;
/// Rows of a run's own timeline, which are not things somebody did.
const TIMELINE_ONLY: [&str; 2] = ["session.usage", "session.state"];

/// `None` for an event nobody judged, `Some(None)` for a verdict that cannot be read.
pub fn verdict_status(event: &LedgerEvent) -> Option<Option<PolicyStatus>> {
    let json = event
        .verdict_json
        .as_deref()
        .filter(|json| !json.is_empty())?;
    let verdict: Option<serde_json::Value> = serde_json::from_str(json).ok();
    let status = verdict.and_then(|verdict| verdict.get("status").cloned());
    Some(status.and_then(|status| serde_json::from_value(status).ok()))
}

struct Rows {
    list: Vec<WorkRow>,
    at: HashMap<String, usize>,
}

impl Rows {
    fn get(&mut self, key: &str, kind: RowKind, titles: &HashMap<String, String>) -> &mut WorkRow {
        let at = *self.at.entry(key.to_string()).or_insert_with(|| {
            let kind = if key == UNBOUND {
                RowKind::Unbound
            } else {
                kind
            };
            let is_task = kind == RowKind::Task;
            self.list.push(WorkRow {
                key: key.into(),
                kind,
                task_id: if is_task { key.into() } else { String::new() },
                title: titles
                    .get(key)
                    .filter(|_| is_task)
                    .cloned()
                    .unwrap_or_default(),
                lease: None,
                worktrees: Vec::new(),
                pull_requests: Vec::new(),
                runs: Vec::new(),
                grants: 0,
                verdicts: Tally::default(),
                operation: None,
            });
            self.list.len() - 1
        });
        &mut self.list[at]
    }
}

fn unique<T, K: Hash + Eq>(items: Vec<T>, key: impl Fn(&T) -> K) -> impl Iterator<Item = T> {
    let mut seen = HashSet::new();
    items.into_iter().filter(move |item| seen.insert(key(item)))
}

pub fn project(input: Inputs) -> Projection {
    let Inputs {
        titles,
        mut sources,
        ..
    } = input;
    let by_task = !input.leases.is_empty() || !input.bindings.is_empty();
    let kind = if by_task {
        RowKind::Task
    } else {
        RowKind::Worktree
    };
    let mut rows = Rows {
        list: Vec::new(),
        at: HashMap::new(),
    };

    for lease in input.leases {
        let row = rows.get(&lease.task_id.clone(), RowKind::Task, &titles);
        row.lease = Some(lease);
    }

    // The rows of each branch: one checked out twice belongs to both rows, and
    // its pull request is shown on both.
    let mut by_branch: HashMap<String, Vec<String>> = HashMap::new();
    for worktree in unique(input.worktrees, |w| w.path.clone()) {
        let bound = input.bindings.get(&worktree.path).map(String::as_str);
        let key = if by_task {
            bound.unwrap_or(UNBOUND)
        } else {
            &worktree.path
        };
        let looked = input.operations.get(&worktree.path);
        let operation = looked.cloned().flatten();
        let row = rows.get(key, kind, &titles);
        if row.operation.is_none() {
            row.operation = operation.clone();
        }
        if !by_task {
            let branch = worktree.branch.clone().filter(|branch| !branch.is_empty());
            row.title = branch.unwrap_or_else(|| worktree.name.clone());
        }
        if let Some(branch) = worktree.branch.as_ref().filter(|branch| !branch.is_empty()) {
            let keys = by_branch.entry(branch.clone()).or_default();
            if !keys.iter().any(|had| had == key) {
                keys.push(key.to_string());
            }
        }
        let operation_checked = worktree.is_bare || looked.is_some();
        row.worktrees.push(Binding {
            worktree,
            operation,
            operation_checked,
        });
    }

    let (mut possible, mut shown) = (0, 0);
    let nowhere = vec![UNBOUND.to_string()];
    let mut owners_of = |branch: &str, foreign: bool| -> Vec<String> {
        // A fork's branch has our branch's name by accident.
        let owners = by_branch
            .get(branch)
            .filter(|_| !foreign)
            .unwrap_or(&nowhere);
        possible += owners.len();
        let fits = owners.len().min(MAX_ROW_LINKS - shown);
        shown += fits;
        owners[..fits].to_vec()
    };
    for pr in unique(input.pull_requests, |pr| pr.number) {
        for key in owners_of(&pr.head_ref, pr.is_cross_repository) {
            rows.get(&key, kind, &titles).pull_requests.push(pr.clone());
        }
    }
    for run in unique(input.runs, |run| run.id) {
        for key in owners_of(&run.head_branch, false) {
            rows.get(&key, kind, &titles).runs.push(run.clone());
        }
    }
    if shown < possible {
        let note = format!("{shown} of {possible} GitHub row associations shown (display limit)");
        sources.github.note(&note);
    }

    for grant in input.grants {
        // A grant names a task and nothing else.
        let key = if by_task {
            grant.scope.task_id.as_str()
        } else {
            UNBOUND
        };
        rows.get(key, RowKind::Task, &titles).grants += 1;
    }

    for event in input.events {
        if TIMELINE_ONLY.contains(&event.action.as_str()) {
            continue;
        }
        let key = if by_task {
            &event.task_id
        } else {
            &event.worktree_path
        };
        let key = key.as_deref().unwrap_or(UNBOUND);
        // The ledger outlives a worktree; a folder that is gone gets no row.
        let key = if !by_task && !rows.at.contains_key(key) {
            UNBOUND
        } else {
            key
        };
        let tally = &mut rows.get(key, kind, &titles).verdicts;
        tally.events += 1;
        match verdict_status(&event) {
            None => {}
            Some(None) => tally.unparsed += 1,
            Some(Some(status)) => tally.add(status, 1),
        }
    }

    let mut list = rows.list;
    list.sort_by(compare);
    Projection {
        rows: list,
        sources,
    }
}

fn compare(a: &WorkRow, b: &WorkRow) -> Ordering {
    // What waits for a person comes first, also when nothing owns it.
    let parked = b.operation.is_some().cmp(&a.operation.is_some());
    let named = (a.key == UNBOUND).cmp(&(b.key == UNBOUND));
    parked
        .then(named)
        .then_with(|| b.weight().cmp(&a.weight()))
        .then_with(|| by_name(&a.key, &b.key))
}

/// How many files are changed, over how many of the worktrees that have files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dirty {
    pub files: usize,
    pub scanned: usize,
    pub total: usize,
}

impl WorkRow {
    fn weight(&self) -> usize {
        usize::from(self.lease.is_some()) * 8
            + self.pull_requests.len() * 4
            + self.worktrees.len() * 2
            + self.runs.len()
            + self.grants
            + usize::from(self.dirty_count().is_some_and(|files| files > 0))
    }

    pub fn dirty(&self) -> Dirty {
        let mut out = Dirty::default();
        for Binding { worktree, .. } in self.worktrees.iter().filter(|b| !b.worktree.is_bare) {
            out.total += 1;
            if let Some(files) = worktree.dirty_files {
                out.files = out.files.saturating_add(files);
                out.scanned += 1;
            }
        }
        out
    }

    /// `None` when nobody counted: an unscanned worktree is not a clean one.
    pub fn dirty_count(&self) -> Option<usize> {
        let Dirty {
            files,
            scanned,
            total,
        } = self.dirty();
        (files > 0 || (scanned > 0 && scanned == total)).then_some(files)
    }

    fn heads_on(&self, branch: &str) -> impl Iterator<Item = String> + '_ {
        let branch = branch.to_string();
        let on = move |b: &&Binding| b.worktree.branch.as_deref().unwrap_or("") == branch;
        self.worktrees
            .iter()
            .filter(on)
            .filter_map(|b| known_sha(&b.worktree.head))
    }

    fn is_on_head(&self, run: &WorkflowRunInfo) -> bool {
        known_sha(&run.head_sha).is_some_and(|sha| {
            self.heads_on(&run.head_branch)
                .any(|head| head.starts_with(&sha) || sha.starts_with(&head))
        })
    }

    /// The run is about an older commit than the one checked out here.
    pub fn is_stale_run(&self, run: &WorkflowRunInfo) -> bool {
        known_sha(&run.head_sha).is_some()
            && self.heads_on(&run.head_branch).next().is_some()
            && !self.is_on_head(run)
    }

    /// The last run of each workflow and branch. One on the commit that is
    /// checked out beats a newer one on another commit.
    pub fn latest_runs(&self) -> Vec<Arc<WorkflowRunInfo>> {
        let mut out: Vec<Arc<WorkflowRunInfo>> = Vec::new();
        for run in &self.runs {
            let same = |had: &&mut Arc<WorkflowRunInfo>| {
                had.head_branch == run.head_branch && had.name == run.name
            };
            let Some(had) = out.iter_mut().find(same) else {
                out.push(run.clone());
                continue;
            };
            let (on, had_on) = (self.is_on_head(run), self.is_on_head(had));
            if if on != had_on { on } else { is_newer(run, had) } {
                *had = run.clone();
            }
        }
        out
    }

    pub fn needs_attention(&self) -> bool {
        let dirty = self.dirty();
        let pr_asks = |pr: &Arc<PullRequestInfo>| {
            pr.ci_status.eq_ignore_ascii_case("failure")
                || pr.review_decision.eq_ignore_ascii_case("CHANGES_REQUESTED")
        };
        self.operation.is_some()
            || dirty.files > 0
            || dirty.scanned < dirty.total
            || self
                .worktrees
                .iter()
                .any(|binding| !binding.operation_checked)
            || self.pull_requests.iter().any(pr_asks)
            || self
                .latest_runs()
                .iter()
                .any(|run| !self.is_stale_run(run) && run_needs_attention(run))
    }

    pub fn parked_worktree(&self) -> Option<&Binding> {
        self.worktrees
            .iter()
            .find(|binding| binding.operation.is_some())
    }

    /// The folder that pressing the row opens.
    pub fn open_path(&self) -> Option<&str> {
        let binding = self.parked_worktree().or(self.worktrees.first())?;
        Some(&binding.worktree.path)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.worktrees
            .iter()
            .map(|binding| binding.worktree.path.as_str())
    }

    pub fn agent_kinds(&self) -> Vec<String> {
        kinds_on(self.paths())
    }

    pub fn is_bare(&self) -> bool {
        !self.worktrees.is_empty() && self.worktrees.iter().all(|b| b.worktree.is_bare)
    }
}

/// A commit id that can be compared; not the zeros of a branch without one.
fn known_sha(sha: &str) -> Option<String> {
    let sha = sha.trim().to_ascii_lowercase();
    let is_id = sha.len() >= 7
        && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        && sha.bytes().any(|byte| byte != b'0');
    is_id.then_some(sha)
}

fn is_newer(run: &WorkflowRunInfo, had: &WorkflowRunInfo) -> bool {
    match (
        parse_rfc3339(&run.created_at),
        parse_rfc3339(&had.created_at),
    ) {
        (Some(at), Some(had_at)) => (at, run.id) > (had_at, had.id),
        _ => run.id > had.id,
    }
}

pub fn run_needs_attention(run: &WorkflowRunInfo) -> bool {
    matches!(run.outcome, RunOutcome::Failed | RunOutcome::NeedsPerson)
}

/// The numbers over the rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Insight {
    pub worktrees: usize,
    /// Worktrees in an agent's folder, not running sessions.
    pub agent_worktrees: usize,
    pub agent_kinds: Vec<String>,
    pub dirty_worktrees: usize,
    pub blocked: usize,
    pub pull_requests: usize,
    pub unscanned_dirty: usize,
    pub unscanned_operations: usize,
}

impl Projection {
    pub fn insight(&self) -> Insight {
        let mut out = Insight::default();
        let mut numbers = HashSet::new();
        let mut agents = HashSet::new();
        for row in &self.rows {
            numbers.extend(row.pull_requests.iter().map(|pr| pr.number));
            out.blocked += usize::from(row.operation.is_some());
            for binding in &row.worktrees {
                let worktree = &binding.worktree;
                out.worktrees += 1;
                if agent_layout(&worktree.path).is_some() {
                    agents.insert(&worktree.path);
                }
                out.unscanned_operations += usize::from(!binding.operation_checked);
                match worktree.dirty_files {
                    _ if worktree.is_bare => {}
                    None => out.unscanned_dirty += 1,
                    Some(files) => out.dirty_worktrees += usize::from(files > 0),
                }
            }
        }
        out.agent_worktrees = agents.len();
        out.agent_kinds = kinds_on(self.rows.iter().flat_map(WorkRow::paths));
        out.pull_requests = numbers.len();
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::{GrantScope, OperationKind};

    fn all_read() -> Sources {
        let read = Source::read;
        Sources {
            tasks: read(),
            worktrees: read(),
            github: read(),
            ledger: read(),
            grants: read(),
        }
    }

    pub fn inputs() -> Inputs {
        Inputs {
            sources: all_read(),
            ..Default::default()
        }
    }

    pub fn worktree(path: &str, branch: Option<&str>) -> WorktreeInfo {
        WorktreeInfo {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            head: "a".repeat(40),
            branch: branch.map(Into::into),
            dirty_files: Some(0),
            ..Default::default()
        }
    }

    fn places(list: &[(&str, &str)]) -> Vec<Arc<WorktreeInfo>> {
        list.iter()
            .map(|(path, branch)| Arc::new(worktree(path, Some(branch))))
            .collect()
    }

    fn leases(ids: &[&str]) -> Vec<TaskLease> {
        ids.iter()
            .map(|id| TaskLease {
                task_id: (*id).into(),
                ..Default::default()
            })
            .collect()
    }

    fn map(list: &[(&str, &str)]) -> HashMap<String, String> {
        list.iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect()
    }

    pub fn pr(number: u64, head: &str) -> PullRequestInfo {
        PullRequestInfo {
            number,
            title: format!("PR {number}"),
            head_ref: head.into(),
            ci_status: "success".into(),
            ..Default::default()
        }
    }

    pub fn run(id: u64, branch: &str) -> WorkflowRunInfo {
        WorkflowRunInfo {
            id,
            name: "ci".into(),
            head_branch: branch.into(),
            status: "completed".into(),
            conclusion: "success".into(),
            outcome: RunOutcome::Passed,
            ..Default::default()
        }
    }

    fn arcs<T>(list: impl IntoIterator<Item = T>) -> Vec<Arc<T>> {
        list.into_iter().map(Arc::new).collect()
    }

    fn grant(task: &str) -> Grant {
        let scope = GrantScope {
            task_id: task.into(),
            ..Default::default()
        };
        Grant {
            scope,
            ..Default::default()
        }
    }

    fn event(task: Option<&str>, verdict: Option<&str>) -> LedgerEvent {
        LedgerEvent {
            task_id: task.map(Into::into),
            verdict_json: verdict.map(Into::into),
            action: "git.commit".into(),
            ..Default::default()
        }
    }

    pub fn parked() -> RepoOperation {
        RepoOperation {
            kind: OperationKind::Rebase,
            current_step: Some(2),
            total_steps: Some(7),
            conflicted_total: 1,
            ..Default::default()
        }
    }

    fn row<'a>(p: &'a Projection, key: &str) -> &'a WorkRow {
        p.rows.iter().find(|row| row.key == key).unwrap()
    }

    fn keys(p: &Projection) -> Vec<&str> {
        p.rows.iter().map(|row| row.key.as_str()).collect()
    }

    fn numbers(row: &WorkRow) -> Vec<u64> {
        row.pull_requests.iter().map(|pr| pr.number).collect()
    }

    #[test]
    fn a_worktree_sits_on_the_task_it_was_bound_to() {
        let p = project(Inputs {
            leases: leases(&["T1"]),
            titles: map(&[("T1", "Close the gate bypass")]),
            worktrees: places(&[("/a", "feature/x")]),
            bindings: map(&[("/a", "T1")]),
            pull_requests: arcs([pr(7, "feature/x"), pr(9, "somebody-elses")]),
            runs: arcs([run(90, "feature/x")]),
            ..inputs()
        });
        assert_eq!(keys(&p), ["T1", ""]);
        let t1 = row(&p, "T1");
        assert_eq!(
            (t1.title.as_str(), t1.kind),
            ("Close the gate bypass", RowKind::Task)
        );
        assert_eq!(t1.worktrees[0].worktree.path, "/a");
        assert_eq!((numbers(t1), t1.runs[0].id), (vec![7], 90));
        assert_eq!(numbers(row(&p, UNBOUND)), [9]);
    }

    #[test]
    fn a_shared_branch_is_shown_on_every_task_and_a_fork_on_none() {
        let fork = PullRequestInfo {
            is_cross_repository: true,
            ..pr(11, "shared")
        };
        let p = project(Inputs {
            leases: leases(&["T1", "T2"]),
            worktrees: places(&[("/a", "shared"), ("/b", "shared")]),
            bindings: map(&[("/a", "T1"), ("/b", "T2")]),
            pull_requests: arcs([pr(7, "shared"), fork]),
            ..inputs()
        });
        assert_eq!(numbers(row(&p, "T1")), [7]);
        assert_eq!(numbers(row(&p, "T2")), [7]);
        assert_eq!(numbers(row(&p, UNBOUND)), [11]);
    }

    #[test]
    fn verdicts_and_grants_go_where_they_were_recorded() {
        let timeline = |action: &str| LedgerEvent {
            action: action.into(),
            ..event(Some("T1"), None)
        };
        let p = project(Inputs {
            leases: leases(&["T1"]),
            grants: vec![grant("T1"), grant("")],
            events: vec![
                event(Some("T1"), Some(r#"{"status":"blocked"}"#)),
                event(Some("T1"), Some(r#"{"status":"allowed"}"#)),
                event(None, Some(r#"{"status":"granted"}"#)),
                timeline("session.usage"),
                timeline("session.state"),
            ],
            ..inputs()
        });
        let t1 = row(&p, "T1");
        assert_eq!(t1.verdicts.of(PolicyStatus::Blocked), 1);
        assert_eq!(t1.verdicts.of(PolicyStatus::Allowed), 1);
        assert_eq!((t1.verdicts.events, t1.grants), (2, 1));
        let unbound = row(&p, UNBOUND);
        assert_eq!(
            (unbound.verdicts.of(PolicyStatus::Granted), unbound.grants),
            (1, 1)
        );
    }

    #[test]
    fn busy_tasks_come_first_and_the_catch_all_last() {
        let p = project(Inputs {
            leases: leases(&["T-B", "T-A", "T-C"]),
            worktrees: places(&[
                ("/c", "c"),
                ("/x", "x"),
                ("/y", "y"),
                ("/z", "z"),
                ("/q", "q"),
            ]),
            bindings: map(&[("/c", "T-C")]),
            ..inputs()
        });
        assert_eq!(keys(&p), ["T-C", "T-A", "T-B", ""]);
        assert_eq!(p.rows[3].worktrees.len(), 4);
        // A title is not looked up anywhere but in the titles.
        let p = project(Inputs {
            leases: leases(&["constructor"]),
            ..inputs()
        });
        assert_eq!(p.rows[0].title, "");
    }

    #[test]
    fn a_source_that_failed_is_named_and_an_absent_one_is_not() {
        let mut sources = all_read();
        assert!(!sources.degraded() && sources.summary().is_empty());
        sources.tasks = Source::absent();
        assert!(!sources.degraded());
        for source in [
            &mut sources.tasks,
            &mut sources.worktrees,
            &mut sources.ledger,
        ] {
            *source = Source::failed("Something broke");
        }
        sources.github = Source::failed("gh is not installed");
        assert_eq!(
            sources.summary(),
            "This screen is incomplete: tasks, worktrees, ledger (Something broke); github (gh is not installed)."
        );
        sources.github.note("and more");
        assert_eq!(sources.github.detail, "gh is not installed; and more");
    }

    #[test]
    fn a_verdict_nobody_can_read_is_not_an_allow() {
        let verdicts = [
            "{ not json",
            r#"{"status":"invented"}"#,
            "{}",
            r#"{"status":42}"#,
        ];
        let mut events: Vec<_> = verdicts.iter().map(|v| event(None, Some(v))).collect();
        events.extend([event(None, None), event(None, Some(""))]);
        let p = project(Inputs { events, ..inputs() });
        let tally = &p.rows[0].verdicts;
        assert_eq!((tally.unparsed, tally.events), (4, 6));
        assert_eq!(tally.noteworthy(), []);
        assert_eq!(tally.of(PolicyStatus::Allowed), 0);
        assert!(project(inputs()).rows.is_empty());
    }

    #[test]
    fn every_status_is_read_and_only_allowed_has_no_chip() {
        let mut tally = Tally::default();
        for status in ALL_STATUSES {
            let json = serde_json::json!({ "status": status }).to_string();
            assert_eq!(
                verdict_status(&event(None, Some(&json))),
                Some(Some(status))
            );
        }
        tally.add(PolicyStatus::Allowed, 90);
        tally.add(PolicyStatus::Blocked, 2);
        tally.add(PolicyStatus::Degraded, 1);
        assert_eq!(
            tally.noteworthy(),
            [(PolicyStatus::Degraded, 1), (PolicyStatus::Blocked, 2)]
        );
    }

    #[test]
    fn without_tasks_every_worktree_has_a_row() {
        let mut worktrees = places(&[("/repo", "main"), ("/alpha", "claude/alpha")]);
        worktrees.push(Arc::new(worktree("/detached", None)));
        let p = project(Inputs {
            worktrees,
            pull_requests: arcs([pr(7, "claude/alpha"), pr(9, "orphan")]),
            runs: arcs([run(70, "main")]),
            grants: vec![grant("T1")],
            ..inputs()
        });
        assert_eq!(p.rows.len(), 4);
        let alpha = row(&p, "/alpha");
        assert_eq!(
            (alpha.title.as_str(), alpha.task_id.as_str()),
            ("claude/alpha", "")
        );
        assert_eq!((alpha.kind, numbers(alpha)), (RowKind::Worktree, vec![7]));
        assert_eq!(row(&p, "/detached").title, "detached");
        assert_eq!(row(&p, "/repo").runs.len(), 1);
        let unbound = row(&p, UNBOUND);
        assert_eq!(
            (unbound.kind, numbers(unbound), unbound.grants),
            (RowKind::Unbound, vec![9], 1)
        );
    }

    #[test]
    fn events_of_a_worktree_that_is_gone_go_to_the_catch_all() {
        let at = |path: &str, verdict| LedgerEvent {
            worktree_path: Some(path.into()),
            ..event(None, Some(verdict))
        };
        let p = project(Inputs {
            worktrees: places(&[("/alpha", "a")]),
            events: vec![
                at("/alpha", r#"{"status":"warned"}"#),
                at("/gone", r#"{"status":"blocked"}"#),
            ],
            ..inputs()
        });
        assert_eq!(keys(&p), ["/alpha", ""]);
        assert_eq!(p.rows[0].verdicts.of(PolicyStatus::Warned), 1);
        assert_eq!(p.rows[1].verdicts.of(PolicyStatus::Blocked), 1);
    }

    #[test]
    fn a_parked_operation_comes_first_in_both_kinds_of_rows() {
        let worktrees = || places(&[("/busy", "busy"), ("/stuck", "stuck")]);
        let prs = || arcs([pr(1, "busy"), pr(2, "busy"), pr(3, "busy")]);
        let operations = || HashMap::from([("/stuck".to_string(), Some(parked()))]);
        let p = project(Inputs {
            worktrees: worktrees(),
            pull_requests: prs(),
            operations: operations(),
            ..inputs()
        });
        assert_eq!(p.rows[0].key, "/stuck");
        assert!(p.rows[1].operation.is_none());

        let p = project(Inputs {
            leases: leases(&["T-BUSY", "T-STUCK"]),
            worktrees: worktrees(),
            bindings: map(&[("/busy", "T-BUSY"), ("/stuck", "T-STUCK")]),
            pull_requests: prs(),
            operations: operations(),
            ..inputs()
        });
        assert_eq!(p.rows[0].task_id, "T-STUCK");
        assert_eq!(p.rows[1].open_path(), Some("/busy"));
        assert!(p.rows[1].parked_worktree().is_none());

        let p = project(Inputs {
            leases: leases(&["T1"]),
            worktrees: worktrees(),
            bindings: map(&[("/busy", "T1"), ("/stuck", "T1")]),
            operations: operations(),
            ..inputs()
        });
        assert_eq!(p.rows[0].open_path(), Some("/stuck"));
    }

    #[test]
    fn an_unscanned_worktree_is_never_clean() {
        let with = |path: &str, files| {
            Arc::new(WorktreeInfo {
                dirty_files: files,
                ..worktree(path, Some(path))
            })
        };
        let p = project(Inputs {
            worktrees: vec![with("/a", Some(3))],
            ..inputs()
        });
        assert_eq!(p.rows[0].dirty_count(), Some(3));
        let p = project(Inputs {
            leases: leases(&["T"]),
            bindings: map(&[("/a", "T"), ("/b", "T")]),
            worktrees: vec![with("/a", Some(0)), with("/b", None)],
            ..inputs()
        });
        assert_eq!(p.rows[0].dirty_count(), None);
        assert_eq!(
            p.rows[0].dirty(),
            Dirty {
                files: 0,
                scanned: 1,
                total: 2
            }
        );
        let insight = p.insight();
        assert_eq!((insight.dirty_worktrees, insight.unscanned_dirty), (0, 1));

        let bare = WorktreeInfo {
            is_bare: true,
            dirty_files: None,
            ..worktree("/bare", None)
        };
        let p = project(Inputs {
            worktrees: arcs([bare]),
            ..inputs()
        });
        assert_eq!(p.insight().unscanned_dirty, 0);
        assert!(!p.rows[0].needs_attention() && p.rows[0].is_bare());
    }

    #[test]
    fn agents_are_counted_by_folder_and_pull_requests_once() {
        let with = |path: &str, branch, files| WorktreeInfo {
            dirty_files: Some(files),
            ..worktree(path, Some(branch))
        };
        let worktrees = arcs([
            with("/repo", "main", 0),
            with("/repo/.claude/worktrees/s1", "claude/s1", 2),
            with("/repo/wt/claude/handmade", "main", 1),
        ]);
        let twice = [worktrees.clone(), worktrees].concat();
        let p = project(Inputs {
            worktrees: twice,
            pull_requests: arcs([pr(1, "main"), pr(1, "main")]),
            runs: arcs([run(1, "main"), run(1, "main")]),
            ..inputs()
        });
        assert_eq!(numbers(row(&p, "/repo")), [1]);
        assert_eq!(row(&p, "/repo").runs.len(), 1);
        let insight = p.insight();
        assert_eq!(
            (
                insight.worktrees,
                insight.agent_worktrees,
                insight.dirty_worktrees
            ),
            (3, 1, 2)
        );
        assert_eq!(
            (insight.agent_kinds, insight.pull_requests),
            (vec!["claude".to_string()], 1)
        );
    }

    #[test]
    fn the_links_between_rows_and_github_are_capped_out_loud() {
        let many: Vec<_> = (0..300)
            .map(|n| Arc::new(worktree(&format!("/w{n}"), Some("shared"))))
            .collect();
        let p = project(Inputs {
            worktrees: many,
            pull_requests: arcs((0..100).map(|n| pr(n, "shared"))),
            ..inputs()
        });
        assert_eq!(
            p.rows
                .iter()
                .map(|row| row.pull_requests.len())
                .sum::<usize>(),
            MAX_ROW_LINKS
        );
        assert!(p.sources.github.detail.contains("20000 of 30000"));
    }

    fn one_row(worktree: WorktreeInfo, runs: Vec<WorkflowRunInfo>) -> WorkRow {
        let operations = HashMap::from([(worktree.path.clone(), None)]);
        let input = Inputs {
            worktrees: arcs([worktree]),
            operations,
            runs: arcs(runs),
            ..inputs()
        };
        project(input).rows.remove(0)
    }

    fn at_head(head: &str) -> WorktreeInfo {
        WorktreeInfo {
            head: head.into(),
            ..worktree("/a", Some("a"))
        }
    }

    fn done(id: u64, sha: &str, day: u32, outcome: RunOutcome) -> WorkflowRunInfo {
        let created_at = format!("2026-09-{day:02}T12:00:00Z");
        WorkflowRunInfo {
            head_sha: sha.into(),
            created_at,
            outcome,
            ..run(id, "a")
        }
    }

    #[test]
    fn the_last_run_is_found_in_any_order() {
        use RunOutcome::{Failed, Passed};
        let (failed, passed) = (done(2, "", 6, Failed), done(3, "", 7, Passed));
        for runs in [
            vec![failed.clone(), passed.clone()],
            vec![passed.clone(), failed],
        ] {
            let row = one_row(at_head("abc"), runs);
            assert_eq!(row.latest_runs(), [Arc::new(passed.clone())]);
            assert!(!row.needs_attention());
        }
    }

    #[test]
    fn what_asks_for_a_person() {
        let with = |pr: PullRequestInfo| {
            let operations = HashMap::from([("/a".to_string(), None)]);
            let worktrees = places(&[("/a", "a")]);
            project(Inputs {
                worktrees,
                operations,
                pull_requests: arcs([pr]),
                ..inputs()
            })
            .rows
            .remove(0)
        };
        assert!(!with(pr(1, "a")).needs_attention());
        assert!(with(PullRequestInfo {
            ci_status: "failure".into(),
            ..pr(1, "a")
        })
        .needs_attention());
        let changes = PullRequestInfo {
            review_decision: "CHANGES_REQUESTED".into(),
            ..pr(1, "a")
        };
        assert!(with(changes).needs_attention());
        let unprobed = project(Inputs {
            worktrees: places(&[("/a", "a")]),
            ..inputs()
        });
        assert!(unprobed.rows[0].needs_attention());

        use RunOutcome::*;
        for (outcome, asks) in [
            (Failed, true),
            (NeedsPerson, true),
            (Passed, false),
            (Cancelled, false),
            (InFlight, false),
            (Unknown, false),
        ] {
            let run = WorkflowRunInfo {
                conclusion: "failure".into(),
                ..done(1, "", 1, outcome)
            };
            assert_eq!(
                one_row(at_head(""), vec![run]).needs_attention(),
                asks,
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_run_on_an_older_commit_is_stale() {
        use RunOutcome::{Failed, Passed};
        let (head, old) = ("a".repeat(40), "b".repeat(40));
        let stale = one_row(at_head(&head), vec![done(1, &old, 7, Failed)]);
        assert!(stale.is_stale_run(&stale.runs[0]) && !stale.needs_attention());
        assert_eq!(stale.latest_runs().len(), 1);
        assert!(one_row(at_head(&head), vec![done(1, &head, 7, Failed)]).needs_attention());

        // A newer run of another commit does not replace the one of this commit.
        let mixed = one_row(
            at_head(&head),
            vec![done(1, &head, 6, Passed), done(2, &old, 7, Failed)],
        );
        assert_eq!(mixed.latest_runs()[0].id, 1);
        assert!(!mixed.needs_attention());

        let short = one_row(at_head(&head), vec![done(1, "AAAAAAA", 7, Passed)]);
        assert!(!short.is_stale_run(&short.runs[0]));
        for (head, sha) in [
            ("0".repeat(40), old.clone()),
            (String::new(), old.clone()),
            (head, String::new()),
        ] {
            let row = one_row(at_head(&head), vec![done(1, &sha, 7, Failed)]);
            assert!(!row.is_stale_run(&row.runs[0]) && row.needs_attention());
        }
        let p = project(Inputs {
            runs: arcs([done(1, &old, 7, Failed)]),
            ..inputs()
        });
        assert!(!p.rows[0].is_stale_run(&p.rows[0].runs[0]));
    }
}
