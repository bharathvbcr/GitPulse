// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native notifications for Mavi threads.
//!
//! A thread is an agent session like a terminal tab's, so it reaches the
//! person through the same hub (`crate::alerts`): the same preference, quiet
//! hours, rate limit, "you are already looking at it" suppression, banner
//! withdrawal once the question is answered, and the copy Graft sends to the
//! phone. Before this a thread that stopped on an approval, finished, or
//! failed while the window was in the background said so only with an in-app
//! toast, which nobody looking at another app can see.
//!
//! The hub hears a thread under its session id (`mavi-<ms>-<n>`, already a
//! valid hub key, and never a terminal's). It is offered the way a PTY reader
//! offers, which the hub does not check against the terminal registry. The
//! session offers under one lock, in the order its status changed, so the
//! hub's queue receives a thread's notices in order.

use super::session::{MaviPhase, MaviSummary, MaviTarget};

/// The name the banner's heading leads with.
/// The page's own name for itself (the view, its notices and its rail all say
/// Mavi), not the harness the agent runs under.
pub(crate) const LABEL: &str = "Manvi chat";

/// The convention a Mavi notice arrives by, for the hub's status readout.
pub(crate) const CHANNEL: &str = "mavi";

/// What a thread last told the hub it stands asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Standing {
    /// Working, between turns after an interrupt, or not started.
    #[default]
    Quiet,
    /// Waiting on at least one permission request.
    Permission,
    /// Waiting only on questions (`AskUserQuestion`).
    Question,
    /// The last turn finished, but a task it sent to the background is still
    /// running: the work is not done, so this is a state, not a banner.
    Waiting,
    /// The last turn finished with nothing left running.
    Done,
    /// The last turn failed, or the agent exited on its own with an error.
    Failed,
    /// The agent ended cleanly (exit 0, or stopped here).
    Ended,
}

fn standing_of(summary: &MaviSummary, questions_only: bool) -> Standing {
    match summary.phase {
        MaviPhase::Ended if summary.exit_ok => Standing::Ended,
        MaviPhase::Ended => Standing::Failed,
        MaviPhase::Approval if summary.pending > 0 && questions_only => Standing::Question,
        MaviPhase::Approval if summary.pending > 0 => Standing::Permission,
        MaviPhase::Idle => match summary.last_turn.as_deref() {
            Some("ok") if summary.background_tasks > 0 => Standing::Waiting,
            Some("ok") => Standing::Done,
            Some("failed") => Standing::Failed,
            // An interrupt is something the person did, not news for them.
            _ => Standing::Quiet,
        },
        MaviPhase::Ready | MaviPhase::Working | MaviPhase::Approval | MaviPhase::Disconnected => {
            Standing::Quiet
        }
    }
}

/// What the session has told the hub so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Tracker {
    pub(crate) standing: Standing,
    /// How many turn ends the standing reflects.
    pub(crate) turn_ends: u64,
}

/// The hub event a status change means, and what the session has then told it.
///
/// A standing that has not changed is not news, so a status re-emitted for a
/// cost update or a touched file never repeats a banner, with one exception:
/// a new turn end. Claude Code starts a turn by itself when a background task
/// reports back, and that turn ends with the thread idle as before, so a
/// second "finished" is real news. Between turn ends, the background list
/// emptying does not announce: the turn the finished task starts will.
///
/// Leaving an ask for plain work is `prompt_submitted`, which tells the hub
/// the question was answered and takes its banner down; it also clears a
/// "finished" banner when the person starts the next turn.
pub(crate) fn step(
    previous: Tracker,
    summary: &MaviSummary,
    questions_only: bool,
    turn_ends: u64,
) -> (Tracker, Option<&'static str>) {
    let mut now = standing_of(summary, questions_only);
    let new_end = turn_ends != previous.turn_ends;
    let settled = |s: Standing| matches!(s, Standing::Waiting | Standing::Done);
    if !new_end && settled(previous.standing) && settled(now) {
        now = previous.standing;
    }
    let next = Tracker {
        standing: now,
        turn_ends,
    };
    let repeat = new_end && matches!(now, Standing::Done | Standing::Failed);
    if now == previous.standing && !repeat {
        return (next, None);
    }
    let event = match now {
        Standing::Permission => "permission_prompt",
        Standing::Question => "elicitation_dialog",
        Standing::Waiting => "turn_finished",
        Standing::Done => "agent_completed",
        Standing::Failed => "error",
        Standing::Ended => "session_ended",
        Standing::Quiet => "prompt_submitted",
    };
    (next, Some(event))
}

