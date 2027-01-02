// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A Mavi thread whose agent is Manvi, driven over `work.mavi.*`.
//!
//! Experimental and off by default: it follows Manvi's published contract
//! (`serve.ops.schema.json`) and has not run against a Manvi that serves it.
//! Mavi stays a view of the thread: Manvi runs the agent, on the model
//! `manvi use` chose, and Waylode checks what it asks to do as it does for
//! Codex. Only the person starts one, after they were shown the model; a start
//! Manvi refuses is not tried again another way.

use super::codex::{BackendControl, StreamBlockKind, StreamTracker};
use super::session::{Emit, MaviBackend, MaviTarget, Msg, Session, ThreadTies};
use super::wire::{self, Decision};
use super::StartRequest;
use crate::github::manvi_review::ManviReviewTarget;
use crate::harness::protocol::{
    HelloResult, MaviAnswerParams, MaviApprovalRequest, MaviControlParams, MaviEvent, MaviOkResult,
    MaviPollParams, MaviPollResult, MaviSendParams, MaviStartParams, MaviStartResult,
    OP_MAVI_ANSWER, OP_MAVI_INTERRUPT, OP_MAVI_POLL, OP_MAVI_SEND, OP_MAVI_START, OP_MAVI_STOP,
};
use crate::harness::sidecar::{serves, ModelSelection, ProfileConnection};
use crate::harness::HarnessError;
use crate::isolation::policy::IsolationPosture;
use crate::workbench::WorkbenchState;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::UnboundedReceiver;

/// The contract gives no list of names for it; Manvi's own is the nearest.
const PROVIDER: &str = "manvi";

/// The modes a person watches. The others let the agent act unasked, and
/// Waylode has no gate inside Manvi to stand in for the person.
const WATCHED_MODES: [&str; 4] = ["inspect", "ask", "plan", "edit"];

/// Every op a thread needs. One without all of them is not started.
const OPS: [&str; 6] = [
    OP_MAVI_START,
    OP_MAVI_SEND,
    OP_MAVI_POLL,
    OP_MAVI_ANSWER,
    OP_MAVI_INTERRUPT,
    OP_MAVI_STOP,
];

const NOT_SUPPORTED: &str =
    "This version of the manvi program can't run chat threads. Update Manvi.";
const TURNED_OFF: &str = "Manvi-run threads are off. Turn them on in Settings > Agents.";
const NOT_NATIVE: &str =
    "Waylode can't isolate Manvi, and your isolation level asks for it, so Manvi-run threads don't start.";

/// How long Manvi may hold a poll of a working thread open.
const POLL_WAIT_MS: u32 = 250;
/// The least time between two polls of a working thread, and of an idle one.
const WORKING_GAP: Duration = Duration::from_millis(100);
const IDLE_GAP: Duration = Duration::from_secs(1);
const MAX_POLL_EVENTS: u32 = 256;
/// Polls in a row that may go unanswered before the thread is given up.
const MAX_SLOW_POLLS: u32 = 3;

/// Why a call to Manvi did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Manvi answered no.
    Refused(String),
    /// No answer in time; it may have done it.
    Slow(String),
    /// The Manvi that ran the thread is gone.
    Lost(String),
}

impl Failure {
    fn why(self) -> String {
        match self {
            Self::Refused(why) | Self::Slow(why) | Self::Lost(why) => why,
        }
    }
}

impl From<HarnessError> for Failure {
    fn from(error: HarnessError) -> Self {
        match error {
            HarnessError::Refused(refused) => Self::Refused(refused.message),
            HarnessError::Busy(why) | HarnessError::Timeout(why) => Self::Slow(why),
            HarnessError::NotInstalled(why)
            | HarnessError::Unavailable(why)
            | HarnessError::Protocol(why) => Self::Lost(why),
        }
    }
}

/// The six ops, so that a test can stand in for Manvi.
pub(crate) trait ManviRpc: Send + Sync {
    fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, Failure>;
    fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, Failure>;
    fn poll(&self, params: &MaviPollParams) -> Result<MaviPollResult, Failure>;
    fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, Failure>;
    fn interrupt(&self, params: &MaviControlParams) -> Result<MaviOkResult, Failure>;
    fn stop(&self, params: &MaviControlParams) -> Result<MaviOkResult, Failure>;
}

/// The profile worker a thread was started on, and only that one: a worker that
/// replaced it does not know the thread, and none is started to ask.
struct WorkerRpc(Arc<ProfileConnection>);

