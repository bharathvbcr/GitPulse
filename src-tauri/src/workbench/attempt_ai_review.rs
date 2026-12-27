// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! An AI review of what an ended agent run committed.
//!
//! It is advice beside the person's own review ([`super::review`]) and never
//! part of it: the merge gate reads none of this, and nothing here records a
//! decision. A review starts when the person asks for one, or on its own in a
//! repository where they turned that on. Turning it on confirms one
//! destination, and only that one: when the model has changed since, the run
//! is recorded as not reviewed and nothing is sent.
//!
//! One review runs at a time and a bounded number wait. Results are kept in
//! memory only, for the most recent runs.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;

use super::review::ended;
use super::WorkbenchState;
use crate::ai::review::{require_confirmed, review, AiReview, ReviewTarget};
use crate::ai::Route;
use crate::engine::git_cli::git_text;
use crate::insights::spend::{SpendBreakerSettings, SpendBreakerStatus};
use crate::ipc_error::CommandError;
use crate::supervisor::lock_or_recover;
use crate::tool_config::AiReviewRoute;

/// Reviews that may wait behind the running one.
const MAX_WAITING: usize = 32;
/// Runs whose newest review is remembered.
const MAX_KEPT: usize = 64;

/// The route an [`AiReviewRoute`] was confirmed for when it is Waylode's own
/// loopback client and not Manvi.
const LOOPBACK: &str = "loopback";

const ROUTE_CHANGED: &str =
    "The AI model changed. Turn automatic review on again to confirm where changes are sent.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptAiReviewStatus {
    Queued,
    Running,
    Done,
    Failed,
}

/// One run's AI review, as its task panel shows it.
#[derive(Debug, Clone, Serialize)]
pub struct AttemptAiReview {
    pub run_id: String,
    /// `None` when no review of this run was started.
    pub status: Option<AttemptAiReviewStatus>,
    /// The range `review` or `error` is about; empty before it was read.
    pub base_oid: String,
    pub head_oid: String,
    pub review: Option<AiReview>,
    pub error: Option<String>,
    /// Where finished runs of this repository are sent on their own, or `None`
    /// while that is off.
    pub automatic: Option<AiReviewRoute>,
    pub automatic_error: Option<String>,
}

/// Who a review is for, and what they agreed to.
#[derive(Debug, Clone)]
enum Origin {
    /// The run ended in a repository that may have automatic review on.
    Ended,
    /// The person pressed the button, having confirmed `confirmed_model` when
    /// that is a cloud one.
    Asked {
        confirmed_model: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
    },
}

#[derive(Debug, Clone)]
struct Job {
    run_id: String,
    origin: Origin,
}

#[derive(Debug, Clone)]
struct Kept {
    run_id: String,
    status: AttemptAiReviewStatus,
    base_oid: String,
    head_oid: String,
    review: Option<AiReview>,
    error: Option<String>,
}

#[derive(Default)]
pub(super) struct Queue(Mutex<Work>);

#[derive(Default)]
struct Work {
    waiting: VecDeque<Job>,
    /// A thread is taking jobs, or is about to.
    active: bool,
    kept: VecDeque<Kept>,
}

impl Work {
    fn keep(&mut self, kept: Kept) {
        self.kept.retain(|old| old.run_id != kept.run_id);
        self.kept.push_back(kept);
        if self.kept.len() > MAX_KEPT {
            let finished = self.kept.iter().position(|old| {
                matches!(
                    old.status,
                    AttemptAiReviewStatus::Done | AttemptAiReviewStatus::Failed
                )
            });
            self.kept.remove(finished.unwrap_or(0));
        }
    }
}

