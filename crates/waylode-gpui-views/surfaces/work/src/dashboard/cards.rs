// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the dashboard's cards count, rank and say. Ported from
//! `work/dashboard.ts`, `work/dashboardTasks.ts` and the cards themselves.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use waylode_gpui_views::kit::format::parse_rfc3339;

use super::projection::WorkRow;
use crate::agent_worktree::kind_label;
use crate::backend::WorkBackend;
use crate::text::base_name;
use crate::wire::{
    AgentOrigin, AgentPresence, AgentRow, AgentsNow, BranchInfo, GitIdentity, IssueInfo,
    LiveKindStatus, LiveSessionFacet, PullRequestInfo, TaskCard, TaskStatus, ThreadRow,
};

/// What a part of a bar means. Steps are a scale, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Danger,
    Warn,
    Ok,
    Info,
    Neutral,
    Unknown,
    Step(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub label: &'static str,
    pub count: usize,
    pub fill: Fill,
}

fn segment(label: &'static str, count: usize, fill: Fill) -> Segment {
    Segment { label, count, fill }
}

/// The bar in words.
pub fn segment_summary(segments: &[Segment]) -> String {
    let shown = segments.iter().filter(|segment| segment.count > 0);
    let words: Vec<_> = shown.map(|s| format!("{} {}", s.label, s.count)).collect();
    if words.is_empty() {
        "Nothing to show".into()
    } else {
        words.join(", ")
    }
}

/// What a pull request needs, most important first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PrBucket {
    Failing,
    Changes,
    Ready,
    Review,
    Draft,
}

impl PrBucket {
    const ALL: [Self; 5] = [
        Self::Failing,
        Self::Changes,
        Self::Ready,
        Self::Review,
        Self::Draft,
    ];

    pub fn of(pr: &PullRequestInfo) -> Self {
        let review = pr.review_decision.as_str();
        let status = pr.ci_status.trim().to_lowercase();
        if pr.is_draft {
            Self::Draft
        } else if matches!(
            status.as_str(),
            "failure" | "failing" | "error" | "timed_out"
        ) {
            Self::Failing
        } else if review == "CHANGES_REQUESTED" {
            Self::Changes
        } else if review == "APPROVED" && matches!(pr.ci_status.as_str(), "success" | "none") {
            Self::Ready
        } else {
            Self::Review
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Failing => "Checks failing",
            Self::Changes => "Changes requested",
            Self::Ready => "Ready to merge",
            Self::Review => "In review",
            Self::Draft => "Draft",
        }
    }

    pub fn fill(self) -> Fill {
        match self {
            Self::Failing => Fill::Danger,
            Self::Changes => Fill::Warn,
            Self::Ready => Fill::Ok,
            Self::Review => Fill::Info,
            Self::Draft => Fill::Neutral,
        }
    }
}

pub fn pr_segments(prs: &[PullRequestInfo]) -> Vec<Segment> {
    let count = |bucket| prs.iter().filter(|pr| PrBucket::of(pr) == bucket).count();
    PrBucket::ALL
        .map(|bucket| segment(bucket.label(), count(bucket), bucket.fill()))
        .to_vec()
}

/// Logins ignore case. Nothing is assigned to a login nobody knows.
pub fn assigned_to(assignees: &[String], viewer: Option<&str>) -> bool {
    viewer.is_some_and(|viewer| {
        !viewer.is_empty()
            && assignees
                .iter()
                .any(|name| name.to_lowercase() == viewer.to_lowercase())
    })
}

pub fn assignee_text(assignees: &[String], viewer: Option<&str>) -> String {
    let Some(first) = assignees.first() else {
        return String::new();
    };
    let first = if assigned_to(assignees, viewer) {
        "you"
    } else {
        first
    };
    let more = assignees.len() - 1;
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!("assigned to {first}{more}")
}

/// Seconds of a date, 0 when it is missing or unreadable.
pub fn seconds(date: &str) -> i64 {
    parse_rfc3339(date).unwrap_or(0)
}

/// The person's own first, then what needs somebody, then the newest.
pub fn rank_pull_requests(prs: &mut [PullRequestInfo], viewer: Option<&str>) {
    prs.sort_by_cached_key(|pr| {
        let newest = Reverse((seconds(&pr.updated_at), pr.number));
        (
            !assigned_to(&pr.assignees, viewer),
            PrBucket::of(pr),
            newest,
        )
    });
}

pub fn rank_issues(issues: &mut [IssueInfo], viewer: Option<&str>) {
    issues.sort_by_cached_key(|issue| {
        let newest = Reverse((seconds(&issue.updated_at), issue.number));
        (!assigned_to(&issue.assignees, viewer), newest)
    });
}

