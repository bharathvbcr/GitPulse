// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How many agents agents may start by a kickoff, and how deep: a rate, a count
//! for one task and a depth, each off until the person turns the limits on
//! ([`crate::tool_config::AgentStartSettings::start_limits`]).
//!
//! In memory only, so everything is counted since the app opened. The depth is
//! what the app recorded about the session that asks, never what an agent says:
//! one it does not know, a managed run's among them, is at depth 0.

use crate::tool_config::StartLimits;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Tells the page that a kickoff was refused for a limit. The payload is
/// [`Refusal`]; `installAgentStartNotices` listens.
pub const LIMITED_EVENT: &str = "agent-start-limited";

const WINDOW: Duration = Duration::from_secs(60);
/// How long a kickoff's tab may take to start its session and still be known as
/// that kickoff's.
const UNCLAIMED: Duration = Duration::from_secs(10 * 60);
/// Kickoffs, sessions and tasks remembered; the oldest is forgotten first.
const REMEMBERED: usize = 512;

/// Why a kickoff may not start another agent now.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Refusal {
    #[serde(skip)]
    pub code: &'static str,
    /// For the person: how many there were, and the limit.
    pub reason: String,
    /// The key of `agent_starts` that sets the limit.
    pub setting: &'static str,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} The person set this limit (agent_starts.{} in tools.json); do not start the agent another way",
            self.code, self.reason, self.setting
        )
    }
}

type Task = (String, String);

#[derive(Default)]
struct Inner {
    next: u64,
    /// Starts in the last [`WINDOW`], oldest first.
    recent: VecDeque<(u64, Instant)>,
    tasks: HashMap<Task, u32>,
    /// Kickoffs whose tab has not started its session, with the depth it gets.
    unclaimed: VecDeque<(String, u32, Instant)>,
    /// Sessions a kickoff started, with their depth.
    sessions: VecDeque<(String, u32)>,
}

#[derive(Default)]
pub struct AdmissionController {
    inner: Mutex<Inner>,
}

/// A start that was let through. Dropped without [`Permit::keep`], because
/// nothing started after all, it does not count.
#[must_use]
pub struct Permit {
    controller: Arc<AdmissionController>,
    start: u64,
    task: Option<Task>,
    depth: u32,
    kept: bool,
}

/// The task as every checkout of its repository names it.
fn task_key(repo: &str, task_id: Option<&str>) -> Option<Task> {
    let task = task_id.map(str::trim).filter(|task| !task.is_empty())?;
    let repo = crate::engine::git_cli::resolve_git_common_dir(Path::new(repo)).map_or_else(
        |_| repo.to_owned(),
        |dir| dir.to_string_lossy().into_owned(),
    );
    Some((repo, task.to_owned()))
}

fn agents(count: usize) -> String {
    format!("{count} agent{}", if count == 1 { "" } else { "s" })
}

fn refuse(
    limits: &StartLimits,
    inner: &mut Inner,
    task: Option<&Task>,
    caller_depth: u32,
    now: Instant,
) -> Result<(), Refusal> {
    if caller_depth >= limits.depth {
        return Err(Refusal {
            code: "kickoff_depth_exceeded",
            reason: format!(
                "The agent that asked was started by another agent, {caller_depth} deep, and the limit is {}.",
                limits.depth
            ),
            setting: "depth",
        });
    }
    while inner
        .recent
        .front()
        .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= WINDOW)
    {
        inner.recent.pop_front();
    }
    if inner.recent.len() >= limits.per_minute as usize {
        return Err(Refusal {
            code: "kickoff_rate_limited",
            reason: format!(
                "Agents started {} in the last minute, and the limit is {}.",
                agents(inner.recent.len()),
                limits.per_minute
            ),
            setting: "per_minute",
        });
    }
    let started = task
        .and_then(|task| inner.tasks.get(task))
        .copied()
        .unwrap_or(0);
    if started >= limits.per_task {
        return Err(Refusal {
            code: "kickoff_task_cap_reached",
            reason: format!(
                "Agents started {} for this task since Waylode opened, and the limit is {}.",
                agents(started as usize),
                limits.per_task
            ),
            setting: "per_task",
        });
    }
    Ok(())
}

