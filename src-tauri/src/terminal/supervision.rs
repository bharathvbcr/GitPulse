//! Dedicated terminal supervision broker for orchestrated child sessions.
//!
//! Centralizes all orchestrated child PTY writes (`Spawn`, `Exec`, `Send`) and
//! lifecycle transitions (`spawn`, `exit`, `close`) behind a single
//! [`OrchestrationAuditBroker`]:
//! - Enforces [`InputOrigin::Orchestrator`] at the broker boundary so callers
//!   cannot accidentally pass [`InputOrigin::Human`].
//! - Redacts secrets via [`crate::ledger::redact::text`] before buffering,
//!   emitting to live UI streams, or persisting to `.devcouncil/ledger.sqlite`.
//! - Persists structured `session.spawn`, `session.command`, and `session.exit`
//!   records with [`crate::ledger::ActorKind::Agent`] asynchronously over a
//!   bounded channel so PTY I/O never blocks on SQLite. Drops are counted and
//!   surfaced through [`crate::ledger::LedgerStatus::dropped`].
//! - Maintains a bounded per-session replay buffer ([`SupervisionReplayBuffer`])
//!   for headless MCP orchestration recovery when a desktop window reconnects.

use crate::terminal::orchestrate::{
    OrchestrateUiSink, TerminalChildClosedPayload, TerminalChildSpawnedPayload,
};
use crate::terminal::{write_input_with_origin, InputOrigin, TerminalSessions};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Tauri event name carrying live [`SupervisionEvent`] records to the desktop UI.
pub const SUPERVISION_EVENT: &str = "terminal-supervision-event";

/// Maximum number of buffered replay events kept per child session.
pub const MAX_REPLAY_EVENTS_PER_SESSION: usize = 512;

/// Maximum number of distinct child sessions retained in the replay buffer.
pub const MAX_REPLAY_SESSIONS: usize = 64;

/// Bounded capacity of the asynchronous ledger persistence queue.
pub const LEDGER_QUEUE_CAPACITY: usize = 2048;

/// Settle delay between bracketed paste body and trailing `\r` in `Send`.
const SEND_PASTE_SETTLE_MS: u64 = 120;

/// Lifecycle or command transition recorded by [`OrchestrationAuditBroker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisionEventKind {
    Spawn,
    Command,
    CommandResult,
    Exit,
    Close,
}

/// Structured command-gate verdict captured from `gate_child_command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisionGateVerdict {
    /// `"allow"`, `"allow_with_notice"`, `"ungated"`, `"denied"`, or `"skipped"`.
    pub decision: String,
    pub checked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

impl SupervisionGateVerdict {
    pub fn from_gate_result(checked: bool, notice: Option<String>) -> Self {
        let decision = if !checked {
            "ungated"
        } else if notice.is_some() {
            "allow_with_notice"
        } else {
            "allow"
        };
        Self {
            decision: decision.to_owned(),
            checked,
            notice: notice.map(|n| crate::ledger::redact::text(&n)),
        }
    }

    pub fn denied(reason: &str) -> Self {
        Self {
            decision: "denied".to_owned(),
            checked: true,
            notice: Some(crate::ledger::redact::text(reason)),
        }
    }

    pub fn skipped() -> Self {
        Self {
            decision: "skipped".to_owned(),
            checked: true,
            notice: None,
        }
    }
}

/// Structured supervision event emitted over [`SUPERVISION_EVENT`] and stored
/// in the terminal host's bounded replay buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisionEvent {
    #[serde(default)]
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: SupervisionEventKind,
    pub repo_path: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub launcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_verdict: Option<SupervisionGateVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub outcome: String,
}

impl SupervisionEvent {
    /// Redacts every caller-controlled text field in-place before buffering,
    /// emitting over IPC, or writing to `.devcouncil/ledger.sqlite`.
    pub fn redact_in_place(&mut self) {
        if let Some(cmd) = &mut self.command {
            *cmd = crate::ledger::redact::text(cmd);
        }
        if let Some(title) = &mut self.title {
            *title = crate::ledger::redact::text(title);
        }
        if let Some(alias) = &mut self.child_alias {
            *alias = crate::ledger::redact::text(alias);
        }
        if let Some(verdict) = &mut self.gate_verdict {
            if let Some(notice) = &mut verdict.notice {
                *notice = crate::ledger::redact::text(notice);
            }
        }
    }
}