/// The two facts behind the bucket.
pub fn pr_detail(pr: &PullRequestInfo) -> String {
    let review = match pr.review_decision.as_str() {
        "APPROVED" => "approved \u{b7} ",
        "CHANGES_REQUESTED" => "changes requested \u{b7} ",
        "REVIEW_REQUIRED" => "review required \u{b7} ",
        _ => "",
    };
    let checks = match pr.ci_status.as_str() {
        "success" => "checks passed",
        "failure" => "checks failed",
        "pending" => "checks running",
        "none" => "no checks",
        _ => "checks unknown",
    };
    format!("{review}{checks}")
}

const DAY: i64 = 86_400;

/// How dates spread over age. 0 is "no date", never "very old".
pub fn age_segments(dates: impl Iterator<Item = i64>, now: i64) -> Vec<Segment> {
    let mut counts = [0; 5];
    for at in dates {
        let age = now - at;
        let group = match at {
            i64::MIN..=0 => 4,
            _ if age <= 7 * DAY => 0,
            _ if age <= 30 * DAY => 1,
            _ if age <= 90 * DAY => 2,
            _ => 3,
        };
        counts[group] += 1;
    }
    vec![
        segment("Past 7 days", counts[0], Fill::Step(4)),
        segment("8\u{2013}30 days", counts[1], Fill::Step(3)),
        segment("31\u{2013}90 days", counts[2], Fill::Step(2)),
        segment("Over 90 days", counts[3], Fill::Step(1)),
        segment("No date", counts[4], Fill::Unknown),
    ]
}