impl WorkerRpc {
    fn call<T: DeserializeOwned>(
        &self,
        op: &str,
        session: &str,
        params: &impl Serialize,
    ) -> Result<T, Failure> {
        let raw = self.0.call_mavi(op, session, encoded(op, params)?)?;
        decoded(op, raw)
    }
}

fn encoded(op: &str, params: &impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(params).map_err(|e| Failure::Lost(format!("couldn't encode {op}: {e}")))
}

fn decoded<T: DeserializeOwned>(op: &str, raw: Value) -> Result<T, Failure> {
    serde_json::from_value(raw)
        .map_err(|e| Failure::Lost(format!("Manvi's answer to {op} is not readable: {e}")))
}

impl ManviRpc for WorkerRpc {
    fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, Failure> {
        let raw = self
            .0
            .call(OP_MAVI_START, encoded(OP_MAVI_START, params)?)?;
        decoded(OP_MAVI_START, raw)
    }

    fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, Failure> {
        self.call(OP_MAVI_SEND, &params.session_id, params)
    }

    fn poll(&self, params: &MaviPollParams) -> Result<MaviPollResult, Failure> {
        self.call(OP_MAVI_POLL, &params.session_id, params)
    }

    fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, Failure> {
        self.call(OP_MAVI_ANSWER, &params.session_id, params)
    }

    fn interrupt(&self, params: &MaviControlParams) -> Result<MaviOkResult, Failure> {
        self.call(OP_MAVI_INTERRUPT, &params.session_id, params)
    }

    fn stop(&self, params: &MaviControlParams) -> Result<MaviOkResult, Failure> {
        self.call(OP_MAVI_STOP, &params.session_id, params)
    }
}

/// Reaches the Manvi whose model is the one the person confirmed.
type Open = dyn Fn(&ManviReviewTarget) -> Result<Arc<dyn ManviRpc>, String> + Send + Sync;

/// Where a start gets Manvi from. Only the person's own start is given one, so
/// a race, a campaign or another agent cannot start a Manvi thread.
#[derive(Clone)]
pub(crate) struct ManviHost(Arc<Open>);

impl ManviHost {
    pub(super) fn of(workbench: WorkbenchState) -> Self {
        Self(Arc::new(move |confirmed: &ManviReviewTarget| {
            let selection = chosen()?;
            if ManviReviewTarget::of(&selection) != *confirmed {
                return Err(
                    "Manvi's model changed since you confirmed it. Nothing was started. Try again."
                        .into(),
                );
            }
            let worker = workbench
                .mavi_worker(&selection)
                .map_err(|error| error.message)?;
            let (_, hello) = worker.handshake().map_err(|error| error.message())?;
            supported(&hello)?;
            Ok(Arc::new(WorkerRpc(worker)) as Arc<dyn ManviRpc>)
        }))
    }

    #[cfg(test)]
    pub(super) fn fake(rpc: Arc<dyn ManviRpc>) -> Self {
        Self(Arc::new(move |_: &ManviReviewTarget| Ok(Arc::clone(&rpc))))
    }

    pub(super) fn open(&self, confirmed: &ManviReviewTarget) -> Result<Arc<dyn ManviRpc>, String> {
        (self.0)(confirmed)
    }
}

/// What `manvi use` is set to, or why Waylode cannot run on it.
fn chosen() -> Result<ModelSelection, String> {
    let status = crate::harness::manvi_use::read();
    status.typed.ok_or(if status.unsupported.is_empty() {
        status.detail
    } else {
        status.unsupported
    })
}

fn supported(hello: &HelloResult) -> Result<(), String> {
    if OPS.iter().all(|op| serves(hello, op)) {
        Ok(())
    } else {
        Err(NOT_SUPPORTED.into())
    }
}

/// Refuses a posture Waylode cannot hold Manvi to: it runs what it runs itself,
/// so no sandbox of ours is around it. `None` is a policy that was not readable.
pub(super) fn require_native(posture: Option<IsolationPosture>) -> Result<(), String> {
    if posture == Some(IsolationPosture::Native) {
        Ok(())
    } else {
        Err(NOT_NATIVE.into())
    }
}

/// What the new-thread form shows for Manvi.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MaviManviStatus {
    /// The person turned it on. Otherwise nothing was looked at or started.
    pub enabled: bool,
    pub ready: bool,
    /// Why it is not ready.
    pub reason: Option<String>,
    /// Where its model runs and which it is, as the person has to confirm it.
    pub target: Option<ManviReviewTarget>,
}

