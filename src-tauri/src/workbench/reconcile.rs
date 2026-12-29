// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Releasing run slots whose owner can no longer report.
//!
//! A run holds its checkout while it is `starting`, `running` or `unresolved`,
//! and only its recorded owner may `finish` it. An owner that crashed, was
//! force-quit or lost its receipt write never does, so before this module the
//! checkout stayed busy forever ("this repository already has a prepared,
//! active or unresolved run") and the only way out was editing the database.
//!
//! The store will release such an attempt (`runs.reconcile`) but cannot prove
//! anything stopped. This host gathers that proof, and the rule is one-sided:
//! a slot is released only on a definite *gone*.
//!
//! - A run that recorded its process is released when that process — matched
//!   by its creation identity, not just its PID — no longer exists. Alive keeps
//!   it ("still running as pid N"); a probe that could not run keeps it too.
//! - A run that never recorded a process is released only when the GitPulse
//!   process that launched it is gone, or is this process and has already
//!   written its final `unresolved`.
//! - A managed attempt with no process is judged by what Manvi itself
//!   guarantees, whichever Manvi claimed it: Manvi stops the provider before
//!   it records an unactivated attempt `unresolved`, and gives up on any
//!   attempt not activated within five minutes of its claim. So `unresolved`
//!   releases, and so does `starting` once [`MANAGED_ACTIVATION_GRACE_SECS`]
//!   have passed. Before that, an owner naming its Manvi
//!   (`manvi-{pid}-{nanos}-{token}`, since Manvi 18fc2c6) releases as soon as
//!   that Manvi is provably gone; an older, opaque owner waits out the grace.
//! - A run whose PTY session this process still holds is never touched — its
//!   observer may be about to record the real exit code, which is better
//!   evidence than anything a reconciler has.
//! - A run that never recorded a process may still run in the terminal host of
//!   an earlier version. Those hosts are asked again: one that lists the run
//!   keeps it. When one cannot be asked, only a person can release the run, once
//!   told that ([`Verdict::Unknown`]).

use super::process_birth::{self, Liveness};
use super::{query, WorkbenchError, WorkbenchState};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// The states the store counts as holding a checkout, apart from `prepared`
/// (which expires on its own and is ended with `cancel`).
pub(super) const HELD: [&str; 3] = ["starting", "running", "unresolved"];
/// How long after its claim a managed attempt that recorded no process could
/// still become active.
///
/// Manvi abandons a preparation not activated within five minutes, closing
/// the provider before it writes `unresolved` (`serve/managed.go`, since that
/// file's first commit), and the write itself is bounded at five seconds.
/// Twice that, so a slow host or a clock step never releases an attempt its
/// Manvi is still about to give up on. A run that is still `starting` past it
/// was left by a Manvi that died, or whose final write failed after it had
/// already stopped the provider.
pub(crate) const MANAGED_ACTIVATION_GRACE_SECS: u64 = 10 * 60;
/// Bounds one sweep: three states, at most this many pages of 200 each.
const MAX_PAGES: usize = 8;
const PAGE: u64 = 200;

/// What reconciliation decided about one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The evidence shows nothing is running; release with this reason.
    Release(String),
    /// Something may still be running or reporting; keep the slot.
    Keep(String),
    /// Kept only because an earlier version's terminal host could not be asked;
    /// a person who was told so may release it.
    Unknown(String),
}

/// `native-{pid}-{nanos}-{seq}`: the owner a terminal launch records.
fn native_owner(owner: &str) -> Option<(u32, u128)> {
    let mut parts = owner.strip_prefix("native-")?.split('-');
    let pid = parts.next()?.parse::<u32>().ok().filter(|p| *p > 0)?;
    let stamp = parts.next()?.parse::<u128>().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    parts.next().is_none().then_some((pid, stamp))
}

/// `manvi-{pid}-{nanos}-{token}`: the owner a managed claim records — the
/// Manvi process that claimed and when. The token is the random part that
/// keeps owners unique; only its shape is checked.
fn manvi_owner(owner: &str) -> Option<(u32, u128)> {
    crate::harness::hosted::manvi_owner(owner)
}

/// [`judge_at`] against the clock now.
pub(crate) fn judge(
    run: &Value,
    tracked_here: Option<bool>,
    child: impl Fn(u32, &str) -> Liveness,
    owner_since: impl Fn(u32, u128) -> Liveness,
) -> Verdict {
    judge_at(run, tracked_here, child, owner_since, now_secs())
}