/// Where the thread works, for the banner's heading: the worktree's folder
/// name, or the SSH host.
fn place(target: &MaviTarget) -> Option<String> {
    match target {
        MaviTarget::Local { root } => std::path::Path::new(root)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        MaviTarget::Ssh { host, .. } => Some(host.clone()),
    }
    .filter(|place| !place.is_empty())
}

/// The notice for one status change.
pub(crate) fn notice(summary: &MaviSummary, event: &'static str) -> Option<crate::alerts::Notice> {
    if !crate::alerts::bridge::valid_key(&summary.id) {
        return None;
    }
    Some(crate::alerts::Notice {
        key: summary.id.clone(),
        origin: crate::alerts::Origin::Terminal,
        label: LABEL.to_owned(),
        place: place(&summary.target),
        event: Some(event),
        detail: None,
        is_agent: true,
        channel: CHANNEL,
        subject: None,
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: summary
            .conversation_id
            .clone()
            .filter(|id| crate::alerts::bridge::valid_key(id)),
    })
}

/// Tells the hub. Never blocks: a full queue is counted by the hub and the
/// thread carries on.
pub(crate) fn offer(summary: &MaviSummary, event: &'static str) {
    if let Some(notice) = notice(summary, event) {
        crate::alerts::offer(notice);
    }
}

/// The notice for a finished CI run on a thread's branch.
///
/// Its key is not the thread's own: a result is news about a branch, so it must
/// neither answer nor replace what the thread stands asking for, nor say that
/// the thread is done. `hook-` is the hub's namespace for a key no session has,
/// which leaves a banner and nothing else; the page finds the thread in it. One
/// key per outcome, so a pass right behind a failure does not hide it.
pub(crate) fn ci_notice(
    session_id: &str,
    worktree: &str,
    branch: &str,
    run: &crate::github::WorkflowRunInfo,
) -> Option<crate::alerts::Notice> {
    use crate::github::outcome::RunOutcome;
    let (word, said) = match run.outcome {
        RunOutcome::Passed => ("passed", "passed"),
        RunOutcome::Failed => ("failed", "failed"),
        RunOutcome::Cancelled => ("cancelled", "was cancelled"),
        _ => return None,
    };
    let key = format!("hook-ci-{word}-{session_id}");
    if !crate::alerts::bridge::valid_key(&key) {
        return None;
    }
    let workflow = match run.name.trim() {
        "" => "CI",
        name => name,
    };
    Some(crate::alerts::Notice {
        key,
        origin: crate::alerts::Origin::Terminal,
        label: LABEL.to_owned(),
        place: place(&MaviTarget::Local {
            root: worktree.to_owned(),
        }),
        event: None,
        detail: Some(format!("{workflow} {said} on {branch}")),
        is_agent: true,
        channel: CHANNEL,
        subject: None,
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: None,
    })
}

