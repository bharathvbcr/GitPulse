//! Starts verification for an agent's held `done`, and settles the card when
//! the verdict comes back.
//!
//! An agent's `gitpulse_complete_task(done)` lands in `review` unless Manvi
//! vouched for the work (`verification_gate`). The MCP server that took the
//! claim is a separate process with no sidecar, so it leaves the evidence of
//! the claim in the card's logs (a held block naming the worktree and head it
//! was made at) and this driver, which lives in the app that owns the Manvi
//! sidecar, acts on it from a background thread. Nothing here runs on the
//! agent's MCP response path.
//!
//! The rules, each pinned by a test:
//! - A claim is acted on only while the worktree is still at the head it was
//!   made at. A newer head is a newer claim and has its own held block.
//! - One verification per (task, head): the request id is derived from both,
//!   so Manvi replays rather than starts a second, and this process keeps an
//!   attempt table so it does not even ask twice. At most [`MAX_ACTIVE`]
//!   attempts are in flight; the rest wait for the next sweep.
//! - `passed` moves the card to `done` only if it is still in `review` and
//!   still at the revision the driver last saw. A person's move or edit in
//!   between wins, and the verdict is recorded without moving anything.
//! - `failed` and `degraded` keep the card in review with the verdict
//!   recorded. `degraded` is never a pass.
//! - A sidecar that is down, a start Manvi refuses, or a verdict that never
//!   arrives is recorded as `could_not_run`: its own state, in the logs and
//!   as an evidence row, so it reads as neither a failure nor a pass. The gate
//!   treats it as a hold. It is not retried on its own; Verify on the card is.
//! - What a claim verifies is the `repo_path` the agent passed to
//!   `gitpulse_complete_task`: that checkout, at its HEAD when the claim was
//!   made (the `verification-target` line of the held block). A lane's own
//!   worktree judges the lane's work; the main checkout judges its tip commit.
//!   A claim whose range is empty (base == head) is refused with that said.
//! - A pass whose commit has since landed on the default branch is still a
//!   pass when the claimed worktree has moved on or is gone: [`decide` offers
//!   it to the gate](gate::check), which accepts only a commit that is an
//!   ancestor of the default branch's tip and holds otherwise. A hold is
//!   asked again at most once a minute.
//! - A worktree whose head cannot be read (deleted, moved) is recorded as
//!   `could_not_run` once per claim. The stored record is read before the
//!   head, so neither that record nor a settled verdict is written again.
//! - A head or base that could not be read because git was deferred under
//!   load, or was waiting for a process slot, writes nothing and is asked
//!   again on the next sweep. A `could_not_run` whose cause is that deferral
//!   is asked again once the head can be read. A sidecar that is down stays
//!   terminal.
//! - A host that is shutting down stops the sweep without writing.

use super::intake::{self, HELD_MARKER};
use super::store_probe::FileId;
use super::verification_gate::{
    self as gate, Gate, Memo, Record, EVIDENCE_TYPE, STATE_COULD_NOT_RUN,
};
use super::{query, WorkbenchError, WorkbenchState};
use crate::ipc_error::CommandError;
use dc_store::Store;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// Verifications this driver keeps in flight at once. Each is a critic turn
/// and a verification command in Manvi, so the bound is on cost.
pub(crate) const MAX_ACTIVE: usize = 2;
/// How long a started verification may stay unsettled before it is recorded
/// as one that could not run. Manvi bounds a job at 15 minutes itself.
const WAIT_LIMIT: Duration = Duration::from_secs(20 * 60);
const SWEEP_PERIOD: Duration = Duration::from_secs(3);
const TARGET_PREFIX: &str = "verification-target: ";
/// How long a landed-commit pass the gate held is left alone before the gate
/// is asked again (the lane may be merged later).
const LANDED_RETRY: Duration = Duration::from_secs(60);
/// Review cards read per sweep, in pages of 200.
const MAX_PAGES: usize = 5;

/// The work an agent's claim named: where, and at which commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub worktree: String,
    pub head: String,
}

/// The line the held block carries for [`target_of`]. Empty when the head
/// could not be read: a claim that cannot be tied to a commit is not started.
pub(crate) fn target_line(repo_path: &str) -> String {
    let Ok(local) = intake::resolve(repo_path) else {
        return String::new();
    };
    match gate::current_head(&local.path) {
        Ok(head) => format!(
            "\nThe verification target is the repo_path this claim was made from ({}, at {}); to have a lane's work judged, claim from the lane's own worktree.\n{TARGET_PREFIX}{}",
            local.path,
            head.get(..12).unwrap_or(&head),
            json!({"worktree": local.path, "head": head})
        ),
        Err(_) => String::new(),
    }
}

/// The target of a card's held claim: a card in `review` whose last held block
/// names one.
pub(crate) fn target_of(item: &Value) -> Option<Target> {
    if item["status"] != "review" {
        return None;
    }
    let logs = item["logs"].as_str()?;
    let (_, body) = intake::last_block(logs, HELD_MARKER)?;
    let line = body.lines().find_map(|l| l.strip_prefix(TARGET_PREFIX))?;
    let parsed: Value = serde_json::from_str(line).ok()?;
    let worktree = parsed["worktree"].as_str()?.trim();
    let head = parsed["head"].as_str()?.trim();
    (!worktree.is_empty() && !head.is_empty()).then(|| Target {
        worktree: worktree.into(),
        head: head.into(),
    })
}

/// Everything the driver reads from outside the store: the sidecar, git, the
/// clock and whether the host is going away. Tests supply their own.
pub(crate) trait Backend {
    /// Manvi's `work.verify.task` with validated params.
    fn start(&self, params: Value) -> Result<Value, WorkbenchError>;
    fn head_of(&self, worktree: &str) -> Result<String, CommandError>;
    /// The revision verification diffs against: where `head` left the default
    /// branch, or its first parent when `head` is on that branch.
    fn base_of(&self, worktree: &str, head: &str) -> Result<String, CommandError>;
    fn now(&self) -> Instant;
    fn cancelled(&self) -> bool;
    /// The verdicts this backend's reads share. The host's one, unless a test
    /// gives its backend a memo of its own.
    fn memo(&self) -> &Memo {
        Memo::shared()
    }
}