/// The pure decision, with every observation injected — the clock included,
/// as the store's seconds — so it can be driven through each branch without
/// real processes or waiting.
pub(crate) fn judge_at(
    run: &Value,
    tracked_here: Option<bool>,
    child: impl Fn(u32, &str) -> Liveness,
    owner_since: impl Fn(u32, u128) -> Liveness,
    now_secs: u64,
) -> Verdict {
    let state = run["state"].as_str().unwrap_or("");
    if !HELD.contains(&state) {
        return Verdict::Keep(format!("A {state} attempt does not hold its checkout."));
    }
    match tracked_here {
        Some(true) => {
            return Verdict::Keep(
                "This Waylode window still holds the agent's terminal; its own exit record comes first."
                    .into(),
            )
        }
        Some(false) => {}
        None => {
            // Without the terminal registry, a run this very process owns
            // cannot be told apart from one it has finished observing.
            if let Some((pid, _)) = run["owner_id"].as_str().and_then(native_owner) {
                if pid == std::process::id() {
                    return Verdict::Keep(
                        "This Waylode launched it and could not check its terminal registry."
                            .into(),
                    );
                }
            }
        }
    }
    if let (Some(pid), Some(birth)) = (
        run["process_id"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok()),
        run["process_start"].as_str(),
    ) {
        return match child(pid, birth) {
            Liveness::Gone => Verdict::Release(format!(
                "agent process {pid} is no longer running; how it ended was not observed"
            )),
            Liveness::Alive => Verdict::Keep(format!(
                "The agent process is still running as pid {pid}. Stop it to release this checkout."
            )),
            Liveness::Unknown(reason) => Verdict::Keep(format!(
                "Could not check whether agent process {pid} is still running: {reason}"
            )),
        };
    }
    if run["kind"] == "managed" {
        // No process was recorded, so this attempt was never activated: the
        // store records one with the activation. What Manvi does with an
        // unactivated attempt is the evidence, whichever build claimed it.
        if state == "unresolved" {
            return Verdict::Release(
                "Manvi recorded it unresolved before any agent process was recorded; it stops the provider before writing that"
                    .into(),
            );
        }
        if let Some(claimed) = run["claimed_at"].as_u64() {
            let waited = now_secs.saturating_sub(claimed);
            if state == "starting" && waited >= MANAGED_ACTIVATION_GRACE_SECS {
                return Verdict::Release(format!(
                    "it was claimed {} minutes ago and never activated; Manvi stops the provider of any attempt not activated within five minutes",
                    waited / 60
                ));
            }
        }
        if manvi_owner(run["owner_id"].as_str().unwrap_or("")).is_none() {
            return Verdict::Keep(format!(
                "An older Manvi claimed it and its process cannot be identified; {}",
                abandonment(run)
            ));
        }
    }
    if let Some((manvi, stamp)) = run["owner_id"].as_str().and_then(manvi_owner) {
        // Before activation a managed attempt has no provider pid; Manvi alone
        // knows its provider, and its jobs live only in its memory. So the
        // Manvi process is the evidence: gone means the attempt cannot
        // finish, and its provider lost the pipe it was driven over.
        return match owner_since(manvi, stamp) {
            Liveness::Gone => Verdict::Release(format!(
                "the Manvi process {manvi} that ran it has exited, and no agent process was recorded; a provider exits when the Manvi driving it does"
            )),
            Liveness::Alive => Verdict::Keep(format!(
                "Manvi (pid {manvi}) is still running this attempt; {}",
                abandonment(run)
            )),
            Liveness::Unknown(reason) => Verdict::Keep(format!(
                "Could not check whether the Manvi process {manvi} running it is still alive: {reason}"
            )),
        };
    }
    let Some((owner, stamp)) = run["owner_id"].as_str().and_then(native_owner) else {
        return Verdict::Keep(
            "No agent process was recorded, and the host that launched it is not a Waylode terminal, so nothing here can prove it ended."
                .into(),
        );
    };
    match owner_since(owner, stamp) {
        Liveness::Gone => Verdict::Release(format!(
            "the Waylode process {owner} that launched it has exited, and no agent process was recorded; anything it started lost its terminal with it"
        )),
        Liveness::Alive if owner == std::process::id() && state == "unresolved" => {
            Verdict::Release(
                "this Waylode recorded the launch as unresolved after stopping the agent, and no agent process was recorded"
                    .into(),
            )
        }
        Liveness::Alive if owner == std::process::id() => {
            Verdict::Keep("This launch is still starting.".into())
        }
        Liveness::Alive => Verdict::Keep(format!(
            "Another running Waylode (pid {owner}) launched it and still owns its outcome."
        )),
        Liveness::Unknown(reason) => Verdict::Keep(format!(
            "Could not check whether the Waylode process {owner} that launched it is still running: {reason}"
        )),
    }
}

/// When an unactivated managed attempt that is kept for now will be released
/// — promised only where the grace rule in [`judge_at`] can actually fire.
fn abandonment(run: &Value) -> String {
    if run["kind"] == "managed" && run["claimed_at"].as_u64().is_some() {
        format!(
            "if it is never activated, it is released {} minutes after its claim.",
            MANAGED_ACTIVATION_GRACE_SECS / 60
        )
    } else {
        "it records no claim time, so nothing here can tell when it was abandoned.".into()
    }
}