/// Tells the hub of a finished CI run on a thread's branch.
pub(crate) fn offer_ci(
    session_id: &str,
    worktree: &str,
    branch: &str,
    run: &crate::github::WorkflowRunInfo,
) {
    if let Some(notice) = ci_notice(session_id, worktree, branch, run) {
        crate::alerts::offer(notice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ci_result_is_a_banner_that_leaves_the_threads_own_state_alone() {
        let run = |conclusion: &str| crate::github::WorkflowRunInfo {
            id: 7,
            name: "Tests".into(),
            title: String::new(),
            status: "completed".into(),
            conclusion: conclusion.into(),
            head_branch: "mavi/docs-1a2b".into(),
            url: String::new(),
            created_at: String::new(),
            started_at: String::new(),
            updated_at: String::new(),
            head_sha: String::new(),
            event: "push".into(),
            outcome: crate::github::outcome::classify("completed", conclusion),
        };
        let of =
            |conclusion: &str| ci_notice("mavi-1-2", "/w/docs", "mavi/docs-1a2b", &run(conclusion));
        let failed = of("failure").unwrap();
        assert_eq!(failed.key, "hook-ci-failed-mavi-1-2");
        assert_eq!(
            failed.detail.as_deref(),
            Some("Tests failed on mavi/docs-1a2b")
        );
        assert_eq!(failed.place.as_deref(), Some("docs"));
        assert_eq!((failed.event, failed.is_agent), (None, true));
        assert_ne!(of("success").unwrap().key, failed.key);
        assert!(of("cancelled")
            .unwrap()
            .detail
            .unwrap()
            .contains("was cancelled"));
        assert!(of("skipped").is_none_or(|notice| notice.key != failed.key));
        assert!(ci_notice("mavi/../x", "/w", "b", &run("failure")).is_none());
    }

    fn summary(
        phase: MaviPhase,
        pending: usize,
        last_turn: Option<&str>,
        exit_ok: bool,
    ) -> MaviSummary {
        with_background(phase, pending, last_turn, exit_ok, 0)
    }

    fn with_background(
        phase: MaviPhase,
        pending: usize,
        last_turn: Option<&str>,
        exit_ok: bool,
        background_tasks: usize,
    ) -> MaviSummary {
        MaviSummary {
            id: "mavi-1795890000000-3".into(),
            backend: Default::default(),
            target: MaviTarget::Local {
                root: "/Users/x/Code/GitPulse/.claude/worktrees/docs".into(),
            },
            mode: "bypass".into(),
            model: None,
            effort: None,
            phase,
            conversation_id: Some("b8617512-2b9a-48b7-9c4f-ec65e24e71fe".into()),
            pending,
            turns: 1,
            cost_usd: 0.0,
            touched: Vec::new(),
            background_tasks,
            started_at_ms: 0,
            last_activity_ms: 0,
            exit: None,
            exit_ok,
            last_turn: last_turn.map(str::to_owned),
            thread_key: None,
            parent_key: None,
            launcher_id: None,
            limit_resets_at_ms: None,
            resume: None,
            capabilities: crate::mavi::session::MaviCapabilities::default(),
            commands_unchecked: false,
        }
    }

    /// Replays a run of statuses and returns the events the hub would hear.
    /// A status whose `last_turn` is set and whose phase is idle, failed or
    /// ended counts a turn end when the one before it was not the same
    /// status, as the session's `TurnEnded` signal would.
    fn run(statuses: &[(MaviSummary, bool)]) -> Vec<&'static str> {
        let ends: Vec<bool> = statuses
            .iter()
            .enumerate()
            .map(|(i, (status, _))| {
                status.phase == MaviPhase::Idle
                    && status.last_turn.is_some()
                    && (i == 0 || statuses[i - 1].0.phase != MaviPhase::Idle)
            })
            .collect();
        run_with_ends(statuses, &ends)
    }

    fn run_with_ends(statuses: &[(MaviSummary, bool)], ends: &[bool]) -> Vec<&'static str> {
        let mut tracker = Tracker::default();
        let mut turn_ends = 0;
        let mut events = Vec::new();
        for ((status, questions), ended) in statuses.iter().zip(ends) {
            turn_ends += u64::from(*ended);
            let (next, event) = step(tracker, status, *questions, turn_ends);
            tracker = next;
            events.extend(event);
        }
        events
    }

    /// The case that started this: a long command sent to the background.
    /// The turn that launched it ends with the command still running (a
    /// state, no banner); the list emptying says nothing by itself; the turn
    /// Claude Code starts when the command reports back ends with the thread
    /// idle as before, and that is the "finished" banner.
    #[test]
    fn a_background_task_is_announced_when_its_report_back_turn_ends() {
        let statuses = [
            (summary(MaviPhase::Working, 0, None, false), false),
            (
                with_background(MaviPhase::Idle, 0, Some("ok"), false, 1),
                false,
            ),
            (
                with_background(MaviPhase::Idle, 0, Some("ok"), false, 0),
                false,
            ),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
        ];
        let events = run_with_ends(&statuses, &[false, true, false, true]);
        assert_eq!(events, ["turn_finished", "agent_completed"]);
    }

    #[test]
    fn a_turn_claude_code_starts_itself_announces_its_own_end() {
        let statuses = [
            (summary(MaviPhase::Working, 0, None, false), false),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
            (summary(MaviPhase::Idle, 0, Some("failed"), false), false),
        ];
        let events = run_with_ends(&statuses, &[false, true, true, true]);
        assert_eq!(events, ["agent_completed", "agent_completed", "error"]);
    }

    #[test]
    fn an_approval_asks_once_and_its_answer_takes_the_banner_down() {
        let events = run(&[
            (summary(MaviPhase::Working, 0, None, false), false),
            (summary(MaviPhase::Approval, 1, None, false), false),
            // A second request beside the first, and a status re-emitted for
            // a cost update: neither is news.
            (summary(MaviPhase::Approval, 2, None, false), false),
            (summary(MaviPhase::Approval, 2, None, false), false),
            // One answered: the other is still waiting.
            (summary(MaviPhase::Approval, 1, None, false), false),
            (summary(MaviPhase::Working, 0, None, false), false),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
        ]);
        assert_eq!(
            events,
            ["permission_prompt", "prompt_submitted", "agent_completed"]
        );
    }

    #[test]
    fn a_question_is_not_called_a_permission() {
        let events = run(&[
            (summary(MaviPhase::Working, 0, None, false), false),
            (summary(MaviPhase::Approval, 1, None, false), true),
        ]);
        assert_eq!(events, ["elicitation_dialog"]);
    }

    #[test]
    fn nothing_is_news_before_the_first_turn_or_after_an_interrupt() {
        let events = run(&[
            (summary(MaviPhase::Ready, 0, None, false), false),
            (summary(MaviPhase::Working, 0, None, false), false),
            (
                summary(MaviPhase::Idle, 0, Some("interrupted"), false),
                false,
            ),
        ]);
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn a_failed_turn_and_a_crash_are_errors_and_a_clean_stop_only_resolves() {
        assert_eq!(
            run(&[
                (summary(MaviPhase::Working, 0, None, false), false),
                (summary(MaviPhase::Idle, 0, Some("failed"), false), false),
                // The crash that follows says nothing new.
                (summary(MaviPhase::Ended, 0, Some("failed"), false), false),
            ]),
            ["error"]
        );
        assert_eq!(
            run(&[
                (summary(MaviPhase::Approval, 1, None, false), false),
                (summary(MaviPhase::Ended, 0, None, false), false),
            ]),
            ["permission_prompt", "error"]
        );
        assert_eq!(
            run(&[
                (summary(MaviPhase::Working, 0, None, false), false),
                (summary(MaviPhase::Ended, 0, None, true), false),
            ]),
            ["session_ended"]
        );
    }

    #[test]
    fn the_next_turn_clears_a_finished_banner() {
        let events = run(&[
            (summary(MaviPhase::Working, 0, None, false), false),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
            (summary(MaviPhase::Working, 0, Some("ok"), false), false),
            (summary(MaviPhase::Idle, 0, Some("ok"), false), false),
        ]);
        assert_eq!(
            events,
            ["agent_completed", "prompt_submitted", "agent_completed"]
        );
    }

    /// Every event named here must be one the hub knows, or the hub drops it
    /// as unknown and the thread is silent again.
    #[test]
    fn every_event_is_one_the_hub_knows_and_the_notice_is_well_formed() {
        for event in [
            "permission_prompt",
            "elicitation_dialog",
            "turn_finished",
            "agent_completed",
            "error",
            "session_ended",
            "prompt_submitted",
        ] {
            assert!(crate::alerts::bridge::event(event).is_some(), "{event}");
        }
        let status = summary(MaviPhase::Approval, 1, None, false);
        let notice = notice(&status, "permission_prompt").expect("a valid key");
        assert_eq!(notice.key, status.id);
        assert_eq!(notice.place.as_deref(), Some("docs"));
        assert_eq!(notice.label, "Manvi chat");
        assert_eq!(notice.reason(), Some("needs your permission"));
        assert_eq!(
            notice.provider_session_id.as_deref(),
            Some("b8617512-2b9a-48b7-9c4f-ec65e24e71fe")
        );
        let ssh = MaviSummary {
            target: MaviTarget::Ssh {
                host: "build-box".into(),
                dir: "/srv/repo".into(),
                runner_id: None,
            },
            ..status.clone()
        };
        assert_eq!(notice_place(&ssh), Some("build-box".into()));
        let bad = MaviSummary {
            id: "mavi/../x".into(),
            ..status
        };
        assert!(super::notice(&bad, "error").is_none());
    }

    fn notice_place(summary: &MaviSummary) -> Option<String> {
        super::notice(summary, "error").and_then(|notice| notice.place)
    }
}