pub(super) fn status(workbench: &WorkbenchState) -> MaviManviStatus {
    if !crate::tool_config::mavi_manvi_threads() {
        return MaviManviStatus::default();
    }
    let posture = crate::isolation::effective::effective_isolation_policy()
        .ok()
        .map(|policy| policy.posture);
    let mut target = None;
    let ready = require_native(posture)
        .and_then(|()| chosen())
        .and_then(|selection| {
            target = Some(ManviReviewTarget::of(&selection));
            let hello = workbench
                .mavi_hello(&selection)
                .map_err(|error| error.message)?;
            supported(&hello)
        });
    MaviManviStatus {
        enabled: true,
        ready: ready.is_ok(),
        reason: ready.err(),
        target,
    }
}

/// Everything that refuses a Manvi thread by its request alone, before anything
/// is read or started.
pub(super) fn check(request: &StartRequest) -> Result<(), String> {
    if !crate::tool_config::mavi_manvi_threads() {
        return Err(TURNED_OFF.into());
    }
    if request.manvi.is_none() || request.parent_key.is_some() || request.one_of_many {
        return Err("Only you can start a Manvi-run thread, from the New thread form.".into());
    }
    if request.host.is_some() {
        return Err("A Manvi-run thread runs only in a folder on this computer.".into());
    }
    if request.acknowledged || !WATCHED_MODES.contains(&request.mode.trim()) {
        return Err("A Manvi-run thread runs only as Plan only, Ask first or Edit files.".into());
    }
    let given = |field: &Option<String>| field.as_deref().is_some_and(|v| !v.trim().is_empty());
    if given(&request.resume) {
        return Err("Waylode can't resume a Manvi-run thread. Start a new one.".into());
    }
    if given(&request.model) {
        return Err("A Manvi-run thread runs on the model Manvi is set to use.".into());
    }
    if given(&request.effort) {
        return Err("A Manvi-run thread has no thinking effort to set.".into());
    }
    if request.manvi_target.is_none() {
        return Err("The model was not confirmed. Nothing was started.".into());
    }
    Ok(())
}

/// Starts the thread on Manvi and shows it. The agent does nothing until the
/// person's first message.
pub(super) fn spawn(
    id: String,
    root: String,
    mode: String,
    confirmed: ManviReviewTarget,
    rpc: Arc<dyn ManviRpc>,
    emit: Emit,
    ties: ThreadTies,
) -> Result<Arc<Session>, String> {
    let control = MaviControlParams {
        session_id: id.clone(),
    };
    let started = rpc.start(&MaviStartParams {
        session_id: id.clone(),
        provider: PROVIDER.to_owned(),
        cwd: root.clone(),
        mode: mode.clone(),
        model: Some(confirmed.model.clone()),
    });
    let refusal = match started {
        Ok(started) if started.session_id != id => {
            Some("Manvi answered for another thread, so this one was not started.".to_owned())
        }
        // Another model may bill otherwise than the person agreed to.
        Ok(started) if !started.model.is_empty() && started.model != confirmed.model => {
            Some(format!(
                "Manvi started this thread on {}, not on {} as you confirmed, so it was stopped.",
                started.model, confirmed.model
            ))
        }
        Ok(_) => None,
        Err(Failure::Refused(why)) => return Err(format!("Manvi did not start the thread: {why}")),
        Err(other) => Some(format!("Manvi did not start the thread: {}", other.why())),
    };
    // It may be running all the same.
    let stop = |why: String| {
        let _ = rpc.stop(&control);
        why
    };
    if let Some(why) = refusal {
        return Err(stop(why));
    }
    let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<BackendControl>();
    let (session, tx) = Session::new_backend_session(
        id.clone(),
        MaviBackend::Manvi,
        MaviTarget::Local { root },
        mode,
        Some(confirmed.model.clone()),
        emit,
        None,
        ctrl_tx,
        ties,
    )
    .map_err(stop)?;
    // No `session_id`: there is no conversation here that could be resumed.
    let _ = tx.send(Msg::Line(
        json!({
            "type": "system",
            "subtype": "init",
            "backend": "manvi",
            "model": confirmed.model,
        })
        .to_string(),
    ));
    let driver = Driver {
        id,
        rpc: Arc::clone(&rpc),
        tx: tx.clone(),
        view: View::new(),
        working: false,
    };
    crate::supervisor::spawn_one_of_many("mavi-manvi", "mavi", move || driver.run(ctrl_rx))
        .map_err(|e| {
            let why = stop(e.to_string());
            let _ = tx.send(Msg::Exit((why.clone(), false)));
            why
        })?;
    Ok(session)
}