/// The profile worker if one is live. Never builds one: telling a worker that
/// a run ended is no reason to start a Manvi.
fn live_worker(state: &WorkbenchState) -> Option<Arc<crate::harness::sidecar::ProfileConnection>> {
    crate::supervisor::lock_or_recover(&state.0.worker)
        .as_ref()
        .map(|(_, worker)| Arc::clone(worker))
}

/// A managed run the store no longer counts as live (ended, or released here)
/// stops counting as hosted by the worker's Manvi. Only a `managed.stop` the
/// child answered used to say so, which a run that ends on its own never gets,
/// and a child that "hosts" a run that is over is never replaced when it wedges.
fn note_ended(state: &WorkbenchState, run: &Value) {
    if run["state"].as_str().is_some_and(is_terminal) {
        super::terminal_launch::release_declared_lane_claim(run);
    }
    let Some(id) = run["id"].as_str().filter(|_| run["kind"] == "managed") else {
        return;
    };
    if run["state"].as_str().is_some_and(is_terminal) {
        if let Some(worker) = live_worker(state) {
            worker.runs_ended(&[id.to_owned()]);
        }
    }
}

/// The states no lifecycle method leaves (`vendored/dc-store/src/workbench/runs.rs`
/// `TERMINAL`). Named, not inferred from "not held": a state this build does
/// not know is not proof a run is over.
const TERMINAL: [&str; 3] = ["exited", "failed", "cancelled"];

fn is_terminal(state: &str) -> bool {
    TERMINAL.contains(&state)
}

/// How many hosted runs one pass reads. A child hosts a handful; past this the
/// rest wait for the next pass and the log says so.
const MAX_HOSTED_READS: usize = 256;

/// Tells `worker` which of the `hosted` runs `read` shows are over: terminal,
/// or unknown to the store. A run that is live, or whose read failed for any
/// other reason, stays hosted; failures are logged, never skipped quietly.
fn forget_ended_hosted(
    worker: &crate::harness::sidecar::ProfileConnection,
    hosted: Vec<String>,
    read: impl Fn(&str) -> Result<Value, WorkbenchError>,
) {
    if hosted.len() > MAX_HOSTED_READS {
        log::warn!(target: "workbench", "{} runs are hosted; only the first {MAX_HOSTED_READS} were checked this pass", hosted.len());
    }
    let mut ended = Vec::new();
    for id in hosted.iter().take(MAX_HOSTED_READS) {
        match read(id) {
            Ok(saved) => match saved["item"]["state"].as_str() {
                Some(state) if is_terminal(state) => ended.push(id.clone()),
                Some(state) if state == "prepared" || HELD.contains(&state) => {}
                Some(state) => {
                    log::warn!(target: "workbench", "run {id} is in state {state:?}, which this build does not know; it stays counted as hosted");
                }
                None => {
                    log::warn!(target: "workbench", "run {id} has no readable state; it stays counted as hosted");
                }
            },
            Err(error) if error.code == "not_found" => ended.push(id.clone()),
            Err(error) => {
                log::warn!(target: "workbench", "could not read hosted run {id}: {}: {}; it stays counted as hosted", error.code, error.message);
            }
        }
    }
    worker.runs_ended(&ended);
}

/// Has `worker` tell this host when a replaced child took runs with it, and
/// answers with one reconcile pass on a thread of its own: the runs are over
/// the moment their Manvi is, and should be recorded then, not at the next
/// capacity refusal. Passes started by a burst of losses coalesce.
pub(super) fn watch_lost_runs(
    state: &WorkbenchState,
    worker: &crate::harness::sidecar::ProfileConnection,
) {
    watch_lost_runs_with(state, worker, Arc::new(|state| sweep(state).map(|_| ())));
}

/// One reconcile pass over the store, as the lost-runs watcher runs it.
type LostRunsPass = Arc<dyn Fn(&WorkbenchState) -> Result<(), WorkbenchError> + Send + Sync>;