/// A verification this process started or adopted.
#[derive(Debug, Clone)]
struct Attempt {
    started: Instant,
    /// The card's revision when the attempt was first seen; a card that moved
    /// on from it is a card a person touched.
    baseline: i64,
}

/// What one sweep did to one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Skip,
    Wait,
    Start,
    Promote,
    /// A settled verdict that is not a pass: record it, move nothing.
    Park,
    /// A verification that did not run, with why.
    CouldNotRun(String),
    /// A pass for a card a person touched meanwhile: record it, move nothing.
    PassedButChanged,
}

/// What the driver knows about one held card.
pub(crate) struct Facts<'a> {
    pub revision: i64,
    pub logs: &'a str,
    pub target: &'a Target,
    pub current_head: Result<String, CommandError>,
    pub latest: Result<Option<Record>, String>,
    pub attempt: Option<(Duration, i64)>,
    pub item_id: &'a str,
}

/// The state machine. Pure: every input is in `facts`.
pub(crate) fn decide(facts: &Facts<'_>) -> Step {
    let record = match &facts.latest {
        // A store that cannot be read now is read again on the next sweep.
        Err(_) => return Step::Skip,
        Ok(record) => record
            .as_ref()
            .filter(|r| r.head == facts.target.head && r.item_id == facts.item_id),
    };
    let head = match &facts.current_head {
        Ok(head) => head,
        // The spawn was declined. Nothing was read, so this is not a verdict
        // and the next sweep asks again. Writing `could_not_run` here made a
        // two-second rate-limit into a permanent hold for that commit.
        Err(error) if git_question_unasked(error.message()) => return Step::Skip,
        // Read before the head: a claim whose worktree is gone stays gone, and
        // without this every sweep wrote another `could_not_run` for it. A
        // settled verdict is not written over either.
        // A passed record for the claimed commit does not need the worktree:
        // the gate decides whether that commit has landed.
        Err(_) if landed_candidate(record, facts.logs) => return Step::Promote,
        Err(_)
            if record.is_some_and(|r| r.state == STATE_COULD_NOT_RUN || r.state == "settled") =>
        {
            return Step::Skip
        }
        Err(error) => {
            return Step::CouldNotRun(format!("{HEAD_UNREADABLE}{error}", error = error.message()))
        }
    };
    if *head != facts.target.head {
        // A newer head is a newer claim, but the commit that was judged may
        // have landed on the default branch meanwhile.
        return if landed_candidate(record, facts.logs) {
            Step::Promote
        } else {
            Step::Skip
        };
    }
    let waited = |elapsed: Duration| {
        if elapsed >= WAIT_LIMIT {
            Step::CouldNotRun(format!(
                "no verdict arrived within {} minutes",
                WAIT_LIMIT.as_secs() / 60
            ))
        } else {
            Step::Wait
        }
    };
    match record {
        None => match facts.attempt {
            Some((elapsed, _)) => waited(elapsed),
            None => Step::Start,
        },
        Some(r) if r.state == STATE_COULD_NOT_RUN => {
            // A deferral stored by an older build is the same unasked
            // question. A sidecar that was down, or any other cause, stays
            // terminal: Verify on the card is what retries those.
            if r.degraded.iter().any(|line| stored_question_unasked(line)) {
                match facts.attempt {
                    Some((elapsed, _)) => waited(elapsed),
                    None => Step::Start,
                }
            } else {
                Step::Skip
            }
        }
        Some(r) if r.state != "settled" => {
            waited(facts.attempt.map_or(Duration::ZERO, |(elapsed, _)| elapsed))
        }
        // A verdict already written into the card's history has been acted on
        // (or deliberately not): a card a person left in review after a pass
        // is not moved by a later sweep.
        Some(r) if facts.logs.contains(&recorded_marker(&r.request_id)) => Step::Skip,
        Some(r) if r.outcome == "passed" => match facts.attempt {
            Some((_, baseline)) if baseline != facts.revision => Step::PassedButChanged,
            _ => Step::Promote,
        },
        Some(_) => Step::Park,
    }
}

/// A settled pass, for the claimed commit, that no verdict note has recorded.
fn landed_candidate(record: Option<&Record>, logs: &str) -> bool {
    record.is_some_and(|r| {
        r.state == "settled"
            && r.outcome == "passed"
            && !logs.contains(&recorded_marker(&r.request_id))
    })
}

/// The subsystem name Diagnostics lists while automatic verification is off.
const SUBSYSTEM: &str = "workbench-verification";

/// Diagnostics' reason while the driver is turned off.
const TURNED_OFF: &str =
    "turned off in Settings → Features; automatic task verification sweeps are not running";

/// The driver's memory between sweeps.
#[derive(Default)]
pub(crate) struct Driver {
    attempts: HashMap<(String, String), Attempt>,
    /// Cards whose landed-commit pass the gate held, and when to ask again.
    landed_held: HashMap<(String, String), Instant>,
    /// The last Diagnostics health state reported, so unchanged ticks do not re-log.
    reported: Option<Option<String>>,
}

/// What a sweep did, for the log line and for tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub started: usize,
    pub promoted: usize,
    pub parked: usize,
    pub could_not_run: usize,
}

/// The line a verdict note carries so a later sweep knows it was acted on.
fn recorded_marker(request: &str) -> String {
    format!("verdict recorded for request {request}")
}

fn request_id(item_id: &str, head: &str) -> String {
    format!("auto-{item_id}-{head}")
}

fn held_cards(store: &Store) -> Result<Vec<Value>, WorkbenchError> {
    let mut cards = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut input = json!({"status": "review", "archived": false, "limit": 200});
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = query(store, "items.list", &input.to_string())?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid task page."))?;
        for card in items {
            let id = card["id"].as_str().unwrap_or_default();
            // The list view omits logs; the claim lives there.
            if let Some(full) = intake::get_item(store, id)? {
                cards.push(full);
            }
        }
        match page["next_cursor"].as_str() {
            Some(next) if page["has_more"] == true => cursor = Some(next.into()),
            _ => break,
        }
    }
    Ok(cards)
}