/// How a thread ended.
struct Ending {
    reason: String,
    ok: bool,
    /// Manvi said so itself, so there is nothing left to stop.
    said: bool,
}

impl Ending {
    fn stopped() -> Self {
        Self {
            reason: "stopped".into(),
            ok: true,
            said: false,
        }
    }

    fn lost(why: String) -> Self {
        Self {
            reason: why,
            ok: false,
            said: false,
        }
    }
}

/// Carries what the person does to Manvi, and what Manvi does to the thread.
/// One thread for both, so nothing overtakes anything.
struct Driver {
    id: String,
    rpc: Arc<dyn ManviRpc>,
    tx: mpsc::Sender<Msg>,
    view: View,
    /// A turn is under way.
    working: bool,
}

impl Driver {
    fn run(mut self, mut ctrl: UnboundedReceiver<BackendControl>) {
        let ending = match tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            Ok(rt) => rt.block_on(self.drive(&mut ctrl)),
            Err(e) => Ending::lost(e.to_string()),
        };
        // Whatever ended it here must not leave an agent working there. Nothing
        // starts it again.
        if !ending.said {
            let _ = self.rpc.stop(&self.control());
        }
        let mut lines = Vec::new();
        self.view.stream.flush_message(&mut lines);
        self.show(lines);
        let _ = self.tx.send(Msg::Exit((ending.reason, ending.ok)));
    }

    /// Nothing else runs on this runtime, so the calls may block it.
    async fn drive(&mut self, ctrl: &mut UnboundedReceiver<BackendControl>) -> Ending {
        let mut after = 0u64;
        let mut slow = 0u32;
        loop {
            // What the person did goes ahead of what Manvi did.
            loop {
                match ctrl.try_recv() {
                    Ok(asked) => {
                        if let Some(ending) = self.obey(asked) {
                            return ending;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ending::stopped(),
                }
            }
            let asked_at = Instant::now();
            let polled = self.rpc.poll(&MaviPollParams {
                session_id: self.id.clone(),
                wait_ms: self.working.then_some(POLL_WAIT_MS),
                after_seq: Some(after),
                max_events: Some(MAX_POLL_EVENTS),
            });
            let mut gap = if self.working { WORKING_GAP } else { IDLE_GAP };
            match polled {
                Ok(poll) => {
                    slow = 0;
                    let (lines, turn_over) = self.view.take(&poll);
                    self.show(lines);
                    if turn_over {
                        self.working = false;
                    }
                    if poll.ended {
                        let why = poll.exit_error.trim();
                        return Ending {
                            reason: if why.is_empty() { "ended" } else { why }.to_owned(),
                            ok: why.is_empty(),
                            said: true,
                        };
                    }
                    if poll.has_more && poll.next_seq > after {
                        gap = Duration::ZERO;
                    }
                    after = after.max(poll.next_seq);
                }
                Err(Failure::Slow(_)) if slow < MAX_SLOW_POLLS => slow += 1,
                Err(failure) => return Ending::lost(format!("Manvi stopped: {}", failure.why())),
            }
            let left = gap.saturating_sub(asked_at.elapsed());
            if let Ok(asked) = tokio::time::timeout(left, ctrl.recv()).await {
                let Some(asked) = asked else {
                    return Ending::stopped();
                };
                if let Some(ending) = self.obey(asked) {
                    return ending;
                }
            }
        }
    }

    fn control(&self) -> MaviControlParams {
        MaviControlParams {
            session_id: self.id.clone(),
        }
    }

    fn show(&self, lines: Vec<String>) {
        for line in lines {
            let _ = self.tx.send(Msg::Line(line));
        }
    }

    fn notice(&self, text: String) {
        self.show(vec![wire::synthetic("mavi_notice", json!({"text": text}))]);
    }

    /// Does what the person asked. Answers how the thread ended, if that ends it.
    fn obey(&mut self, asked: BackendControl) -> Option<Ending> {
        match asked {
            BackendControl::SendTurn {
                text,
                attachments: _,
                taken,
            } => {
                let sent = self
                    .rpc
                    .send(&MaviSendParams {
                        session_id: self.id.clone(),
                        message: text,
                    })
                    .and_then(accepted);
                if let Some(taken) = taken {
                    let _ = taken.send(sent.clone().map_err(Failure::why));
                }
                match sent {
                    Ok(()) => self.working = true,
                    Err(Failure::Refused(why)) => {
                        self.notice(format!("Manvi did not take the message: {why}"));
                        self.show(vec![self.view.result("failed", true)]);
                    }
                    // Whether the turn runs is not known, so it is ended.
                    Err(other) => return Some(Ending::lost(other.why())),
                }
            }
            BackendControl::Steer { taken, .. } => {
                let _ = taken.send(Err("Manvi threads accept input only between turns.".into()));
            }
            BackendControl::Answer {
                request_id,
                decision,
                ..
            } => {
                self.view.open.remove(&request_id);
                self.view.answered.insert(request_id.clone());
                let answer = self
                    .rpc
                    .answer(&MaviAnswerParams {
                        session_id: self.id.clone(),
                        request_id: request_id.clone(),
                        decision: match decision {
                            Decision::Allow => "allow",
                            Decision::Deny => "deny",
                        }
                        .to_owned(),
                    })
                    .and_then(accepted);
                match answer {
                    Ok(()) => {}
                    Err(Failure::Lost(why)) => return Some(Ending::lost(why)),
                    Err(other) => {
                        // Shown again if Manvi still waits for it.
                        self.view.answered.remove(&request_id);
                        self.notice(format!("Manvi did not take the answer: {}", other.why()));
                    }
                }
            }
            BackendControl::Interrupt => {
                match self.rpc.interrupt(&self.control()).and_then(accepted) {
                    Ok(()) => {}
                    Err(Failure::Lost(why)) => return Some(Ending::lost(why)),
                    Err(other) => {
                        self.notice(format!("Manvi did not interrupt the turn: {}", other.why()));
                    }
                }
            }
            BackendControl::SetMode { reply, .. } => {
                let _ = reply.send(Err(
                    "Manvi threads cannot change permission mode while running.".into(),
                ));
            }
            BackendControl::SetModel { reply, .. } => {
                let _ = reply.send(Err(
                    "Manvi threads cannot change model while running.".into()
                ));
            }
            BackendControl::Stop => return Some(Ending::stopped()),
        }
        None
    }
}

fn accepted(answer: MaviOkResult) -> Result<(), Failure> {
    if answer.ok {
        Ok(())
    } else {
        Err(Failure::Refused("it gave no reason".into()))
    }
}

/// Turns what Manvi reports into the thread's timeline lines.
struct View {
    stream: StreamTracker,
    /// Requests shown and not yet answered.
    open: HashSet<String>,
    /// Requests the person answered in this turn: Manvi may still list one it
    /// has not taken in yet.
    answered: HashSet<String>,
    /// Tool calls shown in this turn.
    tools: HashSet<String>,
    cost_usd: f64,
    dropped: i64,
    warned: HashSet<&'static str>,
}

impl View {
    fn new() -> Self {
        Self {
            stream: StreamTracker::new("manvi"),
            open: HashSet::new(),
            answered: HashSet::new(),
            tools: HashSet::new(),
            cost_usd: 0.0,
            dropped: 0,
            warned: HashSet::new(),
        }
    }

    /// The lines of one poll, and whether the turn ended in it.
    fn take(&mut self, poll: &MaviPollResult) -> (Vec<String>, bool) {
        let mut out = Vec::new();
        let mut turn_over = false;
        self.cost_usd = self.cost_usd.max(poll.cost_usd);
        for event in &poll.events {
            turn_over |= self.event(event, &mut out);
        }
        if poll.dropped_events > 0 {
            // An event that was lost may have opened or closed a request.
            let listed: HashSet<&str> = poll.pending.iter().map(|r| r.id.as_str()).collect();
            let gone: Vec<String> = self
                .open
                .iter()
                .filter(|id| !listed.contains(id.as_str()))
                .cloned()
                .collect();
            for id in gone {
                self.close(&id, &mut out);
            }
            if poll.dropped_events != self.dropped {
                self.dropped = poll.dropped_events;
                out.push(notice(
                    "Manvi left out some events, so part of this thread is missing here.",
                ));
            }
        }
        for request in &poll.pending {
            if !self.answered.contains(&request.id) {
                self.request(request, &mut out);
            }
        }
        for (now, name, text) in [
            (
                poll.stalled,
                "stalled",
                "Manvi reports that this thread makes no progress.",
            ),
            (
                poll.repeated,
                "repeated",
                "Manvi reports that this thread repeats itself.",
            ),
            (
                poll.truncated_by_steps,
                "steps",
                "Manvi stopped this turn at its step limit.",
            ),
            (
                poll.budget_exceeded,
                "budget",
                "Manvi stopped this thread at its budget.",
            ),
        ] {
            if !now {
                self.warned.remove(name);
            } else if self.warned.insert(name) {
                out.push(notice(text));
            }
        }
        (out, turn_over)
    }

    /// Whether the event ends the turn.
    fn event(&mut self, event: &MaviEvent, out: &mut Vec<String>) -> bool {
        self.stream
            .push_delta(StreamBlockKind::Text, &event.text, out);
        for tool in &event.tools {
            self.stream.flush_message(out);
            let name = if tool.name.is_empty() {
                "Tool"
            } else {
                &tool.name
            };
            if self.tools.insert(tool.id.clone()) {
                let input = object(&tool.input).unwrap_or_else(|| json!({"raw": tool.input}));
                out.push(
                    json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": [{"type": "tool_use", "id": tool.id, "name": name, "input": input}]
                        }
                    })
                    .to_string(),
                );
            }
            if let Some(ok) = settled(&tool.status) {
                out.push(
                    json!({
                        "type": "user",
                        "message": {
                            "role": "user",
                            "content": [{
                                "type": "tool_result",
                                "tool_use_id": tool.id,
                                "content": tool.output,
                                "is_error": !ok,
                            }]
                        }
                    })
                    .to_string(),
                );
            }
        }
        if let Some(request) = &event.request {
            self.answered.remove(&request.id);
            self.request(request, out);
        }
        for id in [&event.resolved_id, &event.cancelled_id] {
            self.close(id, out);
        }
        self.cost_usd = self.cost_usd.max(event.cost_usd);
        // A status that comes with tools is taken for theirs.
        let ended = settled(&event.status).filter(|_| event.tools.is_empty());
        let Some(ok) = ended else {
            return false;
        };
        self.stream.flush_message(out);
        out.push(self.result(if ok { "success" } else { "failed" }, !ok));
        self.open.clear();
        self.answered.clear();
        self.tools.clear();
        true
    }

    fn result(&self, subtype: &str, is_error: bool) -> String {
        let mut line = json!({
            "type": "result",
            "subtype": subtype,
            "is_error": is_error,
            "backend": "manvi",
        });
        if self.cost_usd > 0.0 {
            line["total_cost_usd"] = json!(self.cost_usd);
        }
        line.to_string()
    }

    fn request(&mut self, request: &MaviApprovalRequest, out: &mut Vec<String>) {
        if !request.id.is_empty() && self.open.insert(request.id.clone()) {
            self.stream.flush_message(out);
            out.push(approval(request));
        }
    }

    /// Closes a request Manvi no longer waits for, unless the person's own
    /// answer closed it.
    fn close(&mut self, id: &str, out: &mut Vec<String>) {
        if self.open.remove(id) {
            out.push(json!({"type": "control_cancel_request", "request_id": id}).to_string());
        }
    }
}