/// [`watch_lost_runs`] with the pass given, so a test can make one panic.
fn watch_lost_runs_with(
    state: &WorkbenchState,
    worker: &crate::harness::sidecar::ProfileConnection,
    pass: LostRunsPass,
) {
    let inner = Arc::downgrade(&state.0);
    // `running`: a pass is in flight. `again`: a loss came in while it was, so
    // it runs once more when it ends. At most one pass at a time.
    let running = Arc::new(AtomicBool::new(false));
    let again = Arc::new(AtomicBool::new(false));
    worker.on_runs_lost(Arc::new(move |runs| {
        log::warn!(target: "workbench", "the agent runtime was replaced; run(s) it may have hosted: {}", runs.join(", "));
        again.store(true, Ordering::Release);
        if running.swap(true, Ordering::AcqRel) {
            return;
        }
        let (inner, running_flag, again_flag, pass) =
            (inner.clone(), running.clone(), again.clone(), pass.clone());
        let started = crate::supervisor::spawn_one_of_many(
            "workbench-lost-runs",
            "lost run reconciliation",
            move || loop {
                again_flag.store(false, Ordering::Release);
                if let Some(inner) = inner.upgrade() {
                    // A panic in a pass must not leave `running` set: every
                    // later loss would then see a pass in flight and return.
                    let state = WorkbenchState(inner);
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pass(&state))) {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            log::warn!(target: "workbench", "reconciling runs lost with their Manvi failed: {}: {}", error.code, error.message);
                        }
                        Err(_) => {
                            log::error!(target: "workbench", "reconciling runs lost with their Manvi panicked");
                        }
                    }
                }
                running_flag.store(false, Ordering::Release);
                // A loss that arrived after the pass read the store asks for
                // another; take the right to run it unless a new thread has.
                if !again_flag.load(Ordering::Acquire) || running_flag.swap(true, Ordering::AcqRel)
                {
                    break;
                }
            },
        );
        if let Err(error) = started {
            running.store(false, Ordering::Release);
            log::warn!(target: "workbench", "could not start reconciling runs lost with their Manvi: {error}");
        }
    }));
}

/// One identity per reconciling write, never equal to any launch owner.
fn reconciler() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("reconciler-{}-{nanos}", std::process::id())
}

fn observe(
    state: &WorkbenchState,
    run: &Value,
    views: &HostedViews,
    acknowledged: bool,
) -> Verdict {
    let tracked = state
        .terminals()
        .map(|terminals| crate::terminal::tracks_run(terminals, run["id"].as_str().unwrap_or("")));
    let verdict = judge(
        run,
        tracked,
        process_birth::probe,
        process_birth::running_since,
    );
    // Only a managed run that still holds its checkout has a hosted Manvi to
    // ask; and asked after the run was read, so a launch that began since
    // cannot be missing from the answer.
    let verdict =
        if run["kind"] == "managed" && run["state"].as_str().is_some_and(|s| HELD.contains(&s)) {
            apply_hosted(verdict, run, views.get(|| hosted_view(state)))
        } else {
            verdict
        };
    let verdict = confirm_vacated(verdict, run, crate::terminal::foreground::working_in);
    match state.terminals() {
        Some(terminals) => confirm_no_earlier_host(verdict, run, acknowledged, || {
            views
                .earlier
                .get_or_init(|| crate::terminal::earlier_runs(terminals))
        }),
        None => verdict,
    }
}

/// A release, kept only once no terminal host of an earlier version has the run.
///
/// A recorded process is the better evidence and has decided already. Without
/// one, [`judge_at`] releases because the Waylode that launched the run is gone,
/// and its terminal with it; but an earlier version's host keeps terminals after
/// its app exits.
fn confirm_no_earlier_host<'a>(
    verdict: Verdict,
    run: &Value,
    acknowledged: bool,
    earlier: impl FnOnce() -> &'a crate::terminal::EarlierRuns,
) -> Verdict {
    let from_earlier_app =
        run["owner_id"]
            .as_str()
            .and_then(native_owner)
            .is_some_and(|(pid, since)| {
                pid != std::process::id()
                    || process_birth::running_since(pid, since) == Liveness::Gone
            });
    if !matches!(verdict, Verdict::Release(_)) || !run["process_id"].is_null() || !from_earlier_app
    {
        return verdict;
    }
    let earlier = earlier();
    if earlier.listed.contains(run["id"].as_str().unwrap_or("")) {
        return Verdict::Keep(
            "The terminal host of an earlier Waylode version still has this run's terminal. Stop it in Sessions to release this checkout."
                .into(),
        );
    }
    if !earlier.unknown {
        return verdict;
    }
    if acknowledged {
        return Verdict::Release(
            "released on request, without knowing whether the terminal host of an earlier Waylode version still runs its agent"
                .into(),
        );
    }
    Verdict::Unknown(
        "Waylode could not ask every terminal host of an earlier version what it runs, so it is not known whether this run's agent has stopped."
            .into(),
    )
}

/// What others say about their runs, each asked at most once per pass: the hosted
/// Manvi, and the terminal hosts of earlier versions.
///
/// Asking connects and, when another client controls the server, waits for it
/// (see `connect_as_controller`) with the profile slot held; asking once per
/// held run would repeat that wait N times with every workbench call queued
/// behind it. One pass is one question: the runs it judges were all read before
/// the first answer, so a run the server was not yet holding cannot be among
/// them.
#[derive(Default)]
pub(super) struct HostedViews {
    manvi: std::cell::OnceCell<crate::harness::hosted::View>,
    earlier: std::cell::OnceCell<crate::terminal::EarlierRuns>,
}