/// The branches of one side, the newest commit first and unknown dates last.
pub fn recent_branches(branches: &[BranchInfo], remote: bool) -> Vec<&BranchInfo> {
    let mut out: Vec<_> = branches
        .iter()
        .filter(|branch| branch.is_remote == remote)
        .collect();
    out.sort_by(|a, b| {
        let newest = b.last_commit_timestamp.cmp(&a.last_commit_timestamp);
        newest.then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Every worktree once. One nobody scanned is not clean.
pub fn worktree_segments(rows: &[WorkRow]) -> Vec<Segment> {
    let (mut blocked, mut changed, mut clean, mut unknown) = (0, 0, 0, 0);
    let mut seen = HashSet::new();
    for binding in rows.iter().flat_map(|row| &row.worktrees) {
        if !seen.insert(&binding.worktree.path) {
            continue;
        }
        let group = match binding.worktree.dirty_files {
            _ if binding.operation.is_some() => &mut blocked,
            Some(files) if files > 0 => &mut changed,
            _ if binding.worktree.is_bare => continue,
            Some(_) if binding.operation_checked => &mut clean,
            _ => &mut unknown,
        };
        *group += 1;
    }
    vec![
        segment("Blocked", blocked, Fill::Danger),
        segment("Uncommitted changes", changed, Fill::Warn),
        segment("Clean", clean, Fill::Ok),
        segment("Not checked", unknown, Fill::Unknown),
    ]
}

/// The open statuses, the furthest along first.
pub const OPEN: [TaskStatus; 4] = [
    TaskStatus::InProgress,
    TaskStatus::Review,
    TaskStatus::Ready,
    TaskStatus::Backlog,
];

/// Whether the free text of an owner names this Git identity.
pub fn owned_by(owner: Option<&str>, identity: Option<&GitIdentity>) -> bool {
    let (Some(owner), Some(identity)) = (owner, identity) else {
        return false;
    };
    let who = owner.trim();
    let who = who.strip_prefix('@').unwrap_or(who).to_lowercase();
    let known = |text: &Option<String>| text.as_deref().unwrap_or("").trim().to_lowercase();
    let (name, email) = (known(&identity.name), known(&identity.email));
    let account = email.split('@').next().unwrap_or("");
    !who.is_empty() && [name.as_str(), &email, account].contains(&who.as_str())
}

fn due(task: &TaskCard) -> Option<i64> {
    task.due_at.filter(|at| *at > 0)
}

/// Deadlines first, then the person's own, then the furthest along.
pub fn rank_tasks(tasks: &mut [TaskCard], mine: impl Fn(&TaskCard) -> bool) {
    tasks.sort_by_cached_key(|task| {
        let due = due(task);
        let stage = OPEN
            .iter()
            .position(|status| *status == task.status)
            .unwrap_or(OPEN.len());
        // Tasks with one deadline are told apart by the rest.
        (
            due.is_none(),
            due,
            !mine(task),
            stage,
            task.priority,
            task.position,
        )
    });
}

pub fn priority_label(priority: i64) -> &'static str {
    match priority {
        0 => "Urgent",
        1 => "High",
        3 => "Low",
        _ => "Normal",
    }
}

/// The time now, where the person is.
#[derive(Clone)]
pub struct Clock {
    pub now: i64,
    pub zone: TimeZone,
}

impl Clock {
    pub fn system() -> Self {
        Self {
            now: Timestamp::now().as_second(),
            zone: TimeZone::system(),
        }
    }

    fn at(&self, seconds: i64) -> Option<jiff::civil::DateTime> {
        Some(self.zone.to_datetime(Timestamp::from_second(seconds).ok()?))
    }

    fn day(&self, seconds: i64) -> Option<Date> {
        self.at(seconds).map(|at| at.date())
    }

    /// `14:03:59`, on the person's clock.
    pub fn time(&self, seconds: i64) -> String {
        self.at(seconds)
            .map(|at| at.strftime("%H:%M:%S").to_string())
            .unwrap_or_default()
    }

    /// `18 Sep 2026, 17:00`.
    pub fn date_time(&self, seconds: i64) -> String {
        self.at(seconds)
            .map(|at| at.strftime("%-d %b %Y, %H:%M").to_string())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Overdue,
    Soon,
    Later,
}

/// How a deadline reads, counted in days of the calendar.
pub fn relative_due(task: &TaskCard, clock: &Clock) -> Option<(String, Urgency)> {
    let at = due(task)?;
    let urgency = if at < clock.now {
        Urgency::Overdue
    } else if at <= clock.now + 7 * DAY {
        Urgency::Soon
    } else {
        Urgency::Later
    };
    let days = (clock.day(at)? - clock.day(clock.now)?).get_days();
    let words = match days {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        2.. => format!("in {days} days"),
        _ => format!("{} days ago", -days),
    };
    Some((words, urgency))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadlineDay {
    pub day: Date,
    pub count: usize,
}

impl DeadlineDay {
    /// `Fri 18 Sep`.
    pub fn name(&self) -> String {
        self.day.strftime("%a %-d %b").to_string()
    }
}

/// How far the strip looks ahead, today included.
pub const DEADLINE_DAYS: usize = 14;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deadlines {
    pub days: Vec<DeadlineDay>,
    pub overdue: usize,
    pub later: usize,
}

impl Deadlines {
    /// Puts each deadline in exactly one place.
    pub fn of(tasks: &[TaskCard], clock: &Clock) -> Self {
        let today = clock.day(clock.now).unwrap_or_default();
        let days = (0..DEADLINE_DAYS as i64).filter_map(|n| today.checked_add(n.days()).ok());
        let mut out = Self {
            days: days.map(|day| DeadlineDay { day, count: 0 }).collect(),
            overdue: 0,
            later: 0,
        };
        for at in tasks.iter().filter_map(due) {
            let day = clock.day(at);
            if at < clock.now {
                out.overdue += 1;
            } else if let Some(slot) = out.days.iter_mut().find(|slot| Some(slot.day) == day) {
                slot.count += 1;
            } else {
                out.later += 1;
            }
        }
        out
    }

    pub fn dated(&self) -> usize {
        self.overdue + self.later + self.days.iter().map(|day| day.count).sum::<usize>()
    }

    /// The strip in words.
    pub fn summary(&self, partial: bool) -> String {
        let days = self.days.len();
        let due = self.days.iter().filter(|day| day.count > 0);
        let due: Vec<_> = due
            .map(|day| format!("{}, {}", day.name(), tasks_due(day.count)))
            .collect();
        match (due.is_empty(), partial) {
            (true, false) => format!("No deadlines in the next {days} days"),
            (true, true) => format!("No deadlines in the next {days} days among the tasks read"),
            (false, _) => {
                let from = if partial { ", from a partial list" } else { "" };
                format!(
                    "Deadlines in the next {days} days{from}: {}",
                    due.join("; ")
                )
            }
        }
    }
}

pub fn tasks_due(count: usize) -> String {
    format!("{} due", crate::text::count(count, "task"))
}

/// The largest page of the store, read for each status.
pub const TASK_PAGE: usize = 200;
const REPOSITORY_PAGES: usize = 25;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenTasks {
    /// False when the store knows no repository at the paths asked for.
    pub registered: bool,
    /// Exact, in the order of [`OPEN`], also when `tasks` is cut.
    pub counts: [usize; 4],
    pub tasks: Vec<TaskCard>,
    /// Anything counted from `tasks` is a lower bound.
    pub truncated: bool,
}

/// One spelling of a folder. On macOS and Windows its case says nothing.
fn folder(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.trim_end_matches('/');
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        path.to_lowercase()
    } else {
        path.into()
    }
}

pub fn same_folder(a: &str, b: &str) -> bool {
    folder(a) == folder(b)
}

fn is_registered_at(identity: &str, path: &str) -> bool {
    let Some(common) = identity
        .strip_prefix("local:")
        .filter(|common| !common.is_empty())
    else {
        return false;
    };
    !path.is_empty()
        && (same_folder(common, path) || same_folder(common, &format!("{}/.git", folder(path))))
}

fn registered_id(paths: &[&str], backend: &dyn WorkBackend) -> Result<Option<String>, String> {
    let mut cursor: Option<String> = None;
    for _ in 0..REPOSITORY_PAGES {
        let page = backend.list_repositories(cursor.as_deref())?;
        for path in paths {
            let found = page
                .items
                .iter()
                .find(|repo| is_registered_at(&repo.identity_key, path));
            if let Some(repo) = found {
                return Ok(Some(repo.id.clone()));
            }
        }
        cursor = page.next_cursor.filter(|_| page.has_more);
        if cursor.is_none() {
            return Ok(None);
        }
    }
    // Unknown is not "none".
    Err("More repositories are registered than the Dashboard looks through.".into())
}

/// The open tasks filed under the repository any of `paths` names.
pub fn read_tasks(paths: &[&str], backend: &dyn WorkBackend) -> Result<OpenTasks, String> {
    let Some(id) = registered_id(paths, backend)? else {
        return Ok(OpenTasks::default());
    };
    let mut out = OpenTasks {
        registered: true,
        ..Default::default()
    };
    // A task that moved between two of these reads can be in both.
    let mut at: HashMap<String, usize> = HashMap::new();
    for (count, status) in out.counts.iter_mut().zip(OPEN) {
        let page = backend.list_tasks(&id, status, TASK_PAGE)?;
        *count = page.total;
        out.truncated |= page.has_more || page.total > page.items.len();
        for task in page.items {
            match at.get(&task.id) {
                Some(had) => out.tasks[*had] = task,
                None => {
                    at.insert(task.id.clone(), out.tasks.len());
                    out.tasks.push(task);
                }
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentState {
    Needs,
    Running,
    Idle,
    /// Started outside the app: nobody here sees what it asks for.
    Outside,
}

impl AgentState {
    pub fn word(self) -> &'static str {
        match self {
            Self::Needs => "Needs you",
            Self::Running => "Running",
            Self::Idle => "Idle",
            Self::Outside => "Outside",
        }
    }
}

/// Reasons that ask for a person, as `agents/plane.ts` names them.
const ASKS: [&str; 5] = ["needs-you", "error", "pending", "blocked", "signalled"];

/// `None` for a row that neither runs nor asks.
pub fn agent_state(row: &AgentRow) -> Option<AgentState> {
    if row.origin == AgentOrigin::Session {
        None
    } else if row
        .attention
        .iter()
        .any(|reason| ASKS.contains(&reason.as_str()))
    {
        Some(AgentState::Needs)
    } else if row.presence != AgentPresence::Live {
        None
    } else if row.fully_idle {
        Some(AgentState::Idle)
    } else {
        Some(AgentState::Running)
    }
}

/// A conversation whose turn ended is idle, read or not.
pub fn thread_state(thread: &ThreadRow) -> AgentState {
    if thread.needs_action {
        AgentState::Needs
    } else if matches!(thread.status.as_str(), "working" | "background") {
        AgentState::Running
    } else {
        AgentState::Idle
    }
}

/// Why the sessions started elsewhere are only a lower bound.
pub fn live_shortfall(live: Option<&LiveSessionFacet>) -> Option<String> {
    let live = live.filter(|live| !live.ok)?;
    let names = |fits: fn(&LiveKindStatus) -> bool| {
        let kinds = live.kinds.iter().filter(|kind| fits(kind));
        let names: Vec<_> = kinds.map(|kind| kind_label(&kind.kind)).collect();
        (!names.is_empty()).then(|| names.join(", "))
    };
    if let Some(unseen) = names(|kind| !kind.ok) {
        return Some(format!(
            "Couldn't check for {unseen} sessions started outside Waylode."
        ));
    }
    if let Some(unsure) = names(|kind| kind.unverified > 0 || kind.truncated) {
        return Some(format!(
            "Some {unsure} sessions started outside Waylode couldn't be confirmed."
        ));
    }
    Some("Some sessions started outside Waylode couldn't be matched to a checkout.".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentDoor {
    Terminal(String),
    Thread(String),
    Agents,
}

/// One line of the agents card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentEntry {
    pub key: String,
    pub name: String,
    pub detail: String,
    pub state: AgentState,
    pub word: String,
    pub at: Option<i64>,
    pub door: AgentDoor,
}

fn first<'a>(words: &[&'a str]) -> &'a str {
    words
        .iter()
        .find(|word| !word.is_empty())
        .copied()
        .unwrap_or_default()
}

fn joined(words: &[&str]) -> String {
    let words: Vec<_> = words
        .iter()
        .filter(|word| !word.is_empty())
        .copied()
        .collect();
    words.join(" \u{b7} ")
}

/// Everybody at work in the repository, who asks first.
pub fn agent_entries(now: &AgentsNow) -> Vec<AgentEntry> {
    let mut out = Vec::new();
    for row in &now.rows {
        let Some(state) = agent_state(row) else {
            continue;
        };
        let label = kind_label(row.launcher.as_deref().unwrap_or(&row.kind));
        let label = first(&[&label, "Agent"]);
        let asked = if state == AgentState::Needs {
            row.attention_label.as_str()
        } else {
            ""
        };
        out.push(AgentEntry {
            key: row.id.clone(),
            name: first(&[&row.title, label]).into(),
            detail: joined(&[label, &row.checkout]),
            state,
            word: first(&[asked, state.word()]).into(),
            at: row.at,
            door: row
                .terminal
                .clone()
                .map_or(AgentDoor::Agents, AgentDoor::Terminal),
        });
    }
    for thread in &now.threads {
        let state = thread_state(thread);
        out.push(AgentEntry {
            key: format!("mavi:{}", thread.key),
            name: thread.title.clone(),
            detail: joined(&["Manvi", &thread.presence]),
            state,
            word: first(&[&thread.attention, state.word()]).into(),
            at: thread.last_activity_at,
            door: AgentDoor::Thread(thread.key.clone()),
        });
    }
    let ours: HashSet<&str> = now
        .threads
        .iter()
        .map(|thread| thread.conversation_id.as_str())
        .collect();
    for worktree in now.live.iter().flat_map(|live| &live.worktrees) {
        for session in &worktree.sessions {
            // `tree` marks a process of this app: it already has a row above.
            let known = session
                .session_id
                .as_deref()
                .is_some_and(|id| !id.is_empty() && ours.contains(id));
            if session.tree.is_some() || known {
                continue;
            }
            out.push(AgentEntry {
                key: format!("outside:{}:{}", session.kind, session.pid),
                name: first(&[&kind_label(&session.kind), "Agent"]).into(),
                detail: joined(&[base_name(&worktree.path), &session.status]),
                state: AgentState::Outside,
                word: AgentState::Outside.word().into(),
                at: None,
                door: AgentDoor::Agents,
            });
        }
    }
    out.sort_by_key(|entry| (entry.state, Reverse(entry.at.unwrap_or(0))));
    out
}

pub fn agent_segments(entries: &[AgentEntry]) -> Vec<Segment> {
    let of = |state| entries.iter().filter(|entry| entry.state == state).count();
    vec![
        segment("Needs you", of(AgentState::Needs), Fill::Warn),
        segment("Running", of(AgentState::Running), Fill::Ok),
        segment("Idle", of(AgentState::Idle), Fill::Neutral),
        segment(
            "Started outside Waylode",
            of(AgentState::Outside),
            Fill::Info,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::projection::tests::{inputs, parked, worktree};
    use super::super::projection::{project, Inputs};
    use super::*;
    use crate::backend::Scripted;
    use crate::wire::{LiveSession, LiveWorktree, RegisteredRepository, TaskPage, WorktreeInfo};

    fn pr(number: u64, review: &str, checks: &str) -> PullRequestInfo {
        PullRequestInfo {
            number,
            review_decision: review.into(),
            ci_status: checks.into(),
            ..Default::default()
        }
    }

    fn counts(segments: &[Segment]) -> Vec<usize> {
        segments.iter().map(|segment| segment.count).collect()
    }

    #[test]
    fn ready_needs_an_approval_and_checks_that_passed_or_do_not_exist() {
        let bucket = |review, checks| PrBucket::of(&pr(1, review, checks));
        assert_eq!(bucket("APPROVED", "success"), PrBucket::Ready);
        assert_eq!(bucket("APPROVED", "none"), PrBucket::Ready);
        assert_eq!(bucket("APPROVED", "pending"), PrBucket::Review);
        assert_eq!(bucket("APPROVED", "unknown"), PrBucket::Review);
        assert_eq!(bucket("APPROVED", "failure"), PrBucket::Failing);
        let draft = PullRequestInfo {
            is_draft: true,
            ..pr(1, "", "failure")
        };
        assert_eq!(PrBucket::of(&draft), PrBucket::Draft);
        assert_eq!(pr_detail(&pr(1, "", "weird")), "checks unknown");
        assert_eq!(
            pr_detail(&pr(1, "APPROVED", "success")),
            "approved \u{b7} checks passed"
        );
    }

    #[test]
    fn what_needs_somebody_comes_first() {
        let dated = |number, day| PullRequestInfo {
            updated_at: format!("2026-{day}-01T00:00:00Z"),
            ..pr(number, "", "success")
        };
        let mut list = vec![
            PullRequestInfo {
                is_draft: true,
                ..pr(1, "", "success")
            },
            dated(2, "01"),
            dated(3, "02"),
            pr(4, "CHANGES_REQUESTED", "success"),
            pr(5, "", "failure"),
        ];
        assert_eq!(counts(&pr_segments(&list)), [1, 1, 0, 2, 1]);
        rank_pull_requests(&mut list, None);
        assert_eq!(
            list.iter().map(|pr| pr.number).collect::<Vec<_>>(),
            [5, 4, 3, 2, 1]
        );
    }

    #[test]
    fn the_persons_own_come_first_in_any_case_of_the_login() {
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mine = names(&["bob", "Ada"]);
        let mut prs = vec![
            PullRequestInfo {
                assignees: names(&["bob"]),
                ..pr(1, "", "failure")
            },
            PullRequestInfo {
                assignees: mine.clone(),
                ..pr(2, "", "success")
            },
        ];
        rank_pull_requests(&mut prs, Some("ada"));
        assert_eq!(prs[0].number, 2);
        rank_pull_requests(&mut prs, None);
        assert_eq!(prs[0].number, 1);
        let issue = |number, day, assignees| IssueInfo {
            number,
            updated_at: format!("2026-{day}-01T00:00:00Z"),
            assignees,
            ..Default::default()
        };
        let mut issues = vec![issue(1, "02", vec![]), issue(2, "01", names(&["ada"]))];
        rank_issues(&mut issues, Some("ada"));
        assert_eq!(issues[0].number, 2);
        rank_issues(&mut issues, None);
        assert_eq!(issues[0].number, 1);
        assert!(!assigned_to(&mine, None));
        assert_eq!(
            assignee_text(&mine, Some("ada")),
            "assigned to you and 1 more"
        );
        assert_eq!(assignee_text(&mine, None), "assigned to bob and 1 more");
        assert_eq!(assignee_text(&[], Some("ada")), "");
    }

    #[test]
    fn a_missing_date_has_its_own_segment() {
        let now = 1_000 * DAY;
        let dates = [
            now,
            now - 7 * DAY,
            now - 8 * DAY,
            now - 31 * DAY,
            now - 91 * DAY,
            0,
        ];
        let segments = age_segments(dates.into_iter(), now);
        assert_eq!(counts(&segments), [2, 1, 1, 1, 1]);
        assert!(segment_summary(&segments).contains("No date 1"));
        assert_eq!(segment_summary(&[]), "Nothing to show");
    }

    #[test]
    fn branches_split_by_side_and_sort_by_date() {
        let branch = |name: &str, is_remote, at| BranchInfo {
            name: name.into(),
            is_remote,
            last_commit_timestamp: at,
            ..Default::default()
        };
        let all = [
            branch("a", false, 0),
            branch("b", false, 5),
            branch("origin/release/HEAD", true, 3),
            branch("c", false, 9),
        ];
        let names = |remote| {
            recent_branches(&all, remote)
                .iter()
                .map(|b| b.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(false), ["c", "b", "a"]);
        assert_eq!(names(true), ["origin/release/HEAD"]);
    }

    #[test]
    fn every_worktree_counts_once_and_an_unscanned_one_is_not_clean() {
        let with = |path: &str, files| WorktreeInfo {
            dirty_files: files,
            ..worktree(path, None)
        };
        let bare = WorktreeInfo {
            is_bare: true,
            ..with("/bare", None)
        };
        let list = [
            with("/a", Some(2)),
            with("/b", Some(0)),
            with("/c", None),
            with("/d", Some(0)),
            with("/e", Some(3)),
            bare,
        ];
        let checked = ["/a", "/b", "/c"].map(|path| (path.to_string(), None));
        let mut operations: HashMap<_, _> = checked.into();
        operations.insert("/e".into(), Some(parked()));
        let input = Inputs {
            worktrees: list.into_iter().map(Arc::new).collect(),
            operations,
            ..inputs()
        };
        let mut rows = project(input).rows;
        rows.extend(rows.clone());
        assert_eq!(counts(&worktree_segments(&rows)), [1, 1, 1, 2]);
    }

    fn task(id: &str) -> TaskCard {
        TaskCard {
            id: id.into(),
            priority: 2,
            ..Default::default()
        }
    }

    #[test]
    fn tasks_sort_by_deadline_then_owner_then_progress() {
        let mut list = vec![
            TaskCard {
                priority: 3,
                ..task("low")
            },
            TaskCard {
                owner: Some("me".into()),
                ..task("mine")
            },
            TaskCard {
                due_at: Some(10),
                ..task("late")
            },
            TaskCard {
                due_at: Some(20),
                ..task("later")
            },
            TaskCard {
                status: TaskStatus::InProgress,
                ..task("started")
            },
            TaskCard {
                priority: 0,
                ..task("urgent")
            },
        ];
        rank_tasks(&mut list, |task| task.owner.as_deref() == Some("me"));
        let ids: Vec<_> = list.iter().map(|task| task.id.as_str()).collect();
        assert_eq!(ids, ["late", "later", "mine", "started", "urgent", "low"]);
        assert_eq!(
            [0, 1, 2, 3, 9].map(priority_label),
            ["Urgent", "High", "Normal", "Low", "Normal"]
        );
    }

    #[test]
    fn an_owner_is_matched_to_the_git_identity() {
        let me = GitIdentity {
            name: Some("Grace Hopper".into()),
            email: Some("grace@example.com".into()),
        };
        for owner in ["grace hopper", "@grace", " GRACE@example.com "] {
            assert!(owned_by(Some(owner), Some(&me)), "{owner}");
        }
        for owner in [None, Some(""), Some("@"), Some("hopper")] {
            assert!(!owned_by(owner, Some(&me)), "{owner:?}");
        }
        assert!(!owned_by(Some("grace"), None));
        assert!(!owned_by(Some("grace"), Some(&GitIdentity::default())));
    }

    fn at(zone: &TimeZone, day: i8, hour: i8) -> i64 {
        let start = jiff::civil::date(2026, 3, 1).at(hour, 0, 0, 0);
        let moment = start.checked_add((i64::from(day) - 1).days()).unwrap();
        zone.to_timestamp(moment).unwrap().as_second()
    }

    #[test]
    fn a_deadline_is_in_exactly_one_place() {
        // The clocks change on 8 March here, inside the strip.
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let clock = Clock {
            now: at(&zone, 5, 12),
            zone: zone.clone(),
        };
        let due = [(5, 9), (5, 17), (8, 0), (18, 23), (19, 0), (1, 9)];
        let mut list: Vec<_> = due
            .iter()
            .map(|(day, hour)| TaskCard {
                due_at: Some(at(&zone, *day, *hour)),
                ..task("t")
            })
            .collect();
        list.push(task("none"));
        let got = Deadlines::of(&list, &clock);
        assert_eq!(got.days.len(), DEADLINE_DAYS);
        assert_eq!(got.days[13].day, jiff::civil::date(2026, 3, 18));
        let found = [
            got.days[0].count,
            got.days[3].count,
            got.days[13].count,
            got.overdue,
            got.later,
        ];
        assert_eq!(found, [1, 1, 1, 2, 1]);
        assert_eq!(got.dated(), 6);
        assert!(got
            .summary(false)
            .starts_with("Deadlines in the next 14 days: Thu 5 Mar, 1 task due; Sun 8 Mar"));
        assert_eq!(
            Deadlines::of(&[], &clock).summary(true),
            "No deadlines in the next 14 days among the tasks read"
        );

        let words = |day, hour| {
            relative_due(
                &TaskCard {
                    due_at: Some(at(&zone, day, hour)),
                    ..task("t")
                },
                &clock,
            )
            .unwrap()
        };
        assert_eq!(words(5, 9), ("today".into(), Urgency::Overdue));
        assert_eq!(words(6, 23), ("tomorrow".into(), Urgency::Soon));
        assert_eq!(words(4, 1), ("yesterday".into(), Urgency::Overdue));
        assert_eq!(words(1, 1).0, "4 days ago");
        assert_eq!(words(19, 0), ("in 14 days".into(), Urgency::Later));
        assert_eq!(relative_due(&task("none"), &clock), None);
        assert_eq!(clock.time(clock.now), "12:00:00");
        assert_eq!(clock.date_time(clock.now), "5 Mar 2026, 12:00");
    }

    fn repo(id: &str, common: &str) -> RegisteredRepository {
        RegisteredRepository {
            id: id.into(),
            identity_key: format!("local:{common}"),
            ..Default::default()
        }
    }

    #[test]
    fn no_tasks_are_asked_for_an_unknown_repository() {
        let host = Scripted::new();
        host.on(
            "list_repositories",
            TaskPage::whole(vec![repo("x", "/other/.git")]),
        );
        assert_eq!(read_tasks(&["/r"], host.as_ref()), Ok(OpenTasks::default()));
        assert!(host.calls("list_tasks").is_empty());
    }

    #[test]
    fn a_linked_worktree_finds_its_repository_on_a_later_page() {
        let host = Scripted::new();
        let first = TaskPage {
            has_more: true,
            next_cursor: Some("2".into()),
            ..TaskPage::whole(vec![repo("x", "/x/.git")])
        };
        host.on("list_repositories", first).then(
            "list_repositories",
            TaskPage::whole(vec![repo("r", "/main/.git")]),
        );
        let (none, moved) = (
            TaskPage::<TaskCard>::whole(vec![]),
            TaskPage::whole(vec![task("moved")]),
        );
        // In the order of `OPEN`: in progress, review, ready, backlog.
        host.on("list_tasks", &none)
            .then("list_tasks", &none)
            .then("list_tasks", &moved)
            .then(
                "list_tasks",
                TaskPage {
                    total: 300,
                    has_more: true,
                    ..moved.clone()
                },
            );
        let read = read_tasks(&["/lanes/one", "/main/"], host.as_ref()).unwrap();
        assert!(read.registered && read.truncated);
        assert_eq!((read.counts, read.tasks.len()), ([0, 0, 1, 300], 1));
        assert!(host
            .calls("list_tasks")
            .iter()
            .all(|call| call["repository_id"] == "r"));
    }

    #[test]
    fn a_lookup_that_stopped_is_not_no_tasks() {
        let host = Scripted::new();
        host.fail("list_repositories", "busy");
        assert_eq!(read_tasks(&["/r"], host.as_ref()), Err("busy".into()));
        let endless = TaskPage::<RegisteredRepository> {
            has_more: true,
            next_cursor: Some("n".into()),
            ..TaskPage::whole(vec![])
        };
        host.on("list_repositories", endless);
        assert!(read_tasks(&["/r"], host.as_ref()).is_err());
    }

    fn agent(presence: AgentPresence, attention: &[&str]) -> AgentRow {
        let attention = attention.iter().map(|reason| reason.to_string()).collect();
        AgentRow {
            id: "a".into(),
            kind: "codex".into(),
            presence,
            attention,
            ..Default::default()
        }
    }

    #[test]
    fn only_running_or_asking_agents_count() {
        use AgentPresence::{Exited, Live, OnDisk};
        assert_eq!(agent_state(&agent(Live, &[])), Some(AgentState::Running));
        assert_eq!(
            agent_state(&AgentRow {
                fully_idle: true,
                ..agent(Live, &[])
            }),
            Some(AgentState::Idle)
        );
        assert_eq!(
            agent_state(&agent(Exited, &["error"])),
            Some(AgentState::Needs)
        );
        assert_eq!(agent_state(&agent(OnDisk, &["dirty"])), None);
        assert_eq!(
            agent_state(&AgentRow {
                origin: AgentOrigin::Session,
                ..agent(Live, &[])
            }),
            None
        );
        let state = |status: &str, needs_action| {
            thread_state(&ThreadRow {
                status: status.into(),
                needs_action,
                ..Default::default()
            })
        };
        assert_eq!(
            [state("working", false), state("background", false)],
            [AgentState::Running; 2]
        );
        assert_eq!(
            [state("done", false), state("idle", false)],
            [AgentState::Idle; 2]
        );
        assert_eq!(state("review", true), AgentState::Needs);
    }

    #[test]
    fn who_asks_comes_first_and_no_session_counts_twice() {
        let session = |pid, tree: Option<&str>, id: Option<&str>| LiveSession {
            kind: "codex".into(),
            pid,
            tree: tree.map(Into::into),
            session_id: id.map(Into::into),
            ..Default::default()
        };
        let asks = AgentRow {
            attention_label: "Permission".into(),
            ..agent(AgentPresence::Live, &["needs-you"])
        };
        let now = AgentsNow {
            rows: vec![
                agent(AgentPresence::Live, &[]),
                AgentRow {
                    terminal: Some("t1".into()),
                    ..asks
                },
            ],
            threads: vec![ThreadRow {
                key: "k".into(),
                conversation_id: "c1".into(),
                title: "Fix it".into(),
                ..Default::default()
            }],
            live: Some(LiveSessionFacet {
                ok: true,
                worktrees: vec![LiveWorktree {
                    path: "/w/lane".into(),
                    sessions: vec![
                        session(1, Some("ours"), None),
                        session(2, None, Some("c1")),
                        session(3, None, None),
                    ],
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let entries = agent_entries(&now);
        let words: Vec<_> = entries.iter().map(|entry| entry.word.as_str()).collect();
        assert_eq!(words, ["Permission", "Running", "Idle", "Outside"]);
        assert_eq!(entries[0].door, AgentDoor::Terminal("t1".into()));
        assert_eq!(
            (entries[3].name.as_str(), entries[3].detail.as_str()),
            ("Codex", "lane")
        );
        assert_eq!(counts(&agent_segments(&entries)), [1, 1, 1, 1]);
    }

    #[test]
    fn a_partial_read_says_what_it_did_not_see() {
        let kind = LiveKindStatus {
            kind: "codex".into(),
            ok: true,
            ..Default::default()
        };
        let said = |kind, ok| {
            live_shortfall(Some(&LiveSessionFacet {
                ok,
                kinds: vec![kind],
                ..Default::default()
            }))
        };
        assert_eq!(said(kind.clone(), true), None);
        assert_eq!(live_shortfall(None), None);
        assert!(said(
            LiveKindStatus {
                ok: false,
                ..kind.clone()
            },
            false
        )
        .unwrap()
        .contains("check for Codex"));
        assert!(said(
            LiveKindStatus {
                unverified: 1,
                ..kind.clone()
            },
            false
        )
        .unwrap()
        .contains("Some Codex"));
        assert!(said(kind, false).unwrap().contains("matched to a checkout"));
    }
}
