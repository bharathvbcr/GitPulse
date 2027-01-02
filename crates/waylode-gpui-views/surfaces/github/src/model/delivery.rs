// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs and rollouts over time: one row per job, and when to look again.

use waylode_gpui_views::kit::format::parse_rfc3339;

use super::runs::{run_phase, run_state_label, Phase};
use crate::wire::{RolloutInfo, RolloutState, WorkflowRunInfo};

impl Phase {
    pub fn is_settled(self) -> bool {
        self != Self::InFlight
    }

    pub fn is_verdict(self) -> bool {
        matches!(self, Self::SettledOk | Self::SettledBad)
    }

    /// Four words, never the source's sentence.
    pub fn glance(self) -> &'static str {
        match self {
            Self::SettledOk => "Pass",
            Self::SettledBad => "Fail",
            Self::InFlight => "Live",
            Self::Unknown => "—",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineRow {
    pub id: String,
    pub label: String,
    pub sublabel: String,
    pub phase: Phase,
    pub state_label: String,
    pub started_at: String,
    pub ended_at: String,
    pub commit_sha: String,
    pub branch: String,
    pub trigger: String,
    pub url: String,
}

const MAX_LABEL_CHARS: usize = 200;
const GLANCE_NAME_CHARS: usize = 16;

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// One bounded line of somebody else's text.
pub fn display_text(value: &str) -> String {
    let parts: Vec<&str> = value
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .filter(|part| !part.is_empty())
        .collect();
    cut(parts.join(" ").trim(), MAX_LABEL_CHARS)
}

pub fn run_row(run: &WorkflowRunInfo) -> TimelineRow {
    let (title, name) = (display_text(&run.title), display_text(&run.name));
    let label = if !title.is_empty() {
        title.clone()
    } else if !name.is_empty() {
        name.clone()
    } else {
        format!("Run {}", run.id)
    };
    TimelineRow {
        id: run.id.to_string(),
        sublabel: if title.is_empty() || title == name {
            String::new()
        } else {
            name
        },
        label,
        phase: run_phase(run),
        state_label: run_state_label(run),
        started_at: run.started_at.clone(),
        ended_at: run.updated_at.clone(),
        commit_sha: run.head_sha.clone(),
        branch: run.head_branch.clone(),
        trigger: run.event.clone(),
        url: run.url.clone(),
    }
}

pub fn rollout_phase(state: &RolloutState) -> Phase {
    match state {
        RolloutState::Succeeded => Phase::SettledOk,
        RolloutState::Failed | RolloutState::Cancelled => Phase::SettledBad,
        RolloutState::Queued
        | RolloutState::PendingBuild
        | RolloutState::Progressing
        | RolloutState::Paused => Phase::InFlight,
        RolloutState::Skipped | RolloutState::Unspecified | RolloutState::Unrecognised { .. } => {
            Phase::Unknown
        }
    }
}

pub fn rollout_state_label(state: &RolloutState) -> String {
    match state {
        RolloutState::Unspecified => "Unspecified",
        RolloutState::Queued => "Queued",
        RolloutState::PendingBuild => "Building",
        RolloutState::Progressing => "Rolling out",
        RolloutState::Paused => "Paused",
        RolloutState::Succeeded => "Live",
        RolloutState::Failed => "Failed",
        RolloutState::Cancelled => "Canceled",
        RolloutState::Skipped => "Skipped",
        RolloutState::Unrecognised { raw } => return format!("Unknown ({raw})"),
    }
    .into()
}

/// The newest rollout that is serving, if one is.
pub fn current_rollout(rollouts: &[RolloutInfo]) -> Option<&RolloutInfo> {
    rollouts
        .iter()
        .find(|rollout| rollout.state == RolloutState::Succeeded)
}

/// Why a deploy target is refused. An abbreviation can name another commit
/// tomorrow, and this one reaches production.
pub fn commit_problem(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return Some("Enter the full commit SHA to deploy.".into());
    }
    if !value.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some("A commit SHA is hexadecimal — this contains other characters.".into());
    }
    (value.len() != 40).then(|| format!("A full 40-character SHA is required; this is {}. An abbreviation is an ambiguous target for something that reaches production.", value.len()))
}