impl HostedViews {
    fn get(
        &self,
        ask: impl FnOnce() -> crate::harness::hosted::View,
    ) -> &crate::harness::hosted::View {
        self.manvi.get_or_init(ask)
    }
}

/// What the hosted Manvi, if there is one, says about its runs. Asking connects
/// to a server that is already running and adopts it — the profile worker is
/// then connected to it, so a launch of the app finds its runs controllable
/// again — and never starts one. Only the app's own profile has one.
fn hosted_view(state: &WorkbenchState) -> crate::harness::hosted::View {
    use crate::harness::hosted::{HostPlan, View};
    if state.0.path.is_some() || HostPlan::from_settings().is_none() {
        return View::NotHosting;
    }
    match state.current_worker() {
        Ok(worker) => worker.hosted_view(),
        Err(error) => View::Unknown(error.message),
    }
}

/// A verdict, corrected by what the hosted Manvi says about the run.
///
/// Plain liveness of the Manvi process cannot tell a run it still holds from
/// one it has dropped: a hosted server lives on while its runs come and go, so
/// "the Manvi that ran it is alive" proves nothing about this run. When the
/// server that stamped the run answers, its job list does:
///
/// - it holds the run: the run is adopted, whatever else looked gone;
/// - it is running, listed every job it has, and does not list this one, and
///   no agent process was ever recorded for it: the run is over without a
///   report, and is released.
///
/// Anything else — no server, a server of another owner, one that could not be
/// read, a job list that may have been cut — leaves the verdict as it was.
pub(crate) fn apply_hosted(
    verdict: Verdict,
    run: &Value,
    view: &crate::harness::hosted::View,
) -> Verdict {
    use crate::harness::hosted::View;
    let View::Live {
        pid,
        jobs,
        complete,
    } = view
    else {
        return verdict;
    };
    let Some((owner_pid, _)) = run["owner_id"].as_str().and_then(manvi_owner) else {
        return verdict;
    };
    if owner_pid != *pid {
        return verdict;
    }
    let id = run["id"].as_str().unwrap_or_default();
    if let Some((_, phase)) = jobs.iter().find(|(job, _)| job == id) {
        return Verdict::Keep(format!(
            "Adopted: the hosted Manvi (pid {pid}) still holds this run ({phase})."
        ));
    }
    if *complete && run["process_id"].is_null() {
        if let Verdict::Keep(_) = verdict {
            return Verdict::Release(format!(
                "the hosted Manvi (pid {pid}) is running and no longer holds this run, and no agent process was recorded for it"
            ));
        }
    }
    verdict
}

/// A release, kept only once the attempt's own worktree is empty of processes.
///
/// [`judge_at`] proves the *recorded* process gone, or the host that launched
/// it. Neither is proof about what that process started: a descendant that
/// left its session (`setsid`, a double fork, `nohup`) survives the hangup
/// the release reasons lean on, and an uncertain start — a crash between the
/// fork and the receipt naming the child — records no process at all. Either
/// way the agent can still be writing when the next attempt is admitted. What
/// such a process keeps is the directory it was started in, so a release
/// stands only when no process is working inside the attempt's worktree.
///
/// Applied to attempt worktrees (`.gitpulse/worktrees/…`) only. Those are the
/// agent's own, so anything working in one is the agent's or someone who chose
/// to stand in it — keeping the slot is right either way. A run in the
/// person's own checkout is not scanned: their shells and editors live there,
/// and cannot be told apart from an escaped agent by directory alone.
pub(crate) fn confirm_vacated(
    verdict: Verdict,
    run: &Value,
    working_in: impl Fn(&std::path::Path) -> Result<Vec<i32>, String>,
) -> Verdict {
    let Verdict::Release(why) = verdict else {
        return verdict;
    };
    let Some(cwd) = run["cwd"].as_str().map(std::path::Path::new) else {
        return Verdict::Release(why);
    };
    let lane: Vec<&str> = crate::engine::worktree::GITPULSE_LANE_DIR
        .split('/')
        .collect();
    let names: Vec<&std::ffi::OsStr> = cwd.components().map(|c| c.as_os_str()).collect();
    let in_lane = names.windows(lane.len()).any(|window| {
        window
            .iter()
            .zip(&lane)
            .all(|(have, want)| *have == std::ffi::OsStr::new(want))
    });
    if !in_lane {
        return Verdict::Release(why);
    }
    match working_in(cwd) {
        Ok(pids) if pids.is_empty() => Verdict::Release(why),
        Ok(pids) => Verdict::Keep(format!(
            "{why}, but process{} {} still working in this attempt's worktree. Stop {} to release it.",
            if pids.len() == 1 { " is" } else { "es are" },
            pids.iter().take(8).map(i32::to_string).collect::<Vec<_>>().join(", "),
            if pids.len() == 1 { "it" } else { "them" },
        )),
        Err(reason) => Verdict::Keep(format!(
            "{why}, but whether anything is still working in this attempt's worktree could not be checked: {reason}"
        )),
    }
}