impl Queue {
    /// Adds a job. `Ok(true)` means no thread is taking jobs yet, and the
    /// caller must start one.
    fn push(&self, job: Job) -> Result<bool, CommandError> {
        let mut work = lock_or_recover(&self.0);
        let asked = matches!(job.origin, Origin::Asked { .. });
        // One wait per run: the range is read when the job starts, so the
        // newest commit is what gets reviewed.
        let replaced = match work.waiting.iter_mut().find(|w| w.run_id == job.run_id) {
            Some(waiting) => {
                if asked {
                    *waiting = job.clone();
                }
                true
            }
            None => false,
        };
        if !replaced {
            if work.waiting.len() >= MAX_WAITING {
                return Err(
                    "Too many reviews are waiting. Try again when some have finished.".into(),
                );
            }
            work.waiting.push_back(job.clone());
        }
        if asked {
            work.keep(Kept {
                run_id: job.run_id,
                status: AttemptAiReviewStatus::Queued,
                base_oid: String::new(),
                head_oid: String::new(),
                review: None,
                error: None,
            });
        }
        Ok(!std::mem::replace(&mut work.active, true))
    }

    /// The next job, or `None` with the queue marked idle.
    fn next(&self, closed: bool) -> Option<Job> {
        let mut work = lock_or_recover(&self.0);
        if closed {
            work.waiting.clear();
        }
        let job = work.waiting.pop_front();
        work.active = job.is_some();
        job
    }

    fn keep(&self, kept: Kept) {
        lock_or_recover(&self.0).keep(kept);
    }

    fn kept(&self, run_id: &str) -> Option<Kept> {
        let work = lock_or_recover(&self.0);
        work.kept.iter().find(|k| k.run_id == run_id).cloned()
    }

    fn waits(&self, run_id: &str) -> bool {
        let work = lock_or_recover(&self.0);
        work.waiting.iter().any(|w| w.run_id == run_id)
    }
}

/// Finds the model a request goes to, given a saved loopback endpoint.
type Resolve<'a> =
    &'a dyn Fn(Option<String>, Option<String>) -> Result<(Route, Option<String>), CommandError>;

/// Called once a run's exit is stored. Does nothing while no repository has
/// automatic review on; whether this run's has is read on the queue's thread.
pub(super) fn maybe_enqueue(state: &WorkbenchState, run_id: &str) {
    if !crate::tool_config::any_ai_review_ended_runs() {
        return;
    }
    let job = Job {
        run_id: run_id.to_string(),
        origin: Origin::Ended,
    };
    if let Err(why) = enqueue(state, job) {
        log::warn!(target: "workbench", "run {run_id} was not reviewed: {}", why.message());
    }
}

/// Asks for a review of `run_id` now, whatever the automatic setting is.
pub(crate) fn start(
    state: &WorkbenchState,
    run_id: &str,
    confirmed_model: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
) -> Result<AttemptAiReview, CommandError> {
    let range = Range::read(state, run_id)?;
    if !range.ended {
        return Err("This run has not ended. Its commits can be reviewed once it has.".into());
    }
    if range.base == range.tip {
        return Err("This run has not committed anything.".into());
    }
    enqueue(
        state,
        Job {
            run_id: run_id.to_string(),
            origin: Origin::Asked {
                confirmed_model,
                base_url,
                model,
            },
        },
    )?;
    view(state, run_id)
}

fn enqueue(state: &WorkbenchState, job: Job) -> Result<(), CommandError> {
    let queue = &state.0.ai_reviews;
    if !queue.push(job)? {
        return Ok(());
    }
    let host = state.clone();
    let spawned =
        crate::supervisor::spawn_once("ai-review", "AI review of agent runs", move || {
            drain(&host, &|base_url, model| {
                crate::commands::assist::route_for(base_url, model, &host)
            });
        });
    if let Err(error) = spawned {
        while let Some(job) = queue.next(false) {
            fail(
                state,
                &job.run_id,
                "",
                "",
                format!("The review couldn't start: {error}"),
            );
        }
    }
    Ok(())
}