impl AdmissionController {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether [`Self::admit`] would let this start through now. Takes nothing.
    pub fn check(
        &self,
        limits: Option<StartLimits>,
        repo: &str,
        task_id: Option<&str>,
        caller_depth: u32,
        now: Instant,
    ) -> Result<(), Refusal> {
        let Some(limits) = limits else {
            return Ok(());
        };
        let task = task_key(repo, task_id);
        refuse(&limits, &mut self.lock(), task.as_ref(), caller_depth, now)
    }

    /// Lets one kickoff through and counts it, or says why not. `None`, and
    /// nothing counted, while there are no limits.
    pub fn admit(
        self: &Arc<Self>,
        limits: Option<StartLimits>,
        repo: &str,
        task_id: Option<&str>,
        caller_depth: u32,
        now: Instant,
    ) -> Result<Option<Permit>, Refusal> {
        let Some(limits) = limits else {
            return Ok(None);
        };
        let task = task_key(repo, task_id);
        let mut inner = self.lock();
        refuse(&limits, &mut inner, task.as_ref(), caller_depth, now)?;
        let start = inner.next;
        inner.next += 1;
        inner.recent.push_back((start, now));
        if let Some(task) = &task {
            if inner.tasks.len() >= REMEMBERED && !inner.tasks.contains_key(task) {
                // Forgetting the least started task gives away the least.
                let least = inner
                    .tasks
                    .iter()
                    .min_by_key(|(_, count)| **count)
                    .map(|(task, _)| task.clone());
                if let Some(least) = least {
                    inner.tasks.remove(&least);
                }
            }
            *inner.tasks.entry(task.clone()).or_insert(0) += 1;
        }
        drop(inner);
        Ok(Some(Permit {
            controller: Arc::clone(self),
            start,
            task,
            depth: caller_depth + 1,
            kept: false,
        }))
    }

    /// The tab of the kickoff `id` started `session`, which now has its depth.
    pub fn claim(&self, id: &str, session: &str, now: Instant) {
        let mut inner = self.lock();
        let Some(at) = inner.unclaimed.iter().position(|(known, ..)| known == id) else {
            return;
        };
        let Some((_, depth, since)) = inner.unclaimed.remove(at) else {
            return;
        };
        if now.saturating_duration_since(since) >= UNCLAIMED {
            return;
        }
        if inner.sessions.len() >= REMEMBERED {
            inner.sessions.pop_front();
        }
        inner.sessions.push_back((session.to_owned(), depth));
    }

    /// How many kickoffs deep `session` is: 0 for one the person started.
    pub fn depth_of(&self, session: &str) -> u32 {
        self.lock()
            .sessions
            .iter()
            .rev()
            .find(|(known, _)| known == session)
            .map_or(0, |(_, depth)| *depth)
    }
}

impl Permit {
    /// The kickoff went ahead, so it counts from now on.
    pub fn keep(mut self) {
        self.kept = true;
    }