/// Judges one run and, when the evidence allows, releases it.
///
/// A revision conflict means someone — most likely the owner — wrote in the
/// meantime; the run is read and judged once more rather than overwritten.
fn settle(
    state: &WorkbenchState,
    id: &str,
    views: &HostedViews,
    acknowledged: bool,
) -> Result<(Verdict, Value), WorkbenchError> {
    for _ in 0..2 {
        let run = state
            .with_store(|store| query(store, "runs.get", &json!({"id":id}).to_string()))?["item"]
            .clone();
        // A run the store already records as over: the hosting Manvi's job for
        // it is over too, whatever it did or did not answer.
        note_ended(state, &run);
        let verdict = observe(state, &run, views, acknowledged);
        let Verdict::Release(reason) = &verdict else {
            return Ok((verdict, run));
        };
        let input = json!({
            "id": id,
            "request_id": reconciler(),
            "expected_revision": run["revision"],
            "owner_id": reconciler(),
            "prior_owner_id": run["owner_id"],
            "reason": reason,
        });
        match state.with_store(|store| query(store, "runs.reconcile", &input.to_string())) {
            Ok(saved) => {
                note_ended(state, &saved["item"]);
                return Ok((verdict, saved["item"].clone()));
            }
            Err(error) if error.code == "revision_conflict" => continue,
            Err(error) => return Err(error),
        }
    }
    Err(WorkbenchError::new(
        "revision_conflict",
        "The attempt kept changing while it was being checked. Try again.",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    id: String,
    /// The person was told what is not known ([`Verdict::Unknown`]) and releases
    /// the run regardless. No agent reaches this method.
    #[serde(default)]
    acknowledge_uncertain: bool,
}

/// `runs.release`: the explicit action on one stuck run.
pub(super) fn release(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "A release request exceeds 1 KiB.",
        ));
    }
    let request: Release = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !super::is_record_id(&request.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved attempt.",
        ));
    }
    // A receipt its own observer could not store is better evidence than
    // anything judged here, so it goes in first.
    super::receipts::replay(state, Some(&request.id));
    let (verdict, item) = settle(
        state,
        &request.id,
        &HostedViews::default(),
        request.acknowledge_uncertain,
    )?;
    Ok(match verdict {
        Verdict::Release(_) => {
            json!({"ok":true,"released":true,"reason":item["reason"],"item":item})
        }
        Verdict::Keep(reason) => json!({"ok":true,"released":false,"reason":reason,"item":item}),
        Verdict::Unknown(reason) => {
            json!({"ok":true,"released":false,"uncertain":true,"reason":reason,"item":item})
        }
    })
}

/// Removes the task brief directories a crashed GitPulse left in the temp
/// root, judged by the same writer-liveness evidence a native owner is.
///
/// Separate from [`sweep`] because it needs no task store: a profile that was
/// never created can still have briefs on disk from a launch that crashed
/// before anything else was saved.
pub(super) fn sweep_briefs() -> usize {
    let removed = super::terminal_command::remove_abandoned_briefs(
        &std::env::temp_dir(),
        process_birth::running_since,
    );
    if removed > 0 {
        log::info!(target: "workbench", "removed {removed} task brief(s) left behind by an earlier session");
    }
    removed
}

/// Every held run, judged; the ones the evidence allows are released.
///
/// Returns how many were released. Bounded by `MAX_PAGES` per state, and a
/// failure on one run never stops the others.
/// Walks the runs in `run_state`, at most `MAX_PAGES` pages of `PAGE`,
/// newest first when `newest`. `visit` returns false to stop early. Returns
/// whether every run in the state was seen — false when the walk stopped at
/// the page cap, which a caller must not read as "there are no more".
pub(super) fn walk(
    state: &WorkbenchState,
    run_state: &str,
    newest: bool,
    visit: impl FnMut(&Value) -> bool,
) -> Result<bool, WorkbenchError> {
    walk_pages(state, Some(run_state), newest, MAX_PAGES, visit)
}