/// Context describing the orchestrated child target of a brokered write.
#[derive(Debug, Clone)]
pub(crate) struct CommandAuditContext {
    pub repo_path: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub launcher: String,
    pub title: Option<String>,
    pub child_alias: Option<String>,
    pub cwd: Option<String>,
}

/// Bounded per-session ring buffer for headless and recent supervision events.
///
/// Caps memory at [`MAX_REPLAY_EVENTS_PER_SESSION`] events per child session
/// across at most [`MAX_REPLAY_SESSIONS`] distinct sessions, redacting secrets
/// before insertion.
#[derive(Debug, Default)]
pub struct SupervisionReplayBuffer {
    inner: Mutex<ReplayBufferInner>,
}

#[derive(Debug, Default)]
struct ReplayBufferInner {
    next_seq: u64,
    session_order: VecDeque<String>,
    per_session: HashMap<String, VecDeque<SupervisionEvent>>,
}

impl SupervisionReplayBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Redacts `event`, assigns a monotonic sequence number if `event.seq == 0`,
    /// stores it within the per-session bound, and returns the stored copy.
    pub fn push(&self, mut event: SupervisionEvent) -> SupervisionEvent {
        event.redact_in_place();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.next_seq = inner.next_seq.saturating_add(1);
        if event.seq == 0 {
            event.seq = inner.next_seq;
        } else if event.seq > inner.next_seq {
            inner.next_seq = event.seq;
        }

        let sid = event.child_session_id.clone();
        if !inner.per_session.contains_key(&sid) {
            while inner.session_order.len() >= MAX_REPLAY_SESSIONS {
                if let Some(evicted) = inner.session_order.pop_front() {
                    inner.per_session.remove(&evicted);
                }
            }
            inner.session_order.push_back(sid.clone());
        }
        let queue = inner.per_session.entry(sid).or_default();
        while queue.len() >= MAX_REPLAY_EVENTS_PER_SESSION {
            queue.pop_front();
        }
        queue.push_back(event.clone());
        event
    }

    /// Merges events fetched from a remote terminal host without duplicating
    /// already-seen sequence numbers.
    pub fn merge_remote(&self, events: Vec<SupervisionEvent>) -> Vec<SupervisionEvent> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut newly_added = Vec::new();
        for mut event in events {
            event.redact_in_place();
            let sid = event.child_session_id.clone();
            let already_present = inner.per_session.get(&sid).is_some_and(|q| {
                q.iter()
                    .any(|existing| existing.seq == event.seq && event.seq > 0)
            });
            if already_present {
                continue;
            }
            if event.seq == 0 {
                inner.next_seq = inner.next_seq.saturating_add(1);
                event.seq = inner.next_seq;
            } else if event.seq > inner.next_seq {
                inner.next_seq = event.seq;
            }
            if !inner.per_session.contains_key(&sid) {
                while inner.session_order.len() >= MAX_REPLAY_SESSIONS {
                    if let Some(evicted) = inner.session_order.pop_front() {
                        inner.per_session.remove(&evicted);
                    }
                }
                inner.session_order.push_back(sid.clone());
            }
            let queue = inner.per_session.entry(sid).or_default();
            while queue.len() >= MAX_REPLAY_EVENTS_PER_SESSION {
                queue.pop_front();
            }
            queue.push_back(event.clone());
            newly_added.push(event);
        }
        newly_added.sort_by_key(|e| e.seq);
        newly_added
    }

    /// Returns all buffered events with `seq > after_seq`, ordered by `seq`.
    pub fn snapshot_after(&self, after_seq: u64) -> Vec<SupervisionEvent> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<SupervisionEvent> = inner
            .per_session
            .values()
            .flat_map(|q| q.iter())
            .filter(|event| event.seq > after_seq)
            .cloned()
            .collect();
        out.sort_by_key(|e| e.seq);
        out
    }

    /// Returns a prefix of buffered events with `seq > after_seq`, ordered by
    /// `seq`, whose serialized JSON stays within `max_bytes` (always returning
    /// at least one event when any match so cursor-based pagination makes
    /// forward progress).
    pub fn snapshot_after_bounded(
        &self,
        after_seq: u64,
        max_bytes: usize,
    ) -> Vec<SupervisionEvent> {
        let all = self.snapshot_after(after_seq);
        let mut page = Vec::new();
        let mut used_bytes = 2usize; // JSON array brackets `[]`
        for event in all {
            let entry_len = serde_json::to_vec(&event).map_or(0, |v| v.len()) + 1;
            if !page.is_empty() && used_bytes.saturating_add(entry_len) > max_bytes {
                break;
            }
            used_bytes = used_bytes.saturating_add(entry_len);
            page.push(event);
        }
        page
    }

    /// Number of events currently buffered for `session_id`.
    #[cfg(test)]
    pub fn len_for_session(&self, session_id: &str) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .per_session
            .get(session_id)
            .map_or(0, VecDeque::len)
    }
}