fn notice(text: &str) -> String {
    wire::synthetic("mavi_notice", json!({"text": text}))
}

fn object(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// Whether a status says that something is over, and if so whether it went
/// well. The contract does not list the words.
fn settled(status: &str) -> Option<bool> {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "ok" | "success" | "succeeded" => Some(true),
        "failed" | "error" | "interrupted" | "cancelled" | "canceled" | "aborted" | "stopped"
        | "denied" => Some(false),
        _ => None,
    }
}

/// A request in the shape every agent's has, so that the page and the check of
/// what it asks for ([`super::approval_gate`]) read it as they read Codex's.
/// What Manvi did not put in named fields stays under `payload`, where the
/// check reports it as not read.
fn approval(request: &MaviApprovalRequest) -> String {
    let tool = match request.kind.as_str() {
        "file_change" | "edit" | "write" | "patch" => "Edit",
        "command" | "exec" | "shell" => "Bash",
        "" => "Tool",
        other => other,
    };
    let mut input = object(&request.payload).unwrap_or_else(|| json!({"payload": request.payload}));
    input["kind"] = json!(request.kind);
    json!({
        "type": "control_request",
        "request_id": request.id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool,
            "input": input,
            "tool_use_id": request.id,
        }
    })
    .to_string()
}

#[cfg(test)]
#[path = "manvi_tests.rs"]
mod tests;