/// [`walk`] with the page cap as a parameter, so a test can exercise the
/// capped path without recording thousands of runs.
fn walk_pages(
    state: &WorkbenchState,
    run_state: Option<&str>,
    newest: bool,
    max_pages: usize,
    mut visit: impl FnMut(&Value) -> bool,
) -> Result<bool, WorkbenchError> {
    let mut cursor: Option<String> = None;
    for _ in 0..max_pages {
        let mut input = json!({"limit": PAGE, "newest": newest});
        if let Some(run_state) = run_state {
            input["state"] = json!(run_state);
        }
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = state.with_store(|store| query(store, "runs.list", &input.to_string()))?;
        for run in page["items"].as_array().into_iter().flatten() {
            if !visit(run) {
                return Ok(true);
            }
        }
        match page["next_cursor"].as_str() {
            Some(next) if page["has_more"] == true => cursor = Some(next.to_owned()),
            _ => return Ok(true),
        }
    }
    Ok(false)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// How many attempts the store counts against the live-run limit: held runs,
/// and preparations not yet expired. Read-only. It can only undercount (a
/// preparation past the page cap is not seen), so a caller may refuse early
/// on it but never admit in the store's place: the store's own count is the
/// one that decides.
pub(super) fn live_count(state: &WorkbenchState) -> Result<u64, WorkbenchError> {
    let mut live = 0;
    for held in HELD {
        let page = state.with_store(|store| {
            query(
                store,
                "runs.list",
                &json!({"state": held, "limit": 1}).to_string(),
            )
        })?;
        live += page["total"].as_u64().unwrap_or(0);
    }
    // A preparation expires a fixed time after it is made, so newest first,
    // the first expired one means every older one has expired too.
    let now = now_secs();
    walk(state, "prepared", true, |run| {
        let open = run["expires_at"].as_u64().is_some_and(|at| at > now);
        live += u64::from(open);
        open
    })?;
    Ok(live)
}

/// The preparation, not yet expired, that would start an agent in `target` or
/// inside it. As in [`working_in`], a listing cut short is an error.
pub(super) fn prepared_in(
    state: &WorkbenchState,
    target: &std::path::Path,
) -> Result<Option<Value>, WorkbenchError> {
    let now = now_secs();
    let mut found = None;
    let complete = walk(state, "prepared", true, |run| {
        // Newest first: every one after the first expired one has expired too.
        if run["expires_at"].as_u64().is_some_and(|at| at <= now) {
            return false;
        }
        if run["cwd"]
            .as_str()
            .is_some_and(|cwd| std::path::Path::new(cwd).starts_with(target))
        {
            found = Some(run.clone());
        }
        found.is_none()
    })?;
    if complete {
        Ok(found)
    } else {
        Err(WorkbenchError::new(
            "too_many_runs",
            format!(
                "more than {} prepared runs are recorded",
                MAX_PAGES as u64 * PAGE
            ),
        ))
    }
}

/// Gives back the worktrees of preparations that expired without ever being
/// claimed (see `agent_worktree::reclaim`). The run rows are left as they
/// are: an expired preparation already holds nothing, and the store keeps
/// its history. Returns how many worktrees were removed; one that cannot be
/// removed is logged with the reason and tried again next time. A person finds
/// it, and a hook that did not run, in the repository's activity.
pub(super) fn reclaim_expired(state: &WorkbenchState) -> usize {
    let now = now_secs();
    let mut expired = Vec::new();
    let walked = walk(state, "prepared", true, |run| {
        if run["expires_at"].as_u64().is_some_and(|at| at <= now) {
            expired.push(run.clone());
        }
        true
    });
    if let Err(error) = walked {
        log::warn!(target: "workbench", "expired preparations could not be listed: {}: {}", error.code, error.message);
    }
    let mut removed = 0;
    for run in expired {
        let id = run["id"].as_str().unwrap_or_default();
        // A retry of this very attempt may be rebuilding its tree right now.
        let Ok(_place) = state.0.preparations.try_enter(id) else {
            continue;
        };
        let open_files = |path: &std::path::Path| state.open_files(path);
        if let Some(outcome) = super::agent_worktree::reclaim(
            &run,
            super::agent_worktree::Reclaim::Unattended,
            &open_files,
        ) {
            log::info!(target: "workbench", "expired attempt {id}: {}", outcome.describe());
            outcome.tell_unwatched(&run);
            removed += usize::from(outcome.removed());
        }
    }
    removed
}

/// The held run whose checkout is `target` or inside it and which the
/// evidence says may still be working, with that evidence. A run that
/// reconciliation would release (its owner and process provably gone) does
/// not count. Every held run must be seen: a listing cut short is an error,
/// because "not found in what was read" is not "not there".
pub(super) fn working_in(
    state: &WorkbenchState,
    target: &std::path::Path,
) -> Result<Option<(Value, String)>, WorkbenchError> {
    let mut inside = Vec::new();
    for held in HELD {
        let complete = walk(state, held, false, |run| {
            if run["cwd"]
                .as_str()
                .is_some_and(|cwd| std::path::Path::new(cwd).starts_with(target))
            {
                inside.push(run.clone());
            }
            true
        })?;
        if !complete {
            return Err(WorkbenchError::new(
                "too_many_runs",
                format!(
                    "more than {} {held} runs are recorded",
                    MAX_PAGES as u64 * PAGE
                ),
            ));
        }
    }
    let views = HostedViews::default();
    Ok(inside
        .into_iter()
        .find_map(|run| match observe(state, &run, &views, false) {
            Verdict::Keep(why) | Verdict::Unknown(why) => Some((run, why)),
            Verdict::Release(_) => None,
        }))
}

/// The task attempts recorded in one worktree, whatever became of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AttemptsIn {
    None,
    /// The worktree was made for an attempt at the task of this title, whose
    /// card derives the folder from its own name (`agent_worktree::made_for`).
    MadeFor(String),
    /// So many attempts ran in a worktree that was there before them.
    Ran(usize),
}