    /// An id for the tab this kickoff opens, which the session it starts gives
    /// back ([`AdmissionController::claim`]).
    pub fn tab_id(&self, now: Instant) -> Result<String, String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|error| format!("no random kickoff id: {error}"))?;
        let id = format!("kick_{:032x}", u128::from_le_bytes(bytes));
        let mut inner = self.controller.lock();
        inner
            .unclaimed
            .retain(|(_, _, since)| now.saturating_duration_since(*since) < UNCLAIMED);
        if inner.unclaimed.len() >= REMEMBERED {
            inner.unclaimed.pop_front();
        }
        inner.unclaimed.push_back((id.clone(), self.depth, now));
        Ok(id)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        let mut inner = self.controller.lock();
        inner.recent.retain(|(start, _)| *start != self.start);
        let Some(task) = &self.task else {
            return;
        };
        if let Some(count) = inner.tasks.get_mut(task) {
            *count = count.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: StartLimits = StartLimits {
        per_minute: 2,
        per_task: 3,
        depth: 1,
    };

    fn start(
        controller: &Arc<AdmissionController>,
        task: &str,
        depth: u32,
        now: Instant,
    ) -> Result<Permit, &'static str> {
        controller
            .admit(Some(LIMITS), "/repo", Some(task), depth, now)
            .map(|permit| permit.expect("there are limits"))
            .map_err(|refusal| refusal.code)
    }

    #[test]
    fn without_limits_everything_starts_and_nothing_is_counted() {
        let controller = Arc::new(AdmissionController::default());
        let now = Instant::now();
        for _ in 0..50 {
            assert!(controller
                .admit(None, "/repo", Some("t"), 9, now)
                .unwrap()
                .is_none());
        }
        assert_eq!(controller.check(None, "/repo", Some("t"), 9, now), Ok(()));
        // The first counted start is the first.
        start(&controller, "t", 0, now).unwrap().keep();
        start(&controller, "t", 0, now).unwrap().keep();
        assert_eq!(
            start(&controller, "t", 0, now).err(),
            Some("kickoff_rate_limited")
        );
    }

    #[test]
    fn the_rate_is_per_minute_and_the_task_count_is_for_good() {
        let controller = Arc::new(AdmissionController::default());
        let now = Instant::now();
        start(&controller, "a", 0, now).unwrap().keep();
        start(&controller, "b", 0, now + Duration::from_secs(30))
            .unwrap()
            .keep();
        let full = now + Duration::from_secs(59);
        assert_eq!(
            start(&controller, "c", 0, full).err(),
            Some("kickoff_rate_limited")
        );
        let refusal = controller
            .check(Some(LIMITS), "/repo", Some("c"), 0, full)
            .unwrap_err();
        let said = refusal.to_string();
        assert!(
            said.starts_with("kickoff_rate_limited: ") && said.contains("agent_starts.per_minute"),
            "{said}"
        );
        assert!(refusal.reason.contains("started 2 agents"), "{said}");
        // The first leaves the window.
        start(&controller, "a", 0, now + WINDOW).unwrap().keep();
        start(&controller, "a", 0, now + WINDOW * 2).unwrap().keep();
        let later = now + WINDOW * 60;
        assert_eq!(
            start(&controller, "a", 0, later).err(),
            Some("kickoff_task_cap_reached")
        );
        start(&controller, "b", 0, later)
            .expect("another task")
            .keep();
        // The same id in another repository is another task.
        let elsewhere = controller.check(Some(LIMITS), "/other", Some("a"), 0, later);
        assert_eq!(elsewhere, Ok(()));
    }

    #[test]
    fn a_start_that_came_to_nothing_and_a_check_take_no_place() {
        let controller = Arc::new(AdmissionController::default());
        let now = Instant::now();
        for _ in 0..10 {
            drop(start(&controller, "a", 0, now).expect("the place was given back"));
            assert_eq!(
                controller.check(Some(LIMITS), "/repo", Some("a"), 0, now),
                Ok(())
            );
        }
        let held = start(&controller, "a", 0, now).unwrap();
        start(&controller, "a", 0, now).unwrap().keep();
        assert_eq!(
            start(&controller, "a", 0, now).err(),
            Some("kickoff_rate_limited")
        );
        drop(held);
        start(&controller, "a", 0, now)
            .expect("only its own place")
            .keep();
    }

    #[test]
    fn an_agent_that_a_kickoff_started_is_as_deep_as_the_app_recorded() {
        let controller = Arc::new(AdmissionController::default());
        let now = Instant::now();
        assert_eq!(controller.depth_of("person"), 0);
        let permit = start(&controller, "a", controller.depth_of("person"), now).unwrap();
        let id = permit.tab_id(now).unwrap();
        permit.keep();
        controller.claim("kick_made_up", "liar", now);
        assert_eq!(controller.depth_of("liar"), 0);
        controller.claim(&id, "child", now);
        assert_eq!(controller.depth_of("child"), 1);
        assert_eq!(
            start(&controller, "a", controller.depth_of("child"), now).err(),
            Some("kickoff_depth_exceeded")
        );
        // An id is good for one session.
        controller.claim(&id, "second", now);
        assert_eq!(controller.depth_of("second"), 0);
    }

    #[test]
    fn an_id_nobody_claims_expires_and_what_is_remembered_is_bounded() {
        let controller = Arc::new(AdmissionController::default());
        let now = Instant::now();
        let permit = start(&controller, "a", 0, now).unwrap();
        let late = permit.tab_id(now).unwrap();
        controller.claim(&late, "late", now + UNCLAIMED);
        assert_eq!(controller.depth_of("late"), 0);
        for n in 0..REMEMBERED + 10 {
            let id = permit.tab_id(now).unwrap();
            if n % 2 == 0 {
                controller.claim(&id, &format!("s{n}"), now);
            }
        }
        for _ in 0..REMEMBERED {
            let id = permit.tab_id(now).unwrap();
            controller.claim(&id, "again", now);
        }
        let inner = controller.lock();
        assert!(inner.unclaimed.len() <= REMEMBERED && inner.sessions.len() <= REMEMBERED);
    }
}