/// Runs waiting jobs one after the other until none is left.
fn drain(state: &WorkbenchState, resolve: Resolve<'_>) {
    let queue = &state.0.ai_reviews;
    while let Some(job) = queue.next(state.check_open().is_err()) {
        let ran = catch_unwind(AssertUnwindSafe(|| run_job(state, &job, resolve)));
        if ran.is_err() {
            fail(
                state,
                &job.run_id,
                "",
                "",
                "The review stopped unexpectedly.".into(),
            );
        }
    }
}

fn fail(state: &WorkbenchState, run_id: &str, base: &str, head: &str, why: String) {
    state.0.ai_reviews.keep(Kept {
        run_id: run_id.to_string(),
        status: AttemptAiReviewStatus::Failed,
        base_oid: base.to_string(),
        head_oid: head.to_string(),
        review: None,
        error: Some(why),
    });
}

/// What an ended run committed on its own branch.
struct Range {
    cwd: PathBuf,
    branch: String,
    base: String,
    tip: String,
    ended: bool,
}

impl Range {
    fn read(state: &WorkbenchState, run_id: &str) -> Result<Self, CommandError> {
        let run = state
            .request("runs.get", &json!({"id": run_id}).to_string())
            .map_err(|e| e.message)?["item"]
            .clone();
        let branch = run["head_ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .filter(|b| b.starts_with(crate::harness::review::ATTEMPT_BRANCH_PREFIX))
            .ok_or("This run did not work on its own branch, so there is no range to review.")?
            .to_string();
        let base = run["head_oid"]
            .as_str()
            .ok_or("This run recorded no starting commit.")?
            .to_string();
        let cwd = PathBuf::from(
            run["cwd"]
                .as_str()
                .ok_or("This run recorded no checkout.")?,
        );
        let tip = tip_of(&cwd, &branch)?;
        Ok(Self {
            cwd,
            branch,
            base,
            tip,
            ended: ended(&run),
        })
    }
}

fn tip_of(cwd: &std::path::Path, branch: &str) -> Result<String, CommandError> {
    let spec = format!("refs/heads/{branch}^{{commit}}");
    Ok(git_text(cwd, &["rev-parse", "--verify", &spec])?
        .trim()
        .to_string())
}

fn run_job(state: &WorkbenchState, job: &Job, resolve: Resolve<'_>) {
    let range = match Range::read(state, &job.run_id) {
        Ok(range) => range,
        Err(why) => {
            // A run without a branch of its own has nothing to review, and
            // nobody asked for one.
            if matches!(job.origin, Origin::Asked { .. }) {
                fail(state, &job.run_id, "", "", why.into_message());
            }
            return;
        }
    };
    let confirmed = match &job.origin {
        Origin::Asked { .. } => None,
        Origin::Ended => {
            let route = match automatic_route(&range.cwd) {
                Ok(Some(route)) => route,
                Ok(None) => return,
                Err(why) => {
                    log::warn!(target: "workbench", "run {} was not reviewed: {}", job.run_id, why.message());
                    return;
                }
            };
            if !range.ended || range.base == range.tip || already_answered(state, job, &range) {
                return;
            }
            Some(route)
        }
    };
    state.0.ai_reviews.keep(Kept {
        run_id: job.run_id.clone(),
        status: AttemptAiReviewStatus::Running,
        base_oid: range.base.clone(),
        head_oid: range.tip.clone(),
        review: None,
        error: None,
    });
    match review_range(&range, &job.origin, confirmed.as_ref(), resolve) {
        Ok(review) => state.0.ai_reviews.keep(Kept {
            run_id: job.run_id.clone(),
            status: AttemptAiReviewStatus::Done,
            base_oid: range.base,
            head_oid: range.tip,
            review: Some(review),
            error: None,
        }),
        Err(why) => fail(
            state,
            &job.run_id,
            &range.base,
            &range.tip,
            why.into_message(),
        ),
    }
}

/// A range already reviewed, or refused, is not sent again on its own.
fn already_answered(state: &WorkbenchState, job: &Job, range: &Range) -> bool {
    state
        .0
        .ai_reviews
        .kept(&job.run_id)
        .is_some_and(|kept| kept.base_oid == range.base && kept.head_oid == range.tip)
}

fn review_range(
    range: &Range,
    origin: &Origin,
    confirmed: Option<&AiReviewRoute>,
    resolve: Resolve<'_>,
) -> Result<AiReview, CommandError> {
    let cwd = range.cwd.to_string_lossy();
    let (route, warning) = match (origin, confirmed) {
        (
            Origin::Asked {
                confirmed_model,
                base_url,
                model,
            },
            _,
        ) => {
            let resolved = resolve(base_url.clone(), model.clone())?;
            require_confirmed(&resolved.0, confirmed_model.as_deref())?;
            resolved
        }
        (Origin::Ended, Some(confirmed)) => {
            if confirmed.provider != LOOPBACK && confirmed.provider != "local" {
                let refusal = spend_refusal(&crate::insights::spend::breaker_settings(), || {
                    crate::insights::spend::spend_summary(&cwd).map(|s| s.breaker_status)
                });
                if let Some(why) = refusal {
                    return Err(why.into());
                }
            }
            // The saved endpoint of the loopback client is part of what was
            // confirmed, so it is the one offered now.
            let own = (confirmed.provider == LOOPBACK)
                .then(|| (confirmed.destination.clone(), confirmed.model.clone()));
            let (base_url, model) = own.unzip();
            let resolved = resolve(base_url, model)?;
            if describe(&resolved.0) != *confirmed {
                return Err(ROUTE_CHANGED.into());
            }
            resolved
        }
        (Origin::Ended, None) => return Err(ROUTE_CHANGED.into()),
    };
    let target = ReviewTarget::Range {
        base: range.base.clone(),
        head: range.tip.clone(),
    };
    let mut answer = review(&cwd, &target, route)?;
    if let Some(warning) = warning {
        answer.generation.warnings.insert(0, warning);
    }
    if tip_of(&range.cwd, &range.branch)? != range.tip {
        return Err(
            "The run's branch moved while it was being reviewed, so the answer was dropped. Review it again."
                .into(),
        );
    }
    Ok(answer)
}

/// Why an automatic review must not spend now, from the spend breakers: the
/// daily cap is reached, or the caps are on and spend cannot be read. The
/// per-session cap is about one agent session and does not count here.
///
/// It is a brake and not a budget: Manvi's own requests, reviews included, are
/// not in the usage record the caps read.
fn spend_refusal(
    settings: &SpendBreakerSettings,
    status: impl FnOnce() -> Result<SpendBreakerStatus, CommandError>,
) -> Option<String> {
    if !settings.config.enabled {
        return None;
    }
    if let Some(problem) = &settings.problem {
        return Some(format!("Not reviewed: {problem}"));
    }
    match status() {
        Ok(status) if status.daily_tripped => Some(format!(
            "Not reviewed: {}",
            status.reason.unwrap_or_default()
        )),
        Ok(_) => None,
        Err(why) => Some(format!(
            "Not reviewed: today's AI spend couldn't be read ({}).",
            why.message()
        )),
    }
}

/// The destination of `route`, as it is confirmed and compared.
fn describe(route: &Route) -> AiReviewRoute {
    match route {
        Route::Manvi(manvi) => AiReviewRoute {
            provider: manvi.provider.to_string(),
            model: manvi.model.clone(),
            destination: manvi.destination.clone(),
        },
        Route::Local(selection) => {
            let selection = selection.clone().unwrap_or_default();
            AiReviewRoute {
                provider: LOOPBACK.to_string(),
                model: selection.model,
                destination: selection.base_url,
            }
        }
    }
}

fn automatic_route(cwd: &std::path::Path) -> Result<Option<AiReviewRoute>, CommandError> {
    let dir = crate::harness::review::common_dir(cwd)?;
    Ok(crate::tool_config::ai_review_ended_runs(&dir)?)
}

/// What is known about one run's AI review. Starts nothing.
pub(crate) fn view(state: &WorkbenchState, run_id: &str) -> Result<AttemptAiReview, CommandError> {
    let run = state
        .request("runs.get", &json!({"id": run_id}).to_string())
        .map_err(|e| e.message)?["item"]
        .clone();
    let cwd = run["cwd"]
        .as_str()
        .ok_or("This run recorded no checkout.")?;
    let (automatic, automatic_error) = match automatic_route(std::path::Path::new(cwd)) {
        Ok(route) => (route, None),
        Err(why) => (None, Some(why.into_message())),
    };
    let queue = &state.0.ai_reviews;
    let kept = queue.kept(run_id);
    let status = if automatic.is_some() && queue.waits(run_id) {
        Some(AttemptAiReviewStatus::Queued)
    } else {
        kept.as_ref().map(|kept| kept.status)
    };
    let (base_oid, head_oid, review, error) = kept
        .map(|kept| (kept.base_oid, kept.head_oid, kept.review, kept.error))
        .unwrap_or_default();
    Ok(AttemptAiReview {
        run_id: run_id.to_string(),
        status,
        base_oid,
        head_oid,
        review,
        error,
        automatic,
        automatic_error,
    })
}

/// Turns automatic review on for the repository `repo_path` belongs to, bound
/// to the model it would use now, or off.
pub(crate) fn set_automatic(
    state: &WorkbenchState,
    repo_path: &str,
    enabled: bool,
    confirmed_model: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
) -> Result<(), CommandError> {
    let dir = crate::harness::review::common_dir(std::path::Path::new(repo_path))?;
    let route = if enabled {
        let (route, _) = crate::commands::assist::route_for(base_url, model, state)?;
        Some(confirmed_route(&route, confirmed_model.as_deref())?)
    } else {
        None
    };
    crate::tool_config::set_ai_review_ended_runs(&dir, route).map_err(CommandError::from)
}

fn confirmed_route(route: &Route, confirmed: Option<&str>) -> Result<AiReviewRoute, CommandError> {
    require_confirmed(route, confirmed)?;
    let named = describe(route);
    if named.model.is_empty() || named.destination.is_empty() {
        return Err("Choose the model that reviews changes first.".into());
    }
    Ok(named)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{ManviError, ManviRoute};
    use crate::test_support::env::{bind_env, env_serial};
    use crate::test_support::git_in;
    use serde_json::Value;
    use std::path::Path;
    use std::sync::Arc;

    const BRANCH: &str = "gitpulse/fix-1234abcd";

    fn commit(root: &Path, name: &str, text: &str) -> String {
        std::fs::write(root.join(name), text).unwrap();
        git_in(root, &["add", name]);
        git_in(root, &["commit", "-q", "-m", name]);
        git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    /// A run that ended on its own branch after committing `text`.
    fn ended_run(root: &Path, state: &WorkbenchState, text: &str) -> String {
        git_in(root, &["init", "-q", "-b", "main"]);
        commit(root, "base.txt", "base\n");
        git_in(root, &["switch", "-q", "-c", BRANCH]);
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Fix it","description":"d","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        state.request("runs.prepare_terminal", &json!({"id":"attempt","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string()).unwrap();
        let store = |method: &str, input: Value| {
            state
                .with_store(|store| super::super::query(store, method, &input.to_string()))
                .unwrap()
        };
        let owner = "native-1-1-1";
        store(
            "runs.claim",
            json!({"id":"attempt","request_id":"claim","expected_revision":1,"owner_id":owner,"session_id":"session"}),
        );
        let pid = std::process::id();
        let birth = crate::workbench::process_birth::read(pid).unwrap();
        store(
            "runs.started",
            json!({"id":"attempt","request_id":"started","expected_revision":2,"owner_id":owner,"session_id":"session","process_id":pid,"process_start":birth}),
        );
        store(
            "runs.finish",
            json!({"id":"attempt","request_id":"finish","expected_revision":3,"owner_id":owner,"session_id":"session","outcome":"exited","reason":"done","exit_code":0}),
        );
        commit(root, "agent.txt", text)
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        state: WorkbenchState,
        tip: String,
    }

    fn fixture(text: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&root).unwrap();
        let state = WorkbenchState::for_profile(&dir.path().join("profile.sqlite"));
        let tip = ended_run(&root, &state, text);
        Fixture {
            _dir: dir,
            root,
            state,
            tip,
        }
    }

    impl Fixture {
        fn turn_on(&self, route: &Route) {
            let dir = crate::harness::review::common_dir(&self.root).unwrap();
            crate::tool_config::set_ai_review_ended_runs(&dir, Some(describe(route))).unwrap();
        }

        /// What the run's exit does, on this thread and with `route`.
        fn run_ends(&self, route: &Route) {
            let job = Job {
                run_id: "attempt".into(),
                origin: Origin::Ended,
            };
            self.state.0.ai_reviews.push(job).unwrap();
            drain(&self.state, &|_, _| Ok((route.clone(), None)));
        }

        fn view(&self) -> AttemptAiReview {
            view(&self.state, "attempt").unwrap()
        }
    }

    type Calls = Arc<Mutex<Vec<Value>>>;

    fn cloud(model: &str, during: impl Fn() + Send + Sync + 'static) -> (Route, Calls) {
        let calls: Calls = Arc::default();
        let record = calls.clone();
        let name = model.to_string();
        let route = Route::Manvi(ManviRoute {
            model: model.into(),
            provider: "anthropic",
            destination: "Claude API via Manvi".into(),
            complete: Arc::new(move |params: Value| -> Result<Value, ManviError> {
                record.lock().unwrap().push(params.clone());
                let dry = params["dry_run"] == true;
                if !dry {
                    during();
                }
                Ok(json!({
                    "ok": true, "provider": "anthropic", "model": name,
                    "context_window": 200_000, "max_output_tokens": 4_096,
                    "text": if dry { "" } else { r#"{"summary":"s","findings":[{"title":"t","file_path":"agent.txt","start_line":1}]}"# },
                    "stop_reason": "end_turn", "input_tokens": 1, "output_tokens": 1,
                }))
            }),
        });
        (route, calls)
    }

    /// Runs `body` with a settings folder of its own.
    fn with_settings(body: impl FnOnce(&Path)) {
        let serial = env_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        body(config.path());
    }

    #[test]
    fn with_the_setting_off_an_ended_run_is_not_reviewed() {
        with_settings(|_| {
            let fixture = fixture("work\n");
            maybe_enqueue(&fixture.state, "attempt");
            assert!(!fixture.state.0.ai_reviews.waits("attempt"));
            let (route, calls) = cloud("m", || {});
            fixture.run_ends(&route);
            assert!(calls.lock().unwrap().is_empty());
            let view = fixture.view();
            assert_eq!((view.status, view.automatic), (None, None));
        });
    }

    /// Turned on by the person, then forbidden by the organization: a run that
    /// ends sends nothing, also one that was already waiting.
    #[test]
    fn a_policy_that_locks_the_setting_off_sends_nothing() {
        use crate::enterprise_policy::{locks::with_policy, parse_policy, PolicyLoadOutcome};
        with_settings(|_| {
            let fixture = fixture("work\n");
            let (route, calls) = cloud("m", || {});
            fixture.turn_on(&route);
            let lock = PolicyLoadOutcome::Loaded {
                policy: parse_policy(r#"{"locked_tool_config":{"ai_review_ended_runs":false}}"#)
                    .unwrap(),
                path: "/etc/waylode/policy.json".into(),
            };
            with_policy(&lock, || {
                maybe_enqueue(&fixture.state, "attempt");
                assert!(!fixture.state.0.ai_reviews.waits("attempt"));
                fixture.run_ends(&route);
                assert_eq!(fixture.view().automatic, None);
            });
            assert!(calls.lock().unwrap().is_empty());
            fixture.run_ends(&route);
            assert_eq!(calls.lock().unwrap().len(), 2, "lifted with the policy");
        });
    }

    #[test]
    fn an_ended_run_is_reviewed_once_and_the_merge_gate_and_disk_are_untouched() {
        with_settings(|config| {
            let fixture = fixture("work\n");
            let (route, calls) = cloud("m", || {});
            fixture.turn_on(&route);
            let gate = || {
                let review =
                    super::super::review::attempt_review(&fixture.state, "attempt", None).unwrap();
                (review.review, review.gate_on)
            };
            let before = gate();
            let files = || {
                let mut names: Vec<_> = std::fs::read_dir(config)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            let stored = files();
            fixture.run_ends(&route);
            fixture.run_ends(&route);
            let view = fixture.view();
            assert_eq!(view.status, Some(AttemptAiReviewStatus::Done), "{view:?}");
            assert_eq!(view.head_oid, fixture.tip);
            assert_eq!(view.review.unwrap().findings.len(), 1);
            assert_eq!(calls.lock().unwrap().len(), 2, "one question, one review");
            assert_eq!(gate(), before);
            assert_eq!(files(), stored, "a review was written to disk");
            assert!(git_text(&fixture.root, &["status", "--porcelain"])
                .unwrap()
                .is_empty());
        });
    }

    /// The setting is consent to one destination, not to whichever is chosen
    /// by the time a run ends.
    #[test]
    fn a_model_changed_since_the_setting_was_confirmed_receives_nothing() {
        with_settings(|_| {
            let fixture = fixture("work\n");
            let (confirmed, _) = cloud("cheap", || {});
            fixture.turn_on(&confirmed);
            let (other, calls) = cloud("expensive", || {});
            fixture.run_ends(&other);
            let view = fixture.view();
            assert_eq!(view.status, Some(AttemptAiReviewStatus::Failed));
            assert_eq!(view.error.as_deref(), Some(ROUTE_CHANGED));
            fixture.run_ends(&Route::Local(None));
            assert!(calls.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn a_branch_that_moves_during_the_review_drops_the_answer() {
        with_settings(|_| {
            let fixture = fixture("work\n");
            let root = fixture.root.clone();
            let (route, _) = cloud("m", move || {
                commit(&root, "later.txt", "later\n");
            });
            fixture.turn_on(&route);
            fixture.run_ends(&route);
            let view = fixture.view();
            assert_eq!(view.status, Some(AttemptAiReviewStatus::Failed));
            assert!(view.review.is_none());
        });
    }

    #[test]
    fn a_run_that_committed_a_secret_is_recorded_as_refused() {
        with_settings(|_| {
            let secret = format!(
                "ghp_{}",
                concat!("aB3dE5gH7jK9mN1p", "Q3sT5vW7yZ9bC1dE3fG5")
            );
            let fixture = fixture(&format!("token = \"{secret}\"\n"));
            let (route, calls) = cloud("m", || {});
            fixture.turn_on(&route);
            fixture.run_ends(&route);
            let view = fixture.view();
            assert!(view.status == Some(AttemptAiReviewStatus::Failed));
            assert!(!view.error.unwrap().contains(&secret));
            let calls = calls.lock().unwrap();
            assert!(calls.iter().all(|call| call["dry_run"] == true));
        });
    }

    #[test]
    fn saved_caps_that_cannot_be_read_stop_an_automatic_cloud_review() {
        with_settings(|config| {
            let fixture = fixture("work\n");
            let (route, calls) = cloud("m", || {});
            fixture.turn_on(&route);
            std::fs::write(
                config.join(crate::insights::spend::SPEND_BREAKERS_FILE),
                "{",
            )
            .unwrap();
            fixture.run_ends(&route);
            assert_eq!(fixture.view().status, Some(AttemptAiReviewStatus::Failed));
            assert!(calls.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn a_reached_daily_cap_refuses_and_caps_that_are_off_do_not() {
        let status = |daily: bool| SpendBreakerStatus {
            armed: true,
            tripped: true,
            daily_tripped: daily,
            tripped_sessions: vec!["long-one".into()],
            reason: Some("Daily AI spend cap reached ($30.00 / $25.00).".into()),
        };
        let mut settings = SpendBreakerSettings {
            config: crate::insights::spend::SpendBreakerConfig::default(),
            problem: None,
        };
        let refused = spend_refusal(&settings, || Ok(status(true))).expect("refused");
        assert!(refused.contains("cap reached"), "{refused}");
        assert!(spend_refusal(&settings, || Ok(status(false))).is_none());
        assert!(spend_refusal(&settings, || Err("locked".into())).is_some());
        settings.config.enabled = false;
        assert!(spend_refusal(&settings, || panic!("not asked")).is_none());
    }

    #[test]
    fn a_review_that_was_asked_for_needs_no_setting_but_does_need_its_model_confirmed() {
        with_settings(|_| {
            let fixture = fixture("work\n");
            let (route, calls) = cloud("m", || {});
            let ask = |confirmed: Option<&str>| {
                let job = Job {
                    run_id: "attempt".into(),
                    origin: Origin::Asked {
                        confirmed_model: confirmed.map(str::to_string),
                        base_url: None,
                        model: None,
                    },
                };
                fixture.state.0.ai_reviews.push(job).unwrap();
                assert_eq!(fixture.view().status, Some(AttemptAiReviewStatus::Queued));
                drain(&fixture.state, &|_, _| Ok((route.clone(), None)));
                fixture.view().status
            };
            assert_eq!(ask(None), Some(AttemptAiReviewStatus::Failed));
            assert!(calls.lock().unwrap().is_empty());
            assert_eq!(ask(Some("m")), Some(AttemptAiReviewStatus::Done));
        });
    }

    #[test]
    fn one_thread_takes_jobs_and_one_run_waits_once_behind_a_bounded_queue() {
        let queue = Queue::default();
        let job = |n: usize| Job {
            run_id: format!("run-{n}"),
            origin: Origin::Ended,
        };
        assert!(queue.push(job(0)).unwrap(), "the first starts the thread");
        assert!(!queue.push(job(0)).unwrap());
        for n in 1..MAX_WAITING {
            assert!(!queue.push(job(n)).unwrap());
        }
        assert!(queue.push(job(MAX_WAITING)).is_err());
        for n in 0..MAX_WAITING {
            assert_eq!(queue.next(false).unwrap().run_id, format!("run-{n}"));
        }
        assert!(queue.next(false).is_none());
        assert!(queue.push(job(1)).unwrap(), "idle again");
        assert!(queue.next(true).is_none(), "nothing starts after shutdown");
    }

    #[test]
    fn only_the_most_recent_runs_are_kept() {
        let queue = Queue::default();
        for n in 0..MAX_KEPT + 3 {
            queue.keep(Kept {
                run_id: format!("run-{n}"),
                status: AttemptAiReviewStatus::Done,
                base_oid: String::new(),
                head_oid: String::new(),
                review: None,
                error: None,
            });
        }
        assert!(queue.kept("run-2").is_none());
        assert!(queue.kept("run-3").is_some());
    }

    #[test]
    fn turning_it_on_needs_a_confirmed_model_and_a_named_destination() {
        let (route, _) = cloud("m", || {});
        assert!(confirmed_route(&route, None).is_err());
        assert_eq!(confirmed_route(&route, Some("m")).unwrap().model, "m");
        assert!(confirmed_route(&Route::Local(None), None).is_err());
    }
}