/// [`AttemptsIn`] for the worktree at `target`, a canonical path. As in
/// [`working_in`], a listing cut short is an error.
pub(super) fn attempts_in(
    state: &WorkbenchState,
    target: &std::path::Path,
) -> Result<AttemptsIn, WorkbenchError> {
    let (mut ran, mut made_for) = (0, None);
    let complete = walk_pages(state, None, true, MAX_PAGES, |run| {
        if run["cwd"]
            .as_str()
            .is_some_and(|cwd| std::path::Path::new(cwd).starts_with(target))
        {
            ran += 1;
            if super::agent_worktree::is_made_for(run, target) {
                made_for = Some(run["task_title"].as_str().unwrap_or_default().to_owned());
            }
        }
        made_for.is_none()
    })?;
    match (made_for, complete, ran) {
        (Some(title), _, _) => Ok(AttemptsIn::MadeFor(title)),
        (None, false, _) => Err(WorkbenchError::new(
            "too_many_runs",
            format!("more than {} runs are recorded", MAX_PAGES as u64 * PAGE),
        )),
        (None, true, 0) => Ok(AttemptsIn::None),
        (None, true, ran) => Ok(AttemptsIn::Ran(ran)),
    }
}

/// What one reconciliation pass did, and whether it saw every held run.
pub(super) struct Swept {
    pub released: usize,
    /// False when a walk stopped at the page cap: runs past it were not
    /// examined, so `released` is a floor, never a statement that nothing else
    /// is stranded.
    pub complete: bool,
}

impl Swept {
    /// `error` as a refusal the caller may show, saying so when this pass left
    /// held runs unexamined: "nothing could be released" is then a floor, not
    /// a finding.
    pub fn qualify(&self, mut error: WorkbenchError) -> WorkbenchError {
        if !self.complete {
            error.message.push_str(
                " (reconciliation examined only part of the held runs, so more may be releasable)",
            );
        }
        error
    }
}

pub(super) fn sweep(state: &WorkbenchState) -> Result<Swept, WorkbenchError> {
    sweep_pages(state, MAX_PAGES)
}

fn sweep_pages(state: &WorkbenchState, max_pages: usize) -> Result<Swept, WorkbenchError> {
    sweep_pages_with(state, max_pages, || {})
}

/// [`sweep_pages`] with `between` run after the hosted runs are read and before
/// any is judged, so a test can move a run where the old decision, made from a
/// walk, would have lost it.
fn sweep_pages_with(
    state: &WorkbenchState,
    max_pages: usize,
    between: impl FnOnce(),
) -> Result<Swept, WorkbenchError> {
    // Receipts that storage refused when their runs ended are stored first,
    // so a recorded exit code is never overwritten by `outcome_uncertain`.
    super::receipts::replay(state, None);
    // Read before any run is judged, so a run prepared while this pass works
    // is never one it decides about.
    let worker = live_worker(state);
    let hosted_before = worker.as_ref().and_then(|w| w.hosted_runs());
    between();
    // A hosted run the store records as over ended without any `managed.stop`.
    // Each is read and judged on its own state, now: a run that moved from
    // prepared to starting while this pass walked is live, and absence from a
    // walk (that may have been cut, or run before the move) proves nothing.
    if let (Some(worker), Some(hosted)) = (&worker, hosted_before) {
        forget_ended_hosted(worker, hosted, |id| {
            state.with_store(|store| query(store, "runs.get", &json!({"id": id}).to_string()))
        });
    }
    let mut ids = Vec::new();
    let mut complete = true;
    for held in HELD {
        complete &= walk_pages(state, Some(held), false, max_pages, |run| {
            if let Some(id) = run["id"].as_str() {
                ids.push(id.to_owned());
            }
            true
        })?;
    }
    if !complete {
        log::warn!(target: "workbench", "run reconciliation stopped at its page cap; some held runs were not examined");
    }
    let mut released = 0;
    let views = HostedViews::default();
    for id in ids {
        match settle(state, &id, &views, false) {
            Ok((Verdict::Release(_), _)) => released += 1,
            Ok((Verdict::Keep(reason) | Verdict::Unknown(reason), _)) => {
                log::info!(target: "workbench", "run {id} keeps its checkout: {reason}");
            }
            Err(error) => {
                log::warn!(target: "workbench", "run {id} could not be reconciled: {}: {}", error.code, error.message);
            }
        }
    }
    Ok(Swept { released, complete })
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