fn repository_identity(store: &Store, item: &Value) -> Result<String, WorkbenchError> {
    let id = item["primary_repository_id"].as_str().unwrap_or_default();
    let repository = query(store, "repositories.get", &json!({"id": id}).to_string())?;
    Ok(repository["item"]["identity_key"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

/// The evidence row a verification that could not run leaves, in the shape of
/// Manvi's record so the same reader sees it as the newest verdict.
fn could_not_run_record(item_id: &str, request: &str, target: &Target, why: &str) -> Value {
    json!({
        "request_id": request, "item_id": item_id, "state": STATE_COULD_NOT_RUN,
        "outcome": "", "worktree": target.worktree, "head": target.head,
        "criteria": [], "degraded": [why],
    })
}

impl Driver {
    /// What Diagnostics lists for the verification driver: `"turned off"` when
    /// disabled, or `None` when enabled.
    pub(crate) fn health(&self, enabled: bool) -> Option<String> {
        if enabled {
            None
        } else {
            Some(TURNED_OFF.into())
        }
    }

    /// Hands [`Self::health`] to Diagnostics when it changed since the last report.
    fn report_health(&mut self, enabled: bool) {
        let health = self.health(enabled);
        if self.reported.as_ref() == Some(&health) {
            return;
        }
        match &health {
            Some(reason) => crate::supervisor::note_degraded(SUBSYSTEM, reason),
            None => crate::supervisor::note_recovered(SUBSYSTEM),
        }
        self.reported = Some(health);
    }

    /// One wake of the driver loop, without the sleep: skips all SQLite sweeps
    /// when disabled and updates Diagnostics either way.
    pub(crate) fn tick(
        &mut self,
        enabled: bool,
        store: Option<&Store>,
        backend: &dyn Backend,
    ) -> Option<Report> {
        let report = if enabled {
            store.map(|open| self.sweep(open, backend))
        } else {
            None
        };
        self.report_health(enabled);
        report
    }

    /// One pass over the held cards. Never panics on a bad card: each card's
    /// failure is that card's only.
    pub(crate) fn sweep(&mut self, store: &Store, backend: &dyn Backend) -> Report {
        let mut report = Report::default();
        let cards = match held_cards(store) {
            Ok(cards) => cards,
            Err(error) => {
                log::warn!(target: "workbench", "verification driver could not list held cards: {}", error.message);
                return report;
            }
        };
        let held: Vec<(&Value, Target, String)> = cards
            .iter()
            .filter_map(|card| {
                let target = target_of(card)?;
                Some((
                    card,
                    target,
                    card["id"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect();
        // Every held card's verdict in one walk of the evidence table. Read
        // card by card, that walk ran once per card on every sweep: 176 cards
        // over 328k rows kept this thread busy without a break. Should the
        // batch fail, each card is read alone, so one card's unreadable
        // record stays that card's.
        let ids: Vec<String> = held.iter().map(|(_, _, id)| id.clone()).collect();
        let batch = backend.memo().latest_many(store, &ids);
        let mut seen = HashSet::new();
        for (card, target, id) in &held {
            if backend.cancelled() {
                return report;
            }
            let latest = match &batch {
                Ok(found) => Ok(found.get(id).cloned()),
                Err(_) => backend.memo().latest(store, id),
            };
            let key = (id.clone(), target.head.clone());
            seen.insert(key.clone());
            self.settle(store, backend, card, id, target, &key, latest, &mut report);
        }
        // A card that was moved, edited out of its claim, deleted or left for
        // a newer head is no longer waited on.
        self.attempts.retain(|key, _| seen.contains(key));
        self.landed_held.retain(|key, _| seen.contains(key));
        report
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        &mut self,
        store: &Store,
        backend: &dyn Backend,
        card: &Value,
        id: &str,
        target: &Target,
        key: &(String, String),
        latest: Result<Option<Record>, String>,
        report: &mut Report,
    ) {
        let revision = card["revision"].as_i64().unwrap_or_default();
        let logs = card["logs"].as_str().unwrap_or_default();
        let now = backend.now();
        let facts = Facts {
            revision,
            logs,
            target,
            current_head: backend.head_of(&target.worktree),
            latest,
            attempt: self
                .attempts
                .get(key)
                .map(|a| (now.saturating_duration_since(a.started), a.baseline)),
            item_id: id,
        };
        let step = decide(&facts);
        match step {
            Step::Skip => {}
            Step::Wait => {
                self.attempts.entry(key.clone()).or_insert(Attempt {
                    started: now,
                    baseline: revision,
                });
            }
            Step::Start => {
                if self.attempts.len() >= MAX_ACTIVE {
                    return;
                }
                match start(store, backend, card, id, target) {
                    Ok(()) => {
                        self.attempts.insert(
                            key.clone(),
                            Attempt {
                                started: now,
                                baseline: revision,
                            },
                        );
                        report.started += 1;
                    }
                    // Same class as a deferred head read: the base was not
                    // read, so there is no verdict to store.
                    Err(why) if git_question_unasked(why.message()) => {}
                    Err(why) => {
                        self.could_not_run(store, card, id, target, why.message(), report);
                    }
                }
            }
            Step::Promote => {
                let moved_on = facts.current_head.as_deref().ok() != Some(target.head.as_str());
                if moved_on && self.landed_held.get(key).is_some_and(|until| now < *until) {
                    return;
                }
                let outcome = gate::check(
                    backend.memo(),
                    store,
                    id,
                    &repository_identity(store, card).unwrap_or_default(),
                    Some(&target.head),
                );
                match outcome {
                    Gate::Passed(verdict) => {
                        let block = format!(
                            "--- Verification passed; moved to done ({}) ---\n{verdict}",
                            intake::timestamp(intake::now_millis())
                        );
                        if intake::annotate_task(store, id, revision, Some("done"), &block).is_ok()
                        {
                            report.promoted += 1;
                        }
                        // A conflict means a person got there first; the next
                        // sweep re-reads the card and decides again.
                    }
                    Gate::Held(reason) => {
                        log::warn!(target: "workbench", "verification of {id} passed but the gate holds it: {reason}");
                        if moved_on {
                            self.landed_held.insert(key.clone(), now + LANDED_RETRY);
                        }
                    }
                }
                self.attempts.remove(key);
            }
            Step::Park | Step::PassedButChanged => {
                // The record the step was decided on, not a second read.
                let record = facts.latest.ok().flatten().unwrap_or_default();
                let note = if step == Step::Park {
                    format!(
                        "--- Verification {} ({}) ---\n{}\n{}. The card stays in review.",
                        if record.outcome.is_empty() {
                            "unsettled"
                        } else {
                            &record.outcome
                        },
                        intake::timestamp(intake::now_millis()),
                        gate::summarize(&record),
                        recorded_marker(&record.request_id)
                    )
                } else {
                    format!(
                        "--- Verification passed; the card changed meanwhile, so it was left where it is ({}) ---\n{}\n{}.",
                        intake::timestamp(intake::now_millis()),
                        gate::summarize(&record),
                        recorded_marker(&record.request_id)
                    )
                };
                if intake::annotate_task(store, id, revision, None, &note).is_ok() {
                    report.parked += 1;
                }
                self.attempts.remove(key);
            }
            Step::CouldNotRun(why) => {
                self.could_not_run(store, card, id, target, &why, report);
                self.attempts.remove(key);
            }
        }
    }

    fn could_not_run(
        &mut self,
        store: &Store,
        card: &Value,
        id: &str,
        target: &Target,
        why: &str,
        report: &mut Report,
    ) {
        let record = could_not_run_record(id, &request_id(id, &target.head), target, why);
        // The evidence row first: it is what stops the next sweep trying
        // again. If it cannot be written nothing is claimed.
        if store
            .evidence_append(EVIDENCE_TYPE, Some(id), None, None, &record.to_string())
            .is_err()
        {
            return;
        }
        let block = format!(
            "--- Verification could not run ({}) ---\n{why}\nThis is not a failed verification; use Verify on the card to try again.",
            intake::timestamp(intake::now_millis())
        );
        let revision = card["revision"].as_i64().unwrap_or_default();
        let _ = intake::annotate_task(store, id, revision, None, &block);
        report.could_not_run += 1;
    }
}

/// Ask Manvi to verify `target` for card `id`.
fn start(
    store: &Store,
    backend: &dyn Backend,
    card: &Value,
    id: &str,
    target: &Target,
) -> Result<(), CommandError> {
    let identity = repository_identity(store, card).map_err(|e| e.message)?;
    let local = intake::resolve(&target.worktree).map_err(|e| e.message)?;
    if local.identity != identity {
        return Err("the claimed worktree belongs to another repository".into());
    }
    let base = backend.base_of(&target.worktree, &target.head)?;
    if !gate::is_full_commit_id(&base) || !gate::is_full_commit_id(&target.head) {
        return Err(format!(
            "the verification base {base:?} or the claimed head {:?} is not a full commit id, so the range cannot be shown to be non-empty. The claim target is the repo_path passed to gitpulse_complete_task ({})",
            target.head, target.worktree
        )
        .into());
    }
    if base == target.head {
        return Err(format!(
            "the claim's range is empty (base and head are both {}), so there is nothing to verify. The claim target is the repo_path passed to gitpulse_complete_task ({}); claim from the lane's own worktree",
            target.head.get(..12).unwrap_or(&target.head),
            target.worktree
        )
        .into());
    }
    let input = json!({
        "id": id, "request_id": request_id(id, &target.head),
        "worktree": target.worktree, "base": base, "head": target.head,
    });
    let params = gate::start_params(&input.to_string()).map_err(|e| e.message)?;
    backend
        .start(params)
        .map(|_| ())
        .map_err(|e| format!("the verification could not be started: {}", e.message))
        .map_err(CommandError::from)
}

/// The card's verdict as the board shows it, read from the store alone so it
/// works with the sidecar down.
///
/// `state` is one of `none`, `running`, `passed`, `failed`, `degraded`,
/// `could_not_run`, `turned_off`. `stale` says the verdict was reached for a
/// commit the worktree has since moved past.
pub(crate) fn status(
    store: &Store,
    backend: &dyn Backend,
    id: &str,
) -> Result<Value, WorkbenchError> {
    status_with(
        store,
        backend,
        id,
        crate::tool_config::verification_sweep_enabled(),
    )
}

pub(crate) fn status_with(
    store: &Store,
    backend: &dyn Backend,
    id: &str,
    auto_verify_enabled: bool,
) -> Result<Value, WorkbenchError> {
    let record = backend
        .memo()
        .latest(store, id)
        .map_err(|m| WorkbenchError::new("store_error", m))?;
    if !auto_verify_enabled {
        if let Some(card) = intake::get_item(store, id)? {
            if let Some(target) = target_of(&card) {
                if !record.as_ref().is_some_and(|r| r.head == target.head) {
                    return Ok(json!({
                        "ok": true,
                        "state": "turned_off",
                        "stale": false,
                        "record": record,
                    }));
                }
            }
        }
    }
    Ok(describe(record, backend, &mut HashMap::new(), true))
}

/// Most cards one batched read answers for: a board page is at most 30 cards
/// in each of seven columns.
pub(crate) const MAX_BATCH: usize = 256;

/// The verdict of many cards in one read, for the board. Only the cards that
/// have ever been verified (or are held awaiting verification while automatic
/// sweeps are turned off) are named; the rest are `none` by absence. Any card
/// whose record cannot be read fails the whole read, so the board says so
/// rather than drawing the others as if the failure were a clean "none".
pub(crate) fn status_batch(
    store: &Store,
    backend: &dyn Backend,
    ids: &[String],
) -> Result<Value, WorkbenchError> {
    status_batch_with(
        store,
        backend,
        ids,
        crate::tool_config::verification_sweep_enabled(),
    )
}

pub(crate) fn status_batch_with(
    store: &Store,
    backend: &dyn Backend,
    ids: &[String],
    auto_verify_enabled: bool,
) -> Result<Value, WorkbenchError> {
    if ids.len() > MAX_BATCH {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("A verdict read names at most {MAX_BATCH} tasks."),
        ));
    }
    let mut heads = HashMap::new();
    let mut items = serde_json::Map::new();
    let mut records = backend
        .memo()
        .latest_many(store, ids)
        .map_err(|m| WorkbenchError::new("store_error", m))?;
    for id in ids {
        let record = records.remove(id);
        if !auto_verify_enabled {
            if let Some(card) = intake::get_item(store, id)? {
                if let Some(target) = target_of(&card) {
                    if !record.as_ref().is_some_and(|r| r.head == target.head) {
                        items.insert(
                            id.clone(),
                            json!({"ok": true, "state": "turned_off", "stale": false}),
                        );
                        continue;
                    }
                }
            }
        }
        if let Some(record) = record {
            items.insert(
                id.clone(),
                describe(Some(record), backend, &mut heads, false),
            );
        }
    }
    Ok(json!({"ok": true, "items": items}))
}

/// One record as the board shows it. `heads` memoizes each worktree's head
/// for the duration of a read; `full` includes the record itself.
fn describe(
    record: Option<Record>,
    backend: &dyn Backend,
    heads: &mut HashMap<String, Result<String, CommandError>>,
    full: bool,
) -> Value {
    let Some(record) = record else {
        return json!({"ok": true, "state": "none", "stale": false, "record": null});
    };
    let state = if record.state == STATE_COULD_NOT_RUN {
        "could_not_run"
    } else if record.state != "settled" {
        "running"
    } else {
        match record.outcome.as_str() {
            "passed" => "passed",
            "failed" => "failed",
            // Anything else Manvi settles on is not a pass.
            _ => "degraded",
        }
    };
    let stale = !record.worktree.is_empty()
        && heads
            .entry(record.worktree.clone())
            .or_insert_with(|| backend.head_of(&record.worktree))
            .as_ref()
            .is_ok_and(|head| *head != record.head);
    if full {
        json!({"ok": true, "state": state, "stale": stale, "record": record})
    } else {
        json!({"ok": true, "state": state, "stale": stale})
    }
}

/// A card's manual Verify: the card's worktree is the one its newest claim
/// named while it still exists, else the repository's checkout — when no claim
/// names a worktree, or when the claimed worktree is gone and the claimed
/// commit is in the checkout's HEAD (merged, then torn down). A worktree that
/// is gone with its commit nowhere in the checkout was abandoned, not merged:
/// judging the checkout then would pass work that never landed, so it is
/// refused. Each press is its own request, so it can re-run a verdict the
/// automatic one already reached.
///
/// `base_override` names the revision to diff against: a wave re-verifying a
/// member after a merge passes the target's tip from before that merge, so the
/// range is what the merge brought in. It is judged in the checkout, and only
/// a commit id that is a strict ancestor of the checkout's head is accepted.
pub(crate) fn run_now(
    store: &Store,
    backend: &dyn Backend,
    id: &str,
    base_override: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let card = intake::get_item(store, id)?
        .ok_or_else(|| WorkbenchError::new("not_found", "The task does not exist."))?;
    let identity = repository_identity(store, &card)?;
    let checkout = || {
        gate::checkout_of(&identity).ok_or_else(|| {
            WorkbenchError::new(
                "repository_unavailable",
                "This task's repository has no local checkout to verify.",
            )
        })
    };
    // The checkout stands in for a claimed worktree only once it holds the
    // claimed commit; otherwise it would stand in for work that never reached it.
    let merged_checkout = |target: &Target| {
        let path = checkout()?;
        let merged = crate::harness::review::contains(Path::new(&path), "HEAD", &target.head)
            .map_err(|why| {
                WorkbenchError::new(
                    "repository_unavailable",
                    format!("The claimed worktree is gone and whether its work reached the checkout could not be read: {why}", why = why.message()),
                )
            })?;
        if !merged {
            return Err(WorkbenchError::new(
                "repository_unavailable",
                format!(
                    "The claimed worktree {} is gone and its commit {} is not merged into the checkout, so there is no copy of the work to verify.",
                    target.worktree,
                    target.head.get(..12).unwrap_or(&target.head)
                ),
            ));
        }
        Ok(path)
    };
    let worktree = match (base_override, target_of(&card)) {
        (None, None) | (Some(_), None) => checkout()?,
        (None, Some(target)) if Path::new(&target.worktree).is_dir() => target.worktree,
        // A named base is a range in the merged checkout: it is judged there
        // even while a leftover worktree still exists.
        (_, Some(target)) => merged_checkout(&target)?,
    };
    let local = intake::resolve(&worktree)?;
    if local.identity != identity {
        return Err(WorkbenchError::new(
            "repository_unavailable",
            "The worktree belongs to another repository.",
        ));
    }
    let head = backend
        .head_of(&local.path)
        .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?;
    let base = match base_override {
        Some(named) => named_base(&local.path, named, &head)?,
        None => backend
            .base_of(&local.path, &head)
            .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?,
    };
    let request = format!(
        "manual-{id}-{}-{}",
        head.get(..12).unwrap_or(&head),
        intake::now_millis()
    );
    let input = json!({
        "id": id, "request_id": request, "worktree": local.path, "base": base, "head": head,
    });
    let params = gate::start_params(&input.to_string())?;
    backend.start(params)
}

/// A settled pass whose head is exactly `candidate`. An older pass of the
/// lane tip does not cover a merge commit built from it.
pub(crate) fn verdict_covers(record: &Record, candidate: &str) -> bool {
    record.state == "settled" && record.outcome == "passed" && record.head == candidate
}

/// Start `work.verify.task` against a detached scratch whose HEAD is
/// `candidate`. The base is that commit's first parent, so the range is the
/// merge itself. The task is loaded before any worker start: a missing task
/// never reaches Manvi.
pub(crate) fn run_at(
    store: &Store,
    backend: &dyn Backend,
    id: &str,
    scratch: &Path,
    candidate: &str,
) -> Result<Value, WorkbenchError> {
    let card = intake::get_item(store, id)?
        .ok_or_else(|| WorkbenchError::new("not_found", "The task does not exist."))?;
    let identity = repository_identity(store, &card)?;
    let scratch_text = scratch.to_str().ok_or_else(|| {
        WorkbenchError::new("invalid_input", "The scratch checkout path is not UTF-8.")
    })?;
    let local = intake::resolve(scratch_text)?;
    if local.identity != identity {
        return Err(WorkbenchError::new(
            "repository_unavailable",
            "The scratch checkout belongs to another repository.",
        ));
    }
    let head = backend
        .head_of(&local.path)
        .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?;
    if head != candidate {
        return Err(WorkbenchError::new(
            "repository_unavailable",
            format!("The scratch checkout is at {head}, not the candidate {candidate}."),
        ));
    }
    let spec = format!("{head}^");
    let parent = base_from_parent_read(
        crate::engine::process::with_spawn_source(VERIFICATION_BASE_SOURCE, || {
            crate::engine::git_cli::git_text(
                Path::new(&local.path),
                &["rev-parse", "--verify", "--end-of-options", &spec],
            )
        }),
        &head,
    )
    .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?;
    let base = named_base(&local.path, &parent, &head)?;
    let request = format!(
        "candidate-{id}-{}-{}",
        head.get(..12).unwrap_or(&head),
        intake::now_millis()
    );
    let input = json!({
        "id": id,
        "request_id": request,
        "worktree": local.path,
        "base": base,
        "head": head,
    });
    let params = gate::start_params(&input.to_string())?;
    backend.start(params)
}

/// Wait until Manvi's newest record is a pass of `candidate`, judged in
/// `scratch`. A missing or invalid task, a start that fails, a settled
/// non-pass, or the wait expiring refuses. The caller adds that nothing was
/// merged; this does not. An older pass of a different commit does not count.
pub(crate) fn judge_candidate(
    host: &WorkbenchState,
    task_id: &str,
    scratch: &Path,
    candidate: &str,
    sleep: &mut dyn FnMut(Duration),
) -> Result<(), String> {
    if !super::is_record_id(task_id) {
        return Err("The wave did not name a task to verify.".into());
    }
    let store = host
        .open_writable_upgraded()
        .map_err(|error| format!("The task store could not be opened: {}", error.message))?;
    let card = intake::get_item(&store, task_id).map_err(|error| error.message)?;
    if card.is_none() {
        return Err("The task does not exist.".into());
    }
    judge_candidate_with(
        &store,
        &HostBackend(host.clone()),
        task_id,
        scratch,
        candidate,
        sleep,
    )
}

/// [`judge_candidate`] against a store and a backend (the clock and the
/// sidecar), so a test supplies both.
pub(crate) fn judge_candidate_with(
    store: &Store,
    backend: &dyn Backend,
    task_id: &str,
    scratch: &Path,
    candidate: &str,
    sleep: &mut dyn FnMut(Duration),
) -> Result<(), String> {
    let mut started = false;
    let deadline = backend.now() + WAIT_LIMIT;
    loop {
        if backend.cancelled() {
            return Err("Verification stopped because Waylode closed.".into());
        }
        match backend.memo().latest(store, task_id) {
            Err(why) => return Err(why),
            Ok(Some(record)) if verdict_covers(&record, candidate) => {
                let scratch_text = scratch
                    .to_str()
                    .ok_or_else(|| "The scratch checkout path is not UTF-8.".to_string())?;
                let head =
                    gate::current_head(scratch_text).map_err(|error| error.into_message())?;
                if head != candidate {
                    return Err(format!(
                        "The scratch checkout moved to {head} after {candidate} was checked."
                    ));
                }
                return Ok(());
            }
            Ok(Some(record)) if record.head == candidate && candidate_terminal(&record) => {
                let why = if record.state == STATE_COULD_NOT_RUN {
                    "could not run"
                } else if record.outcome.is_empty() {
                    record.state.as_str()
                } else {
                    record.outcome.as_str()
                };
                return Err(format!(
                    "The candidate {candidate} did not pass verification ({why})."
                ));
            }
            Ok(_) => {}
        }
        if !started {
            run_at(store, backend, task_id, scratch, candidate).map_err(|error| error.message)?;
            started = true;
        }
        if backend.now() >= deadline {
            return Err(format!(
                "Verification of {candidate} did not finish within {} minutes.",
                WAIT_LIMIT.as_secs() / 60
            ));
        }
        sleep(SWEEP_PERIOD);
    }
}

/// A record for this candidate that will not become a pass.
fn candidate_terminal(record: &Record) -> bool {
    record.state == STATE_COULD_NOT_RUN || (record.state == "settled" && record.outcome != "passed")
}

/// A base the caller named, accepted only as a commit id that is a strict
/// ancestor of `head`: an empty range (base == head), or a base the checkout
/// does not hold, would let a verification pass without judging anything.
fn named_base(checkout: &str, named: &str, head: &str) -> Result<String, WorkbenchError> {
    let invalid = |why: &str| WorkbenchError::new("invalid_input", why.to_owned());
    let named = named.trim();
    if !(7..=64).contains(&named.len()) || !named.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("A verification base must be a commit id."));
    }
    let full = resolve_commit(Path::new(checkout), named)
        .map_err(|why| WorkbenchError::new("repository_unavailable", why.into_message()))?;
    // rev-parse reads a name before an abbreviated id, so text that is also a branch or tag would resolve to
    // that ref. An id names the commit it is a prefix of; anything else it resolved to was not asked for.
    if !full.starts_with(&named.to_ascii_lowercase()) {
        return Err(invalid(
            "The verification base names something other than the commit with that id.",
        ));
    }
    if full == head {
        return Err(invalid(
            "The verification base is the head itself, an empty range that would judge nothing.",
        ));
    }
    let ancestor = crate::harness::review::contains(Path::new(checkout), head, &full)
        .map_err(|why| WorkbenchError::new("repository_unavailable", why.into_message()))?;
    if !ancestor {
        return Err(invalid(
            "The verification base is not an ancestor of the checkout's head.",
        ));
    }
    Ok(full)
}

/// True when `err` is a git question that was not asked: the spawn gate
/// deferred it under load, or the child never got a process slot. The command
/// did not run, so the error is not an answer about the repository.
pub(crate) fn git_question_unasked(err: &str) -> bool {
    crate::engine::process::is_deferred_under_load(err)
        || crate::engine::process::is_slot_wait_timeout(err)
}

/// What the driver writes before a head read's error in a `could_not_run`
/// record. One constant for the writer ([`decide`]) and for
/// [`stored_question_unasked`], so the two cannot drift.
const HEAD_UNREADABLE: &str = "the worktree's head could not be read: ";

/// [`git_question_unasked`] for a `degraded` line read back from a stored
/// record. A live read reaches [`decide`] as the raw error, so it is judged
/// as it came; a stored line may carry the driver's own [`HEAD_UNREADABLE`]
/// prefix, which is removed here, exactly, before the anchored matcher runs.
/// The matcher itself is not loosened: text that merely quotes a refusal, or
/// a path that carries one, is still not a deferral.
pub(crate) fn stored_question_unasked(line: &str) -> bool {
    git_question_unasked(line.trim_prefix(HEAD_UNREADABLE))
}

const NO_PARENT: &str = "the claimed commit is on the default branch and has no parent, so there is no earlier revision to diff against";

/// What a `rev-parse` of `{head}^` means for the verification base.
///
/// A deferred or slot-wait error is returned unchanged. An unknown parent is
/// the root-commit error. Any other git failure stays that failure.
pub(crate) fn base_from_parent_read(
    read: Result<String, CommandError>,
    head: &str,
) -> Result<String, CommandError> {
    match read {
        Err(err) if git_question_unasked(err.message()) => Err(err),
        Err(err) if missing_parent(err.message()) => Err(NO_PARENT.into()),
        Err(err) => Err(err),
        Ok(parent) => {
            let parent = parent.trim().to_owned();
            if parent.is_empty() || parent == head {
                Err(NO_PARENT.to_owned().into())
            } else {
                Ok(parent)
            }
        }
    }
}

fn missing_parent(err: &str) -> bool {
    err.contains("Needed a single revision")
        || err.contains("unknown revision")
        || err.contains("bad revision")
}

/// The commit verification diffs against.
///
/// The fork is `merge-base` of the default-branch tip and `head`. A commit
/// that left that branch diffs from the fork. A commit that is on the branch
/// would otherwise diff against itself, an empty range, so the base is its
/// first parent and the tip commit is what gets judged. Several commits
/// landed directly on the default branch still contribute only the tip: the
/// range is one commit. An empty diff is never treated as a pass; this
/// function only refuses to hand back `head` itself. A root commit has no
/// earlier revision and is an error.
///
/// A git question that was not asked is returned as that error. It is not
/// rewritten into "no parent" or "no default branch".
pub(crate) fn verification_base(worktree: &Path, head: &str) -> Result<String, CommandError> {
    // The base is a function of `head`, the default branch and the other refs,
    // all of which the ref stamp covers, so an unchanged repository is
    // answered without the three or four reads below. The "argv" is a key
    // for the cache, never run. Only an answer is kept: a deferral or a root
    // commit is an `Err` and is asked again.
    crate::engine::ref_cache::through(
        worktree,
        &[crate::engine::ref_cache::ALL_REFS],
        &["verification-base", head],
        || {
            crate::engine::process::with_spawn_source(VERIFICATION_BASE_SOURCE, || {
                verification_base_uncached(worktree, head)
            })
            .map(|base| (base, true))
        },
    )
}

/// What the spawn-gate report calls the launches [`verification_base`] makes
/// when the ref cache cannot answer.
pub(crate) const VERIFICATION_BASE_SOURCE: &str = "verification_driver.verification_base";

fn verification_base_uncached(worktree: &Path, head: &str) -> Result<String, CommandError> {
    let head = resolve_commit(worktree, head)?;
    let fork = default_fork(worktree, &head)?;
    if fork != head {
        return Ok(fork);
    }
    let spec = format!("{head}^");
    base_from_parent_read(
        crate::engine::git_cli::git_text(
            worktree,
            &["rev-parse", "--verify", "--end-of-options", &spec],
        ),
        &head,
    )
}

fn resolve_commit(worktree: &Path, head: &str) -> Result<String, CommandError> {
    let spec = format!("{head}^{{commit}}");
    let full = crate::engine::git_cli::git_text(
        worktree,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    )?;
    let full = full.trim().to_owned();
    if full.is_empty() {
        return Err(format!("the claimed commit {head} could not be resolved").into());
    }
    Ok(full)
}

fn default_fork(worktree: &Path, head: &str) -> Result<String, CommandError> {
    let base = crate::engine::git_reader::default_base(worktree)
        .checked()?
        .base
        .map(|(_, oid)| oid)
        .ok_or_else(|| "the repository has no default branch to verify against".to_owned())?;
    let fork = crate::engine::git_cli::git_text(worktree, &["merge-base", "--", &base, head])?;
    let fork = fork.trim().to_owned();
    if fork.is_empty() {
        return Err("merge-base returned no commit".into());
    }
    Ok(fork)
}

/// The live backend: Manvi through the host's profile worker, git through the
/// engine.
pub(crate) struct HostBackend(pub WorkbenchState);

impl Backend for HostBackend {
    fn start(&self, params: Value) -> Result<Value, WorkbenchError> {
        self.0.worker_call_current("work.verify.task", params)
    }
    fn head_of(&self, worktree: &str) -> Result<String, CommandError> {
        gate::current_head(worktree)
    }
    fn base_of(&self, worktree: &str, head: &str) -> Result<String, CommandError> {
        verification_base(Path::new(worktree), head)
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn cancelled(&self) -> bool {
        self.0.check_open().is_err()
    }
}

/// The driver's own connection to the profile at `path`, kept for as long as
/// the file there is the file it opened.
///
/// A profile replaced on disk (restored, or a new file moved over it) leaves a
/// long-lived connection reading the old file, and a verdict read through it
/// would be an answer about a store that is gone. The file's identity is
/// checked on every call, which is one `stat`.
pub(crate) fn driver_store(
    path: Option<std::path::PathBuf>,
    held: &mut Option<(Store, FileId)>,
) -> Option<&Store> {
    let current = path.as_deref().and_then(FileId::at);
    if held.as_ref().is_some_and(|(_, opened)| {
        current
            .as_ref()
            .is_none_or(|current| opened.replaced_by(current))
    }) {
        *held = None;
    }
    if held.is_none() {
        let identity = current?;
        let path = path?;
        match Store::open_existing(&path) {
            Ok(mut store) => {
                store.refuse_workbench_upgrades();
                *held = Some((store, identity));
            }
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "verification driver could not open profile {}: {error}",
                    path.display()
                );
            }
        }
    }
    held.as_ref().map(|(store, _)| store)
}

/// Start the driver thread. A thread that fails to start costs automatic
/// verification only: the Verify action still works.
pub(crate) fn install(host: WorkbenchState) {
    if let Err(error) = crate::supervisor::spawn_service("workbench-verification", move || {
        let backend = HostBackend(host.clone());
        let mut driver = Driver::default();
        // Its own connection: a sweep waits on the sidecar, and the
        // board's reads must not queue behind that.
        let mut own: Option<(Store, FileId)> = None;
        while host.check_open().is_ok() {
            let enabled = crate::tool_config::verification_sweep_enabled();
            if !enabled {
                own = None;
                driver.tick(false, None, &backend);
                std::thread::sleep(SWEEP_PERIOD);
                continue;
            }
            match host.ensure_existing_profile_upgraded() {
                Ok(true) => {
                    let open = driver_store(host.profile_path().ok(), &mut own);
                    if let Some(report) = driver.tick(true, open, &backend) {
                        if report != Report::default() {
                            log::info!(target: "workbench", "verification driver: {report:?}");
                        }
                    }
                }
                Ok(false) => {
                    own = None;
                    driver.tick(true, None, &backend);
                }
                Err(error) => {
                    own = None;
                    driver.tick(true, None, &backend);
                    log::warn!(
                        target: "workbench",
                        "verification driver waiting on profile gate: {}: {}",
                        error.code,
                        error.message
                    );
                }
            }
            std::thread::sleep(SWEEP_PERIOD);
        }
    }) {
        log::warn!(target: "workbench", "verification driver did not start: {error}");
    }
}

#[cfg(test)]
mod gating_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingBackend {
        starts: AtomicUsize,
        memo: Memo,
    }

    impl CountingBackend {
        fn new() -> Self {
            Self {
                starts: AtomicUsize::new(0),
                memo: Memo::new(),
            }
        }
    }

    impl Backend for CountingBackend {
        fn start(&self, _params: Value) -> Result<Value, WorkbenchError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"ok": true}))
        }
        fn head_of(&self, _worktree: &str) -> Result<String, CommandError> {
            Ok("a".repeat(40))
        }
        fn base_of(&self, _worktree: &str, _head: &str) -> Result<String, CommandError> {
            Ok("b".repeat(40))
        }
        fn now(&self) -> Instant {
            Instant::now()
        }
        fn cancelled(&self) -> bool {
            false
        }
        fn memo(&self) -> &Memo {
            &self.memo
        }
    }

    fn seed_held_card(store: &Store, head: &str) -> String {
        let repo = query(
            store,
            "repositories.put",
            &json!({
                "id": "repo-1",
                "request_id": "put-repo-1",
                "expected_revision": 0,
                "name": "r",
                "identity_key": "local:/tmp/fake-wt",
            })
            .to_string(),
        )
        .unwrap();
        let repo_id = repo["item"]["id"].as_str().unwrap().to_owned();
        let logs = format!(
            "{HELD_MARKER}2026-01-01T00:00:00Z) ---\n{TARGET_PREFIX}{}\n",
            json!({"worktree": "/tmp/fake-wt", "head": head})
        );
        let item = query(
            store,
            "items.put",
            &json!({
                "id": "task-1",
                "request_id": "put-task-1",
                "expected_revision": 0,
                "repository_ids": [repo_id],
                "primary_repository_id": repo_id,
                "title": "Held task",
                "status": "review",
                "logs": logs,
            })
            .to_string(),
        )
        .unwrap();
        item["item"]["id"].as_str().unwrap().to_owned()
    }

    #[test]
    fn disabled_driver_skips_sweeps_reports_turned_off_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("wb.sqlite")).unwrap();
        let head = "a".repeat(40);
        let id = seed_held_card(&store, &head);
        let backend = CountingBackend::new();
        let mut driver = Driver::default();

        // Disabled tick executes zero sweeps and reports "turned off" in Diagnostics.
        let report = driver.tick(false, Some(&store), &backend);
        assert!(report.is_none());
        assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
        let degraded = crate::supervisor::degraded();
        let entry = degraded
            .iter()
            .find(|d| d.subsystem == SUBSYSTEM)
            .expect("workbench-verification should report degraded while turned off");
        assert!(
            entry.reason.to_ascii_lowercase().contains("turned off"),
            "unexpected Diagnostics reason: {}",
            entry.reason
        );

        // Held review card surfaces explicit "turned_off" state while disabled.
        let single = status_with(&store, &backend, &id, false).unwrap();
        assert_eq!(single["state"], "turned_off");
        let batch = status_batch_with(&store, &backend, std::slice::from_ref(&id), false).unwrap();
        assert_eq!(batch["items"][&id]["state"], "turned_off");

        // Re-enabling clears Diagnostics even before a profile sweep runs.
        driver.tick(true, None, &backend);
        assert!(
            !crate::supervisor::degraded()
                .iter()
                .any(|d| d.subsystem == SUBSYSTEM),
            "workbench-verification should recover once re-enabled"
        );
    }
}

#[cfg(test)]
#[path = "verification_driver_measure.rs"]
mod measure;