pub fn rollout_row(rollout: &RolloutInfo) -> TimelineRow {
    let commit = rollout.commit.clone().unwrap_or_default();
    let message = commit.message.unwrap_or_default();
    TimelineRow {
        id: rollout.id.clone(),
        label: display_text(&rollout.id),
        sublabel: display_text(message.split('\n').next().unwrap_or_default()),
        phase: rollout_phase(&rollout.state),
        state_label: rollout_state_label(&rollout.state),
        started_at: rollout.create_time.clone().unwrap_or_default(),
        ended_at: rollout.update_time.clone().unwrap_or_default(),
        commit_sha: commit.hash,
        branch: commit.branch.unwrap_or_default(),
        trigger: String::new(),
        url: String::new(),
    }
}

impl TimelineRow {
    /// The shorter of the two names: a workflow, rather than a commit's subject.
    pub fn glance_name(&self) -> String {
        let (label, sublabel) = (display_text(&self.label), display_text(&self.sublabel));
        let shorter = sublabel.chars().count() <= label.chars().count();
        let chosen = if !sublabel.is_empty() && (label.is_empty() || shorter) {
            sublabel
        } else {
            label
        };
        cut(&chosen, GLANCE_NAME_CHARS)
    }

    pub fn glance_title(&self) -> String {
        [&self.label, &self.state_label, &self.branch, &self.trigger]
            .into_iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Seconds, or `None` when either end is not known or they disagree.
    pub fn seconds(&self, now: i64) -> Option<i64> {
        let started = parse_rfc3339(self.started_at.trim())?;
        let ended = if self.phase == Phase::InFlight {
            now
        } else {
            parse_rfc3339(self.ended_at.trim())?
        };
        Some(ended - started).filter(|span| *span >= 0)
    }
}

pub fn longest(rows: &[TimelineRow], now: i64) -> Option<i64> {
    rows.iter().filter_map(|row| row.seconds(now)).max()
}

/// The bar's part of the track, 0 to 1. A known duration is always visible.
pub fn bar_part(seconds: Option<i64>, longest: Option<i64>) -> Option<f32> {
    let (seconds, longest) = (seconds?, longest.filter(|l| *l > 0)?);
    Some((seconds as f32 / longest as f32).clamp(0.015, 1.0))
}

pub fn format_seconds(seconds: Option<i64>) -> String {
    match seconds {
        None | Some(i64::MIN..=-1) => "—".into(),
        Some(s @ 0..=59) => format!("{s}s"),
        Some(s @ 60..=3599) => format!("{}m {:02}s", s / 60, s % 60),
        Some(s) => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

/// The middle duration of the rows that have a verdict, and how many there are.
pub fn median(rows: &[TimelineRow], now: i64) -> Option<(i64, usize)> {
    let mut all: Vec<i64> = rows
        .iter()
        .filter(|row| row.phase.is_verdict())
        .filter_map(|row| row.seconds(now))
        .collect();
    all.sort_unstable();
    let mid = all.len() / 2;
    let middle = match all.len() {
        0 => return None,
        n if n % 2 == 1 => all[mid],
        _ => (all[mid - 1] + all[mid]) / 2,
    };
    Some((middle, all.len()))
}

/// Rows that were moving and are not any more. A row seen for the first time
/// is not news.
pub fn settled_since<'a>(before: &[TimelineRow], now: &'a [TimelineRow]) -> Vec<&'a TimelineRow> {
    now.iter()
        .filter(|row| {
            row.phase.is_settled()
                && before
                    .iter()
                    .find(|old| old.id == row.id)
                    .is_some_and(|old| old.phase == Phase::InFlight)
        })
        .collect()
}

pub fn any_in_flight(rows: &[TimelineRow]) -> bool {
    rows.iter().any(|row| row.phase == Phase::InFlight)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VerdictRate {
    /// `None` when nothing could be judged, which is not zero.
    pub percent: Option<f64>,
    pub passed: usize,
    pub failed: usize,
    pub unjudged: usize,
}

pub fn verdict_rate(rows: &[TimelineRow]) -> VerdictRate {
    let count = |phase| rows.iter().filter(|row| row.phase == phase).count();
    let (passed, failed) = (count(Phase::SettledOk), count(Phase::SettledBad));
    let judged = passed + failed;
    VerdictRate {
        percent: (judged > 0).then(|| (passed as f64 / judged as f64 * 1000.0).round() / 10.0),
        passed,
        failed,
        unjudged: rows.len() - judged,
    }
}

const BASE_MS: u64 = 6_000;
const MOST_MS: u64 = 60_000;
const LONGEST_SECONDS: i64 = 15 * 60;
const MOST_POLLS: u32 = 200;
const MOST_FAILURES: u32 = 5;

/// How often to look again while something is moving, and when to give up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Poll {
    started: Option<i64>,
    polls: u32,
    failures: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollStep {
    /// Look again after this many milliseconds.
    Wait(u64),
    Idle,
    /// Gave up, and why. A person can start it again.
    Paused(String),
}

impl Poll {
    pub fn next(&self, moving: bool, now: i64) -> PollStep {
        if !moving {
            return PollStep::Idle;
        }
        if self.failures >= MOST_FAILURES {
            return PollStep::Paused(format!(
                "stopped after {} consecutive failures",
                self.failures
            ));
        }
        if self.polls >= MOST_POLLS {
            return PollStep::Paused(format!("stopped after {} polls", self.polls));
        }
        let elapsed = self
            .started
            .map_or(0, |started| now.saturating_sub(started));
        if elapsed >= LONGEST_SECONDS {
            return PollStep::Paused(format!(
                "stopped after {} minutes of live polling",
                (elapsed + 30) / 60
            ));
        }
        PollStep::Wait((BASE_MS << self.failures).min(MOST_MS))
    }

    pub fn polled(&mut self, ok: bool, now: i64) {
        self.started.get_or_insert(now);
        self.polls = self.polls.saturating_add(1);
        self.failures = if ok {
            0
        } else {
            self.failures.saturating_add(1)
        };
    }

    /// Everything settled, or a person asked for another go.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{RolloutCommit, RunOutcome};
    use Phase::{InFlight, SettledBad, SettledOk, Unknown};

    const T0: i64 = 1_789_632_000; // 2026-09-17T08:00:00Z
    const EVERY: [Phase; 4] = [InFlight, SettledOk, SettledBad, Unknown];

    fn at(seconds: i64) -> String {
        let s = T0 + seconds;
        let (y, m, d) = waylode_gpui_views::kit::format::civil_from_days(s.div_euclid(86_400));
        let t = s.rem_euclid(86_400);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            t / 3600,
            t / 60 % 60,
            t % 60
        )
    }

    fn row(id: &str, phase: Phase) -> TimelineRow {
        TimelineRow {
            id: id.into(),
            label: "run".into(),
            sublabel: String::new(),
            phase,
            state_label: "Passed".into(),
            started_at: at(0),
            ended_at: at(60),
            commit_sha: String::new(),
            branch: "main".into(),
            trigger: "push".into(),
            url: String::new(),
        }
    }

    #[test]
    fn a_run_is_measured_from_its_start() {
        let run = WorkflowRunInfo {
            id: 987,
            outcome: RunOutcome::Passed,
            title: "Fix".into(),
            name: "CI".into(),
            status: "completed".into(),
            conclusion: "success".into(),
            created_at: "2026-09-17T07:50:00Z".into(),
            started_at: at(0),
            updated_at: at(300),
            ..Default::default()
        };
        let row = run_row(&run);
        assert_eq!((row.id.as_str(), row.sublabel.as_str()), ("987", "CI"));
        assert_eq!(row.seconds(0), Some(300));
        let same = WorkflowRunInfo {
            title: "CI".into(),
            ..run.clone()
        };
        assert_eq!(run_row(&same).sublabel, "");
        let bare = WorkflowRunInfo {
            id: 1,
            ..Default::default()
        };
        assert_eq!(run_row(&bare).label, "Run 1");
    }

    #[test]
    fn text_is_one_bounded_line() {
        assert_eq!(display_text("a\nb\r\nc\u{2028}d\u{2029}e"), "a b c d e");
        let long = display_text(&"👩‍👩‍👧‍👦".repeat(400));
        assert_eq!(long.chars().count(), MAX_LABEL_CHARS + 1);
    }

    #[test]
    fn a_glance_takes_the_shorter_name() {
        let named = |label: &str, sublabel: &str| {
            TimelineRow {
                label: label.into(),
                sublabel: sublabel.into(),
                ..row("1", SettledOk)
            }
            .glance_name()
        };
        assert_eq!(
            named("chore(vendor): re-vendor dc-store from upstream", "CI"),
            "CI"
        );
        assert_eq!(named("rollout-7f3", "fix the thing on main"), "rollout-7f3");
        assert_eq!(named("", ""), "");
        let long = named(&"👩‍👩‍👧‍👦".repeat(40), "");
        assert!(long.chars().count() <= GLANCE_NAME_CHARS + 1 && long.ends_with('…'));
        assert_eq!(EVERY.map(Phase::glance), ["Live", "Pass", "Fail", "—"]);
        assert_eq!(
            row("1", SettledOk).glance_title(),
            "run · Passed · main · push"
        );
    }

    #[test]
    fn an_unknown_duration_is_never_a_number() {
        assert_eq!(row("1", SettledOk).seconds(T0 + 999), Some(60));
        let with = |started: &str, ended: &str, phase| TimelineRow {
            started_at: started.into(),
            ended_at: ended.into(),
            ..row("1", phase)
        };
        assert_eq!(with("", "", InFlight).seconds(T0), None);
        assert_eq!(with(&at(0), "", SettledOk).seconds(T0), None);
        assert_eq!(with(&at(0), "not a date", SettledOk).seconds(T0), None);
        assert_eq!(with(&at(0), "", InFlight).seconds(T0 + 30), Some(30));
        assert_eq!(with(&at(0), "", InFlight).seconds(T0 - 1), None);
        assert_eq!(with(&at(0), &at(-60), SettledOk).seconds(T0), None);
        assert_eq!(with(&at(0), &at(0), SettledOk).seconds(T0), Some(0));
    }

    #[test]
    fn bars_are_scaled_to_the_longest() {
        let rows = [
            row("1", SettledOk),
            TimelineRow {
                started_at: String::new(),
                ..row("2", SettledOk)
            },
            TimelineRow {
                ended_at: at(90),
                ..row("3", SettledOk)
            },
        ];
        assert_eq!(longest(&rows, T0), Some(90));
        assert_eq!(longest(&rows[1..2], T0), None);
        assert_eq!(bar_part(Some(200), Some(100)), Some(1.0));
        assert!(bar_part(Some(1), Some(10_000_000)).unwrap() > 0.0);
        for (seconds, most) in [(None, Some(1)), (Some(1), None), (Some(1), Some(0))] {
            assert_eq!(bar_part(seconds, most), None);
        }
    }

    #[test]
    fn durations_read_by_their_size() {
        for (seconds, text) in [
            (None, "—"),
            (Some(-1), "—"),
            (Some(3), "3s"),
            (Some(60), "1m 00s"),
            (Some(125), "2m 05s"),
            (Some(3600), "1h 00m"),
            (Some(4320), "1h 12m"),
        ] {
            assert_eq!(format_seconds(seconds), text);
        }
    }

    #[test]
    fn the_median_is_of_rows_with_a_verdict() {
        let settled = |seconds, phase| TimelineRow {
            ended_at: at(seconds),
            ..row("1", phase)
        };
        assert_eq!(median(&[], T0), None);
        assert_eq!(
            median(
                &[
                    settled(10, SettledOk),
                    row("2", InFlight),
                    settled(30, SettledBad),
                    settled(999, Unknown)
                ],
                T0 + 10_000
            ),
            Some((20, 2))
        );
        assert_eq!(
            median(
                &[
                    settled(10, SettledOk),
                    settled(50, SettledOk),
                    settled(30, SettledOk)
                ],
                T0
            ),
            Some((30, 3))
        );
    }

    #[test]
    fn only_a_row_seen_moving_can_settle() {
        for from in EVERY {
            for to in EVERY {
                let (before, now) = ([row("1", from)], [row("1", to)]);
                let expected = usize::from(from == InFlight && to != InFlight);
                assert_eq!(settled_since(&before, &now).len(), expected);
            }
        }
        assert!(settled_since(&[], &[row("1", SettledBad)]).is_empty());
        assert!(settled_since(&[row("1", InFlight)], &[row("2", SettledOk)]).is_empty());
        assert!(!any_in_flight(&[row("1", Unknown)]));
        assert!(any_in_flight(&[row("1", Unknown), row("2", InFlight)]));
    }

    #[test]
    fn a_rate_counts_only_verdicts() {
        assert_eq!(verdict_rate(&[]).percent, None);
        let rate = verdict_rate(&EVERY.map(|phase| row("1", phase)));
        assert_eq!(rate.percent, Some(50.0));
        assert_eq!((rate.passed, rate.failed, rate.unjudged), (1, 1, 2));
        assert_eq!(verdict_rate(&[row("1", SettledBad)]).percent, Some(0.0));
        let two_of_three = [SettledOk, SettledOk, SettledBad].map(|phase| row("1", phase));
        assert_eq!(verdict_rate(&two_of_three).percent, Some(66.7));
    }

    #[test]
    fn polling_backs_off_and_gives_up() {
        let mut poll = Poll::default();
        assert_eq!(poll.next(false, 0), PollStep::Idle);
        assert_eq!(poll.next(true, 0), PollStep::Wait(6_000));
        let mut waits = Vec::new();
        for _ in 0..MOST_FAILURES {
            poll.polled(false, 0);
            if let PollStep::Wait(ms) = poll.next(true, 1) {
                waits.push(ms);
            }
        }
        assert_eq!(waits, [12_000, 24_000, 48_000, 60_000]);
        let PollStep::Paused(why) = poll.next(true, 1) else {
            panic!("kept polling")
        };
        assert!(why.contains("consecutive failures"));
        poll.reset();
        assert_eq!(poll.next(true, 1), PollStep::Wait(6_000));
    }

    #[test]
    fn a_poll_session_has_an_end() {
        let mut poll = Poll::default();
        poll.polled(true, 5_000);
        poll.polled(true, 5_010);
        assert_eq!(
            poll.next(true, 5_000 + LONGEST_SECONDS - 1),
            PollStep::Wait(6_000)
        );
        let PollStep::Paused(why) = poll.next(true, 5_000 + LONGEST_SECONDS) else {
            panic!("kept polling")
        };
        assert!(why.contains("15 minutes"));
        assert_eq!(poll.next(true, 10), PollStep::Wait(6_000));
        for _ in 0..MOST_POLLS {
            poll.polled(true, 5_000);
        }
        assert!(matches!(poll.next(true, 5_001), PollStep::Paused(_)));
    }

    fn rollout(id: &str, state: RolloutState) -> RolloutInfo {
        RolloutInfo {
            id: id.into(),
            state,
            ..Default::default()
        }
    }

    #[test]
    fn a_rollout_this_build_does_not_know_is_no_deploy() {
        let unknown = RolloutState::Unrecognised {
            raw: "TELEPORTED".into(),
        };
        assert_eq!(rollout_phase(&unknown), Unknown);
        assert!(rollout_state_label(&unknown).contains("TELEPORTED"));
        for (state, phase) in [
            (RolloutState::Succeeded, SettledOk),
            (RolloutState::Failed, SettledBad),
            (RolloutState::Cancelled, SettledBad),
            (RolloutState::Progressing, InFlight),
            (RolloutState::PendingBuild, InFlight),
            (RolloutState::Queued, InFlight),
            (RolloutState::Paused, InFlight),
            (RolloutState::Skipped, Unknown),
            (RolloutState::Unspecified, Unknown),
        ] {
            assert_eq!(rollout_phase(&state), phase);
            assert!(!rollout_state_label(&state).starts_with("Unknown"));
        }
    }

    #[test]
    fn the_live_rollout_is_the_newest_that_succeeded() {
        let all = [
            rollout("newest", RolloutState::Progressing),
            rollout("live", RolloutState::Succeeded),
            rollout("older", RolloutState::Succeeded),
        ];
        assert_eq!(current_rollout(&all).unwrap().id, "live");
        assert!(current_rollout(&[rollout("a", RolloutState::Failed)]).is_none());
    }

    #[test]
    fn a_deploy_needs_the_whole_commit() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(commit_problem(full), None);
        assert_eq!(
            commit_problem(&format!("  {}  ", full.to_uppercase())),
            None
        );
        for bad in ["", "   ", "0123456", "HEAD", "main", &"z".repeat(40)] {
            assert!(commit_problem(bad).is_some(), "{bad}");
        }
        assert!(commit_problem("0123456").unwrap().contains("ambiguous"));
    }

    #[test]
    fn a_rollout_row_has_only_the_subject() {
        let row = rollout_row(&RolloutInfo {
            create_time: Some(at(0)),
            update_time: Some(at(240)),
            commit: Some(RolloutCommit {
                message: Some("Ship it\nlong body".into()),
                ..Default::default()
            }),
            ..rollout("r1", RolloutState::Succeeded)
        });
        assert_eq!(row.sublabel, "Ship it");
        assert_eq!(row.seconds(0), Some(240));
        assert_eq!(row.trigger, "");
        assert_eq!(
            rollout_row(&rollout("r2", RolloutState::Queued)).label,
            "r2"
        );
    }
}