// `Flush` exists only in tests, so only a test build sees two variants to compare.
#[cfg_attr(test, allow(clippy::large_enum_variant))]
enum LedgerJob {
    Record {
        repo_path: String,
        action: &'static str,
        event: SupervisionEvent,
    },
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
}

/// Dedicated broker owning all orchestrated child PTY writes and audit logging.
pub struct OrchestrationAuditBroker {
    sender: OnceLock<Option<SyncSender<LedgerJob>>>,
    queue_capacity: usize,
    dropped: AtomicU64,
    #[cfg(test)]
    block_worker: std::sync::Arc<Mutex<Option<mpsc::Receiver<()>>>>,
}

impl Default for OrchestrationAuditBroker {
    fn default() -> Self {
        Self::with_capacity(LEDGER_QUEUE_CAPACITY)
    }
}

impl OrchestrationAuditBroker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(queue_capacity: usize) -> Self {
        Self {
            sender: OnceLock::new(),
            queue_capacity: queue_capacity.max(1),
            dropped: AtomicU64::new(0),
            #[cfg(test)]
            block_worker: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    /// Number of ledger jobs dropped by this broker due to queue saturation or
    /// worker unavailability. Every drop is also reported via
    /// [`crate::ledger::record_dropped_append`] so `LedgerStatus.dropped` surfaces it.
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn sender(&self) -> Option<&SyncSender<LedgerJob>> {
        self.sender
            .get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel::<LedgerJob>(self.queue_capacity);
                #[cfg(test)]
                let gate = self.block_worker.clone();
                let worker = move || {
                    while let Ok(job) = rx.recv() {
                        #[cfg(test)]
                        {
                            let rx_gate =
                                gate.lock().unwrap_or_else(PoisonError::into_inner).take();
                            if let Some(wait_rx) = rx_gate {
                                let _ = wait_rx.recv();
                            }
                        }
                        match job {
                            LedgerJob::Record {
                                repo_path,
                                action,
                                event,
                            } => {
                                persist_supervision_record(&repo_path, action, &event);
                            }
                            #[cfg(test)]
                            LedgerJob::Flush(done) => {
                                let _ = done.send(());
                            }
                        }
                    }
                };
                match std::thread::Builder::new()
                    .name("orchestration-audit-ledger".to_owned())
                    .spawn(worker)
                {
                    Ok(_) => Some(tx),
                    Err(error) => {
                        log::warn!(
                            target: "terminal",
                            "could not start orchestration audit ledger worker: {error}"
                        );
                        None
                    }
                }
            })
            .as_ref()
    }

    fn enqueue_ledger(&self, repo_path: &str, action: &'static str, mut event: SupervisionEvent) {
        event.redact_in_place();
        if repo_path.trim().is_empty() {
            return;
        }
        let Some(tx) = self.sender() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            crate::ledger::record_dropped_append(repo_path);
            return;
        };
        match tx.try_send(LedgerJob::Record {
            repo_path: repo_path.to_owned(),
            action,
            event,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                crate::ledger::record_dropped_append(repo_path);
                log::warn!(
                    target: "terminal",
                    "orchestration audit ledger queue saturated; dropped {action} record for {repo_path}"
                );
            }
        }
    }

    /// Writes the initial `Spawn` command into an orchestrated child PTY using
    /// [`InputOrigin::Orchestrator`] (never `InputOrigin::Human`) and emits a
    /// live [`SupervisionEventKind::Command`] event. The caller records
    /// `session.command` once (`record_orchestrated_command`).
    pub(crate) fn write_spawn_command(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        ctx: &CommandAuditContext,
        raw_command: &str,
        wire_bytes: &[u8],
        gate_verdict: SupervisionGateVerdict,
    ) -> Result<(), String> {
        write_input_with_origin(
            state,
            &ctx.child_session_id,
            wire_bytes,
            InputOrigin::Orchestrator,
        )?;
        self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Command,
                repo_path: ctx.repo_path.clone(),
                parent_session_id: ctx.parent_session_id.clone(),
                child_session_id: ctx.child_session_id.clone(),
                launcher: ctx.launcher.clone(),
                title: ctx.title.clone(),
                child_alias: ctx.child_alias.clone(),
                cwd: ctx.cwd.clone(),
                command: Some(raw_command.to_owned()),
                origin: Some("spawn".to_owned()),
                gate_verdict: Some(gate_verdict),
                duration_ms: None,
                exit_code: None,
                outcome: "ok".to_owned(),
            },
        );
        // `session.command` is persisted once, by the orchestrator's
        // `record_orchestrated_command`; the broker only publishes the event.
        Ok(())
    }

    /// Writes an `Exec` wrapper command into an orchestrated child PTY using
    /// [`InputOrigin::Orchestrator`] and emits a live [`SupervisionEventKind::Command`]
    /// event so operators see the running command immediately.
    pub(crate) fn write_exec_command(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        ctx: &CommandAuditContext,
        raw_command: &str,
        wire_bytes: &[u8],
        gate_verdict: SupervisionGateVerdict,
    ) -> Result<(), String> {
        write_input_with_origin(
            state,
            &ctx.child_session_id,
            wire_bytes,
            InputOrigin::Orchestrator,
        )?;
        self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Command,
                repo_path: ctx.repo_path.clone(),
                parent_session_id: ctx.parent_session_id.clone(),
                child_session_id: ctx.child_session_id.clone(),
                launcher: ctx.launcher.clone(),
                title: ctx.title.clone(),
                child_alias: ctx.child_alias.clone(),
                cwd: ctx.cwd.clone(),
                command: Some(raw_command.to_owned()),
                origin: Some("exec".to_owned()),
                gate_verdict: Some(gate_verdict),
                duration_ms: None,
                exit_code: None,
                outcome: "ok".to_owned(),
            },
        );
        Ok(())
    }

    /// Publishes the completion of an `Exec` command (exit code, duration, gate
    /// verdict) as [`SupervisionEventKind::CommandResult`]. The caller records
    /// `session.command` once (`record_orchestrated_command`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_exec_result(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        ctx: &CommandAuditContext,
        raw_command: &str,
        gate_verdict: SupervisionGateVerdict,
        duration_ms: i64,
        exit_code: Option<i32>,
    ) {
        let outcome = match exit_code {
            Some(0) | None => "ok",
            Some(_) => "failed",
        };
        self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::CommandResult,
                repo_path: ctx.repo_path.clone(),
                parent_session_id: ctx.parent_session_id.clone(),
                child_session_id: ctx.child_session_id.clone(),
                launcher: ctx.launcher.clone(),
                title: ctx.title.clone(),
                child_alias: ctx.child_alias.clone(),
                cwd: ctx.cwd.clone(),
                command: Some(raw_command.to_owned()),
                origin: Some("exec".to_owned()),
                gate_verdict: Some(gate_verdict),
                duration_ms: Some(duration_ms.max(0)),
                exit_code,
                outcome: outcome.to_owned(),
            },
        );
        // `session.command` is persisted once, by the orchestrator's
        // `record_orchestrated_command`; the broker only publishes the event.
    }

    /// Writes `Send` input bytes (and optional delayed submit tail) into an
    /// orchestrated child PTY using [`InputOrigin::Orchestrator`] on the
    /// session's input lane and emits a live [`SupervisionEventKind::Command`]
    /// event. The caller records `session.command` once
    /// (`record_orchestrated_command`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_send_input(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        ctx: &CommandAuditContext,
        raw_input: &str,
        payload_bytes: Vec<u8>,
        submit_tail: Option<&'static [u8]>,
        gate_verdict: SupervisionGateVerdict,
    ) -> Result<(), String> {
        let state_cloned = state.clone();
        let target_id = ctx.child_session_id.clone();
        let run_write = move || -> Result<(), String> {
            write_input_with_origin(
                &state_cloned,
                &target_id,
                &payload_bytes,
                InputOrigin::Orchestrator,
            )?;
            if let Some(submit_bytes) = submit_tail {
                std::thread::sleep(Duration::from_millis(SEND_PASTE_SETTLE_MS));
                write_input_with_origin(
                    &state_cloned,
                    &target_id,
                    submit_bytes,
                    InputOrigin::Orchestrator,
                )?;
            }
            Ok(())
        };

        if let Ok(lane) = state.input_lane(&ctx.child_session_id) {
            lane.run_blocking("terminal_orchestrate_send", run_write)?;
        } else {
            run_write()?;
        }

        self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Command,
                repo_path: ctx.repo_path.clone(),
                parent_session_id: ctx.parent_session_id.clone(),
                child_session_id: ctx.child_session_id.clone(),
                launcher: ctx.launcher.clone(),
                title: ctx.title.clone(),
                child_alias: ctx.child_alias.clone(),
                cwd: ctx.cwd.clone(),
                command: Some(raw_input.to_owned()),
                origin: Some("send".to_owned()),
                gate_verdict: Some(gate_verdict),
                duration_ms: None,
                exit_code: None,
                outcome: "ok".to_owned(),
            },
        );
        // `session.command` is persisted once, by the orchestrator's
        // `record_orchestrated_command`; the broker only publishes the event.
        Ok(())
    }

    /// Records a blocked command whose gate check (`gate_child_command`) denied
    /// execution before any bytes were written to the PTY.
    pub(crate) fn record_gate_denied(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        ctx: &CommandAuditContext,
        raw_command: &str,
        origin: &str,
        reason: &str,
    ) {
        self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Command,
                repo_path: ctx.repo_path.clone(),
                parent_session_id: ctx.parent_session_id.clone(),
                child_session_id: ctx.child_session_id.clone(),
                launcher: ctx.launcher.clone(),
                title: ctx.title.clone(),
                child_alias: ctx.child_alias.clone(),
                cwd: ctx.cwd.clone(),
                command: Some(raw_command.to_owned()),
                origin: Some(origin.to_owned()),
                gate_verdict: Some(SupervisionGateVerdict::denied(reason)),
                duration_ms: None,
                exit_code: None,
                outcome: "blocked".to_owned(),
            },
        );
        // `session.command` is persisted once, by the orchestrator's
        // `record_orchestrated_command`; the broker only publishes the event.
    }

    /// Records an orchestrated child `session.spawn` with `ActorKind::Agent`
    /// and emits [`SupervisionEventKind::Spawn`].
    pub(crate) fn record_spawn(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        payload: &TerminalChildSpawnedPayload,
        gate_verdict: Option<SupervisionGateVerdict>,
    ) {
        let event = self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Spawn,
                repo_path: payload.repo_path.clone(),
                parent_session_id: payload.parent_session_id.clone(),
                child_session_id: payload.id.clone(),
                launcher: payload.launcher.clone(),
                title: payload.title.clone(),
                child_alias: payload.name.clone(),
                cwd: Some(payload.cwd.clone()),
                command: None,
                origin: Some("spawn".to_owned()),
                gate_verdict,
                duration_ms: None,
                exit_code: None,
                outcome: "ok".to_owned(),
            },
        );
        self.enqueue_ledger(&payload.repo_path, "session.spawn", event);
    }

    /// Records an orchestrated child `session.exit` with `ActorKind::Agent`,
    /// duration, and exit code, emitting [`SupervisionEventKind::Exit`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_exit(
        &self,
        state: &TerminalSessions,
        ui: Option<&dyn OrchestrateUiSink>,
        repo_path: String,
        parent_session_id: String,
        child_session_id: String,
        launcher: String,
        title: Option<String>,
        child_alias: Option<String>,
        cwd: Option<String>,
        exit_code: Option<i32>,
        duration_ms: Option<i64>,
    ) {
        let outcome = match exit_code {
            Some(0) | None => "ok",
            Some(_) => "failed",
        };
        let mut event = SupervisionEvent {
            seq: 0,
            ts_ms: now_ms(),
            kind: SupervisionEventKind::Exit,
            repo_path: repo_path.clone(),
            parent_session_id,
            child_session_id,
            launcher,
            title,
            child_alias,
            cwd,
            command: None,
            origin: Some("exit".to_owned()),
            gate_verdict: None,
            duration_ms,
            exit_code,
            outcome: outcome.to_owned(),
        };
        event.redact_in_place();
        let stored = state.record_supervision_event(event);
        if let Some(sink) = ui {
            sink.supervision_event(stored.clone());
        }
        self.enqueue_ledger(&repo_path, "session.exit", stored);
    }

    /// Records an orchestrated child close (`OrchestrateCall::Close` or cleanup)
    /// and emits [`SupervisionEventKind::Close`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_close(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        payload: &TerminalChildClosedPayload,
        launcher: String,
        title: Option<String>,
        child_alias: Option<String>,
        cwd: Option<String>,
        exit_code: Option<i32>,
        duration_ms: Option<i64>,
        already_recorded_exit: bool,
    ) {
        let outcome = match exit_code {
            Some(0) | None => "ok",
            Some(_) => "failed",
        };
        let event = self.publish_event(
            state,
            ui,
            SupervisionEvent {
                seq: 0,
                ts_ms: now_ms(),
                kind: SupervisionEventKind::Close,
                repo_path: payload.repo_path.clone(),
                parent_session_id: payload.parent_session_id.clone(),
                child_session_id: payload.id.clone(),
                launcher,
                title,
                child_alias,
                cwd,
                command: None,
                origin: Some("close".to_owned()),
                gate_verdict: None,
                duration_ms,
                exit_code,
                outcome: outcome.to_owned(),
            },
        );
        if !already_recorded_exit {
            self.enqueue_ledger(&payload.repo_path, "session.exit", event);
        }
    }

    fn publish_event(
        &self,
        state: &TerminalSessions,
        ui: &dyn OrchestrateUiSink,
        mut event: SupervisionEvent,
    ) -> SupervisionEvent {
        event.redact_in_place();
        let stored = state.record_supervision_event(event);
        ui.supervision_event(stored.clone());
        stored
    }

    #[cfg(test)]
    pub(crate) fn flush_for_test(&self) {
        if let Some(tx) = self.sender() {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx.send(LedgerJob::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(Duration::from_secs(5));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_worker_for_test(&self) -> mpsc::SyncSender<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        *self
            .block_worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(rx);
        tx
    }
}

fn persist_supervision_record(repo_path: &str, action: &'static str, event: &SupervisionEvent) {
    let address = crate::ledger::bindings::repository_address(repo_path).ok();
    let ledger_repo = address
        .as_ref()
        .map(|addr| addr.anchor.clone())
        .unwrap_or_else(|| repo_path.to_owned());
    let worktree_path = address
        .as_ref()
        .and_then(|addr| (addr.worktree != addr.anchor).then(|| addr.worktree.clone()));
    let task_id = address.and_then(|addr| {
        crate::ledger::bindings::resolve(&addr.anchor, &addr.worktree)
            .ok()
            .flatten()
    });

    let outcome = match event.outcome.as_str() {
        "blocked" => crate::ledger::Outcome::Blocked,
        "failed" => crate::ledger::Outcome::Failed,
        _ => crate::ledger::Outcome::Ok,
    };

    let object = match action {
        "session.command" => event
            .command
            .clone()
            .or_else(|| Some(event.launcher.clone())),
        _ => Some(event.launcher.clone()),
    };

    let verdict_json = event
        .gate_verdict
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());

    let detail_json = serde_json::to_string(&serde_json::json!({
        "parent_session_id": event.parent_session_id,
        "child_session_id": event.child_session_id,
        "child_alias": event.child_alias,
        "launcher": event.launcher,
        "title": event.title,
        "cwd": event.cwd,
        "origin": event.origin,
        "command": event.command,
        "gate_verdict": event.gate_verdict,
        "exit_code": event.exit_code,
        "duration_ms": event.duration_ms,
        "seq": event.seq,
    }))
    .ok();

    let _ = crate::ledger::record(crate::ledger::Draft {
        repo_path: ledger_repo,
        worktree_path,
        actor_kind: Some(crate::ledger::ActorKind::Agent),
        actor_id: Some(event.parent_session_id.clone()),
        session_id: Some(event.child_session_id.clone()),
        task_id,
        action: action.to_owned(),
        object,
        argv_json: None,
        outcome: Some(outcome),
        verdict_json,
        before_ref: None,
        after_ref: None,
        duration_ms: event.duration_ms,
        detail_json,
        event_stamp: None,
    });
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event(sid: &str, cmd: Option<&str>) -> SupervisionEvent {
        SupervisionEvent {
            seq: 0,
            ts_ms: 1_700_000_000_000,
            kind: SupervisionEventKind::Command,
            repo_path: "/tmp/repo".to_owned(),
            parent_session_id: "parent-1".to_owned(),
            child_session_id: sid.to_owned(),
            launcher: "shell".to_owned(),
            title: Some("Worker".to_owned()),
            child_alias: Some("build".to_owned()),
            cwd: Some("/tmp/repo".to_owned()),
            command: cmd.map(str::to_owned),
            origin: Some("exec".to_owned()),
            gate_verdict: Some(SupervisionGateVerdict::from_gate_result(true, None)),
            duration_ms: Some(12),
            exit_code: Some(0),
            outcome: "ok".to_owned(),
        }
    }

    #[test]
    fn replay_buffer_caps_per_session_at_512_and_redacts_secrets() {
        let buf = SupervisionReplayBuffer::new();
        for i in 0..600 {
            let cmd = format!(
                "curl -H 'Authorization: Bearer supersecret_token_{i}' https://user:hunter2@example.com/api"
            );
            buf.push(sample_event("child-a", Some(&cmd)));
        }
        assert_eq!(
            buf.len_for_session("child-a"),
            MAX_REPLAY_EVENTS_PER_SESSION
        );
        let events = buf.snapshot_after(0);
        assert_eq!(events.len(), MAX_REPLAY_EVENTS_PER_SESSION);
        // Oldest 88 events evicted; first remaining has seq 89
        assert_eq!(events.first().unwrap().seq, 89);
        assert_eq!(events.last().unwrap().seq, 600);
        for ev in &events {
            let cmd = ev.command.as_deref().unwrap_or("");
            assert!(
                !cmd.contains("supersecret_token"),
                "leaked bearer token: {cmd}"
            );
            assert!(!cmd.contains("hunter2"), "leaked url password: {cmd}");
        }
    }

    #[test]
    fn broker_burst_never_blocks_and_surfaces_drops_in_ledger_status() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().to_string_lossy().into_owned();
        let broker = OrchestrationAuditBroker::with_capacity(4);
        let release = broker.pause_worker_for_test();

        let started = std::time::Instant::now();
        for i in 0..64 {
            let mut ev = sample_event("child-burst", Some(&format!("echo {i}")));
            ev.repo_path = repo.clone();
            broker.enqueue_ledger(&repo, "session.command", ev);
        }
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(250)),
            "broker enqueue must never block on saturated queue"
        );
        assert!(
            broker.dropped_count() > 0,
            "expected bounded queue saturation to drop excess records"
        );

        let status = crate::ledger::status(&repo);
        assert!(
            status.dropped >= broker.dropped_count(),
            "LedgerStatus.dropped ({}) must surface broker drops ({})",
            status.dropped,
            broker.dropped_count()
        );

        let _ = release.send(());
        broker.flush_for_test();
    }

    #[test]
    fn broker_persists_redacted_agent_lifecycle_records_in_v1_ledger() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().to_string_lossy().into_owned();
        let broker = OrchestrationAuditBroker::with_capacity(32);

        let mut spawn_ev = sample_event("child-ledger", None);
        spawn_ev.kind = SupervisionEventKind::Spawn;
        spawn_ev.repo_path = repo.clone();
        spawn_ev.duration_ms = None;
        spawn_ev.exit_code = None;
        broker.enqueue_ledger(&repo, "session.spawn", spawn_ev);

        let synthetic_token = format!("{}_{}", "ghp", "0".repeat(36));
        let cmd_with_secret = format!("GH_TOKEN={synthetic_token} cargo test");
        let mut cmd_ev = sample_event("child-ledger", Some(&cmd_with_secret));
        cmd_ev.kind = SupervisionEventKind::CommandResult;
        cmd_ev.repo_path = repo.clone();
        cmd_ev.duration_ms = Some(345);
        cmd_ev.exit_code = Some(0);
        broker.enqueue_ledger(&repo, "session.command", cmd_ev);

        let mut exit_ev = sample_event("child-ledger", None);
        exit_ev.kind = SupervisionEventKind::Exit;
        exit_ev.repo_path = repo.clone();
        exit_ev.duration_ms = Some(900);
        exit_ev.exit_code = Some(0);
        broker.enqueue_ledger(&repo, "session.exit", exit_ev);

        broker.flush_for_test();

        let rows: Vec<_> = crate::ledger::tail(&repo, 0, 20)
            .expect("tail ledger")
            .into_iter()
            .filter(|r| r.session_id.as_deref() == Some("child-ledger"))
            .collect();
        assert_eq!(rows.len(), 3);
        let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
        assert_eq!(
            actions,
            vec!["session.spawn", "session.command", "session.exit"]
        );
        for row in &rows {
            assert_eq!(row.actor_kind, "agent");
            assert_eq!(row.actor_id.as_deref(), Some("parent-1"));
            assert_eq!(row.session_id.as_deref(), Some("child-ledger"));
        }
        let cmd_detail = rows[1].detail_json.as_deref().unwrap_or("");
        assert!(!cmd_detail.contains(&synthetic_token));
        let parsed: serde_json::Value =
            serde_json::from_str(cmd_detail).expect("valid detail_json");
        assert_eq!(parsed["parent_session_id"], "parent-1");
        assert_eq!(parsed["child_session_id"], "child-ledger");
        assert_eq!(parsed["exit_code"], 0);
        assert_eq!(parsed["gate_verdict"]["decision"], "allow");
    }

    #[test]
    fn replay_buffer_bounded_pagination_stays_within_byte_cap() {
        let buf = SupervisionReplayBuffer::new();
        for i in 0..40 {
            let cmd = format!("echo payload_{i}_{}", "x".repeat(120));
            buf.push(sample_event("child-page", Some(&cmd)));
        }
        let page_cap = 2048;
        let mut cursor = 0u64;
        let mut collected = Vec::new();
        let mut pages = 0usize;
        loop {
            let page = buf.snapshot_after_bounded(cursor, page_cap);
            if page.is_empty() {
                break;
            }
            let encoded = serde_json::to_vec(&page).expect("encode page");
            assert!(
                encoded.len() <= page_cap,
                "page size {} exceeded cap {}",
                encoded.len(),
                page_cap
            );
            cursor = page.last().unwrap().seq;
            collected.extend(page);
            pages += 1;
        }
        assert!(pages > 1, "expected multiple bounded pages");
        assert_eq!(collected.len(), 40);
        assert_eq!(collected.first().unwrap().seq, 1);
        assert_eq!(collected.last().unwrap().seq, 40);
    }
}
