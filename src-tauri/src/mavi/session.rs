//! One Mavi thread's agent process and everything the host keeps about it.
//!
//! Four threads per session, none of which can block a Tauri command:
//! - **writer** owns the child's stdin and drains a channel, so a child that
//!   stops reading never stalls the command that sent it a line;
//! - **stdout reader** splits lines (bounded) and hands them on, then waits
//!   for the process to exit;
//! - **stderr reader** keeps a bounded tail;
//! - **processor** prepares each line (`wire::prepare`), updates the session's
//!   summary, appends to the replay ring, and emits batches coalesced over
//!   [`COALESCE`].
//!
//! The ring is memory only. It is never written to disk or logged: tool
//! results are the agent's view of the person's files.

use super::wire::{self, Signal};
use super::worktree::{self, Fingerprint};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub(crate) const EVENT: &str = "mavi-event";
pub(crate) const STATUS_EVENT: &str = "mavi-status";

/// How long the processor gathers lines before it emits one batch. Streaming
/// deltas arrive many per second; one IPC event per line would make the page
/// re-render per token.
const COALESCE: Duration = Duration::from_millis(40);
const MAX_BATCH: usize = 256;
/// The replay ring's bounds. Deltas are never kept (see `wire::Prepared`), so
/// this holds hundreds of turns of finished blocks.
const RING_MAX_BYTES: usize = 24 * 1024 * 1024;
const RING_MAX_ENTRIES: usize = 20_000;
/// A line past this is discarded while it is read, never buffered whole.
const MAX_READ_LINE: usize = 32 * 1024 * 1024;
const MAX_STDERR_LINES: usize = 200;
const MAX_TOUCHED: usize = 500;
/// How long a stopped agent gets to exit before its process group is killed.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(3);
/// How often the waiter checks whether the agent has exited.
const WAIT_POLL: Duration = Duration::from_millis(50);
/// Supervisor name for every thread a Mavi session runs.
const SUBSYSTEM: &str = "mavi";
/// The longest a new turn waits for the previous turn's closing fingerprint.
const FINISH_WAIT: Duration = Duration::from_secs(25);
/// How long the exit waits for the output pipes to drain after the process
/// has been reaped.
const READER_DRAIN: Duration = Duration::from_millis(1500);
/// How long a host-initiated control request (`set_permission_mode`) waits for
/// the agent's `control_response`. Startup hooks can take >20s before stdin is
/// drained, so 30s gives the initial handshake room while late responses are
/// still reconciled on the processor thread.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// Default maximum consecutive automatic resume attempts per rate-limit stall.
pub(crate) const MAX_RATE_LIMIT_RETRIES: u32 = 3;
/// Minimum exponential backoff floor when provider omits a reset timestamp (30s).
const RATE_LIMIT_BACKOFF_FLOOR_MS: u64 = 30_000;
/// Maximum exponential backoff ceiling when provider omits a reset timestamp (15m).
const RATE_LIMIT_BACKOFF_CEILING_MS: u64 = 900_000;
/// Continuation prompt sent when auto-resume or manual "Resume now" fires.
const RATE_LIMIT_CONTINUATION_PROMPT: &str = "Continue where you left off.";
/// How long an atomic steer (`cmd_mavi_steer`) waits for an interrupted turn to
/// leave `working`/`approval` before failing with an actionable error.
const STEER_TIMEOUT: Duration = Duration::from_secs(15);

/// Something that delivers an event to the page. Tauri's `emit` in the app; a
/// collector in tests.
pub(crate) type Emit = Arc<dyn Fn(&'static str, Value) + Send + Sync>;

/// Backend agent runtime powering a Mavi thread.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MaviBackend {
    #[default]
    Claude,
    Codex,
    Acp,
}

/// Where the agent runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MaviTarget {
    Local { root: String },
    Ssh { host: String, dir: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MaviPhase {
    /// Launched; no turn has been sent yet.
    Ready,
    /// Between turns.
    Idle,
    Working,
    /// Waiting for the person to answer a permission request.
    Approval,
    /// Paused after a provider usage or rate limit; waiting for reset / auto-resume.
    RateLimited,
    /// Transient SSH transport reconnect is in progress.
    Reconnecting,
    Ended,
}

/// Host-owned rate-limit and auto-resume state exposed on [`MaviSummary`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaviRateLimit {
    /// Unix timestamp (ms) when the next automatic resume will fire, if scheduled.
    pub resume_at_ms: Option<u64>,
    /// Provider-reported quota reset timestamp (Unix ms), if known.
    pub reset_at_ms: Option<u64>,
    /// 1-based retry attempt number for the current stall (e.g. 1 of 3).
    pub attempt: u32,
    /// Maximum automatic retry attempts before failing.
    pub max_attempts: u32,
    /// Whether automatic resumption is enabled for this thread.
    pub auto_resume: bool,
    /// Optional status/reason message from the provider.
    pub message: Option<String>,
}

/// Compact context saturation and rate-limit snapshot aggregated by the local
/// host so both open and unopened background threads report live pressure
/// immediately after reload without replaying JSONL logs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MaviContextTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autocompact_threshold: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autocompact_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_utilization: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_resets_at: Option<u64>,
}

/// What the rail, the Live pulse strip and a reloaded page read without
/// replaying a thread.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaviSummary {
    pub id: String,
    #[serde(default)]
    pub backend: MaviBackend,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launcher_id: Option<String>,
    #[serde(default)]
    pub command_gated: bool,
    pub target: MaviTarget,
    pub mode: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default)]
    pub per_turn_effort_active: Option<bool>,
    pub phase: MaviPhase,
    pub conversation_id: Option<String>,
    pub pending: usize,
    pub turns: u32,
    /// Cumulative, as the agent reports it in each `result`.
    pub cost_usd: f64,
    /// Files the agent edited with its own tools, relative to the worktree
    /// root when local, in first-touched order.
    pub touched: Vec<String>,
    pub background_tasks: usize,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    pub exit: Option<String>,
    /// Ended cleanly: exit code 0, or stopped here on the person's request.
    pub exit_ok: bool,
    /// How the last turn ended: `ok`, `failed`, or `interrupted` (by the
    /// person). Lets the rail say "Failed" for a thread no page has replayed.
    pub last_turn: Option<String>,
    /// Active rate-limit cooldown metadata when `phase == MaviPhase::RateLimited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<MaviRateLimit>,
    /// True while a transient SSH transport drop is actively reconnecting.
    #[serde(default)]
    pub reconnecting: bool,
    /// Host-aggregated context saturation and rate-limit snapshot. Optional on
    /// deserialization so older persisted records remain backward compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_telemetry: Option<MaviContextTelemetry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MaviEntry {
    pub seq: u64,
    pub line: String,
    /// When this host received the line (Unix ms). The agent's own lines
    /// carry no time, and the page needs one that survives a reload to say
    /// how long a subagent or a background task has been running.
    pub at_ms: u64,
}

/// The channel a mode switch's caller waits on for its summary.
type SummaryReply = mpsc::SyncSender<Result<MaviSummary, String>>;

struct PendingModeSwitch {
    request_id: String,
    requested_mode: String,
    requested_wire: &'static str,
    tx: SummaryReply,
}

struct TurnUsageRecord {
    session_id: String,
    model: Option<String>,
    cost_nano_usd: u64,
    message_ids: Vec<String>,
    usage: crate::insights::spend::TokenUsage,
}

struct PendingModelSwitch {
    request_id: String,
    requested_model: Option<String>,
    tx: SummaryReply,
}

struct PendingEffortSwitch {
    request_id: String,
    requested_effort: String,
    tx: SummaryReply,
}

struct LineOutcome {
    entry: MaviEntry,
    kept: bool,
    control_entry: Option<MaviEntry>,
    rate_limit_entry: Option<MaviEntry>,
    dirty: bool,
    turn_ended: Option<(Option<Fingerprint>, u32)>,
    turn_usage: Option<TurnUsageRecord>,
    control_reply: Option<(SummaryReply, Result<MaviSummary, String>)>,
    schedule_rate_limit: Option<(u64, Duration)>,
}

/// Git ODB tree OIDs recorded at the start and end of one local Mavi turn.
#[derive(Debug, Clone)]
pub(crate) struct TurnTrees {
    pub start_tree_oid: String,
    pub end_tree_oid: Option<String>,
}

struct Core {
    mode: String,
    model: Option<String>,
    effort: Option<String>,
    per_turn_effort_active: Option<bool>,
    ring: VecDeque<MaviEntry>,
    ring_bytes: usize,
    next_seq: u64,
    pending: wire::Pending,
    phase: MaviPhase,
    conversation_id: Option<String>,
    turns: u32,
    cost_usd: f64,
    /// Cumulative USD cost from prior transcript history on a resumed session.
    cost_base: f64,
    /// Whether the first positive `result` has been checked for CLI-side cumulative cost.
    cost_base_checked: bool,
    /// Session total (`cost_usd`) already persisted to the ledger as `session.usage`
    /// deltas (or seeded from history on resume). The next turn's persisted delta is
    /// `cost_usd - cost_persisted_usd`, so resumes, `cost_base` resets and Codex
    /// `mavi_codex_usage` updates all yield the right per-turn amount.
    cost_persisted_usd: f64,
    touched: Vec<String>,
    background: HashSet<String>,
    /// The worktree's fingerprint when the running turn was sent.
    baseline: Option<Fingerprint>,
    /// Per-turn Git ODB tree OIDs for local sessions (`turn -> (start_tree_oid, end_tree_oid)`).
    turn_trees: HashMap<u32, TurnTrees>,
    /// The thread's remote directory is outside Git, so its turns have no
    /// fingerprint by design: no "not tracked" note each turn.
    no_repo: bool,
    last_activity_ms: u64,
    exit: Option<String>,
    stderr_tail: VecDeque<String>,
    interrupts: u64,
    mode_requests: u64,
    model_requests: u64,
    effort_requests: u64,
    pending_mode_switch: Option<PendingModeSwitch>,
    pending_model_switch: Option<PendingModelSwitch>,
    pending_effort_switch: Option<PendingEffortSwitch>,
    /// `stop` was called: a signal exit is then the one this host sent.
    stopped: bool,
    exit_ok: bool,
    /// An interrupt was sent during the running turn.
    interrupting: bool,
    /// The turn-end fingerprint is being taken; a new turn waits for it, so
    /// none of its edits are counted in the turn that just ended.
    finishing: bool,
    /// Transient SSH transport reconnect is in progress (phase stays non-Ended).
    reconnecting: bool,
    last_turn: Option<String>,
    /// Last model name observed on an assistant/init line during this session.
    last_model: Option<String>,
    /// Assistant `message.id`s observed during the current turn, drained on `TurnEnded`
    /// so persisted Mavi spend rows deduplicate cleanly against transcript rows.
    turn_message_ids: Vec<String>,
    /// Every `result` this process has sent, including turns Claude Code
    /// started itself (a background task reporting back), which never pass
    /// through `Working`. The notifier counts them (`super::alerts::step`).
    turn_ends: u64,
    /// Active rate-limit pause metadata, if paused on a provider limit.
    rate_limit: Option<MaviRateLimit>,
    /// Consecutive automatic retry attempts already dispatched during this stall.
    rate_limit_attempts: u32,
    /// Whether automatic resumption is enabled for this session (default `true`).
    auto_resume_enabled: bool,
    /// Monotonic generation token for the active auto-resume timer.
    rate_limit_gen: u64,
    /// Host-aggregated context window and rate-limit telemetry.
    context_telemetry: Option<MaviContextTelemetry>,
    /// An atomic `cmd_mavi_steer` operation is currently interrupting and
    /// waiting to dispatch a priority prompt.
    steering: bool,
    /// Set when `core.cost_usd` meets or exceeds the armed per-session spend cap.
    spend_cap_tripped: Option<String>,
}

/// Per-session spend cap check for a live Mavi thread. Honors the same
/// session-scoped waivers the hook gate does (snoozes and temporary cap
/// raises granted from the Live Spend HUD), keyed by the thread's
/// conversation id when one is known.
fn session_spend_cap_refusal(
    cost_usd: f64,
    conversation_id: Option<&str>,
    breakers: &crate::insights::spend::SpendBreakerConfig,
) -> Option<String> {
    if !breakers.enabled {
        return None;
    }
    let cap = breakers.session_cap_usd?;
    if !(cap > 0.0 && cost_usd >= cap) {
        return None;
    }
    let sid = conversation_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mavi-session");
    let row = crate::insights::spend::SessionSpendRow {
        session_id: sid.to_string(),
        agent_kind: "mavi".to_string(),
        model: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cost_usd,
        cost_nano_usd: 0,
        tripped: false,
        last_activity_ts: String::new(),
        last_turn_context_tokens: 0,
    };
    let status = crate::insights::spend::evaluate_breakers(breakers, 0.0, &[row], Some(sid));
    if status.tripped_sessions.is_empty() {
        return None;
    }
    Some(format!(
        "spend_breaker_tripped: Session spend (${cost_usd:.2}) reached the ${cap:.2} per-session AI spend circuit breaker cap. Waive this session from the Live Spend HUD or adjust caps in Settings to resume."
    ))
}

/// Builds a fresh `Command` to re-establish a dropped SSH session, passing the
/// observed `conversation_id` (when known) so `--resume` continues the thread,
/// and the thread's current mode, model, and effort (`Core::{mode,model,effort}`,
/// which live control requests may have changed since start) so the relaunched
/// agent runs with the latest settings.
pub(crate) type ReconnectFactory = Arc<
    dyn Fn(Option<&str>, &str, Option<&str>, Option<&str>) -> Result<Command, String> + Send + Sync,
>;

/// Bounded auto-reconnect policy for transient transport drops (e.g. Mavi SSH
/// over VPN/sleep-wake).
#[derive(Clone)]
pub(crate) struct ReconnectPolicy {
    pub delays: Vec<Duration>,
    /// Minimum child uptime before consecutive reconnect attempts reset to 0.
    pub stable_after: Duration,
    pub factory: ReconnectFactory,
}

pub(crate) struct Session {
    pub id: String,
    pub backend: MaviBackend,
    pub launcher_id: Option<String>,
    pub command_gated: bool,
    pub target: MaviTarget,
    pub started_at_ms: u64,
    /// Stable key for the local Mavi transcript archive (Codex / ACP).
    archive_key: Mutex<Option<String>>,
    /// The agent while it is unreaped. The waiter takes it out when it reaps
    /// it; until then a stop or a kill reaches it through `registration`,
    /// never through a pid that could already name another process.
    child: Arc<Mutex<Option<Child>>>,
    /// The agent's entry in `procguard`'s registry: its group kill, and the
    /// sweep that stops it if GitPulse exits first.
    registration: Arc<Mutex<Option<Arc<crate::procguard::Registration>>>>,
    /// Set once [`Session::stop`] is called so reconnect loops abort promptly.
    stopped: Arc<std::sync::atomic::AtomicBool>,
    /// Set once the process has been reaped for good.
    exited: Arc<std::sync::atomic::AtomicBool>,
    /// Set once any attachment has been staged onto the remote SSH host.
    staged_remote: Arc<std::sync::atomic::AtomicBool>,
    /// Ensures best-effort remote staging cleanup runs at most once per session.
    staged_cleanup_started: Arc<std::sync::atomic::AtomicBool>,
    /// Monotonic counter for unique staged attachment filename prefixes.
    stage_seq: Arc<std::sync::atomic::AtomicU64>,
    /// The conversation this session was started to resume, for the
    /// one-process-per-conversation check before its `init` line arrives.
    pub resumed: Option<String>,
    /// The page's stable thread key (used as the disk replay cache key).
    thread_key: Mutex<Option<String>>,
    events: Mutex<Option<mpsc::Sender<Msg>>>,
    stdin: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    backend_ctrl: Mutex<Option<tokio::sync::mpsc::UnboundedSender<super::codex::BackendControl>>>,
    core: Mutex<Core>,
    /// Notified whenever `core.phase` changes (e.g. `Working -> Idle` or `Ended`)
    /// so atomic steering wakes immediately without polling.
    phase_cv: Condvar,
    /// What this thread last told the notification hub it stands asking for
    /// (`super::alerts`). Its own lock, taken before `core` and held while
    /// offering, so the hub hears status changes in the order they happened.
    alert: Mutex<super::alerts::Tracker>,
    /// Condvar pair waking any sleeping auto-resume timer thread on cancellation or exit.
    rate_limit_wake: Arc<(Mutex<u64>, Condvar)>,
    #[cfg(test)]
    rate_limit_test_delay_ms: Mutex<Option<u64>>,
    emit: Emit,
}

pub(crate) enum Msg {
    Line(String),
    Stderr(String),
    /// A host line (`mavi_*`), sent through the processor so its sequence
    /// number is never ahead of lines still waiting in a batch.
    Note(String),
    /// A transient SSH transport drop occurred; waiting to reconnect.
    Reconnecting {
        attempt: usize,
        max: usize,
    },
    /// A transient SSH transport drop recovered with a new child process.
    Reconnected {
        attempt: usize,
    },
    /// Answered on its sender once the processor has taken everything sent
    /// before it.
    Drained(mpsc::Sender<()>),
    /// How the process ended, and whether it exited with code 0.
    Exit((String, bool)),
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Session {
    /// Starts `command` and the threads that serve it. Its tests drive a
    /// shell script, so they run on unix only.
    #[cfg(all(test, unix))]
    pub(crate) fn spawn(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        command: Command,
        emit: Emit,
        history: super::history::History,
    ) -> Result<Arc<Session>, String> {
        Self::spawn_with_reconnect(id, target, mode, model, None, command, emit, history, None)
    }

    /// Starts `command` with an optional bounded auto-reconnect policy for
    /// transient SSH transport disconnects.
    #[cfg(all(test, unix))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_reconnect(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        effort: Option<String>,
        command: Command,
        emit: Emit,
        history: super::history::History,
        reconnect: Option<ReconnectPolicy>,
    ) -> Result<Arc<Session>, String> {
        let command_gated = matches!(target, MaviTarget::Local { .. });
        Self::spawn_with_gate(
            id,
            target,
            mode,
            model,
            effort,
            command,
            emit,
            history,
            reconnect,
            command_gated,
        )
    }

    /// Starts `command` with an optional bounded auto-reconnect policy and
    /// explicit command-gate status.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_gate(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        effort: Option<String>,
        mut command: Command,
        emit: Emit,
        history: super::history::History,
        reconnect: Option<ReconnectPolicy>,
        command_gated: bool,
    ) -> Result<Arc<Session>, String> {
        let resumed = history.resumed.clone();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // `procguard::spawn` puts the agent in its own process group (so a
        // stop also stops the shells and background tasks it started), admits
        // its directory, and registers it for the exit sweep.
        let (mut child, registration) = crate::procguard::spawn(
            &mut command,
            "mavi agent",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| format!("Could not start the agent: {e}"))?;
        let stdin = child.stdin.take().ok_or("The agent has no input pipe.")?;
        let stdout = child.stdout.take().ok_or("The agent has no output pipe.")?;
        let stderr = child.stderr.take();
        let now = now_ms();
        let (stdin_tx, stdin_rx) = mpsc::channel::<String>();
        let reg_arc = Arc::new(registration);
        let session = Arc::new(Session {
            id,
            backend: MaviBackend::Claude,
            launcher_id: None,
            command_gated,
            target,
            started_at_ms: now,
            archive_key: Mutex::new(None),
            child: Arc::new(Mutex::new(None)),
            registration: Arc::new(Mutex::new(Some(Arc::clone(&reg_arc)))),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            exited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            staged_remote: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            staged_cleanup_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            stage_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            resumed,
            thread_key: Mutex::new(None),
            events: Mutex::new(None),
            stdin: Arc::new(Mutex::new(Some(stdin_tx))),
            backend_ctrl: Mutex::new(None),
            core: Mutex::new(Core {
                mode,
                model,
                effort,
                per_turn_effort_active: None,
                ring: VecDeque::new(),
                ring_bytes: 0,
                next_seq: 1,
                pending: wire::Pending::default(),
                phase: MaviPhase::Ready,
                conversation_id: None,
                turns: 0,
                cost_usd: 0.0,
                cost_base: 0.0,
                cost_base_checked: false,
                cost_persisted_usd: 0.0,
                touched: Vec::new(),
                background: HashSet::new(),
                baseline: None,
                turn_trees: HashMap::new(),
                no_repo: false,
                last_activity_ms: now,
                exit: None,
                stderr_tail: VecDeque::new(),
                interrupts: 0,
                mode_requests: 0,
                model_requests: 0,
                effort_requests: 0,
                pending_mode_switch: None,
                pending_model_switch: None,
                pending_effort_switch: None,
                stopped: false,
                exit_ok: false,
                interrupting: false,
                finishing: false,
                reconnecting: false,
                last_turn: None,
                last_model: None,
                turn_message_ids: Vec::new(),
                turn_ends: 0,
                rate_limit: None,
                rate_limit_attempts: 0,
                auto_resume_enabled: true,
                rate_limit_gen: 0,
                context_telemetry: None,
                steering: false,
                spend_cap_tripped: None,
            }),
            phase_cv: Condvar::new(),
            alert: Mutex::new(super::alerts::Tracker::default()),
            rate_limit_wake: Arc::new((Mutex::new(0), Condvar::new())),
            #[cfg(test)]
            rate_limit_test_delay_ms: Mutex::new(None),
            emit,
        });
        // Earlier turns of a resumed conversation go first in the ring, so a
        // page replays them like any other lines, and the next turn continues
        // their numbering.
        {
            let mut core = session.core.lock().unwrap_or_else(|p| p.into_inner());
            core.turns = history.turns;
            if history.cost_usd.is_finite() && history.cost_usd > 0.0 {
                core.cost_usd = history.cost_usd;
                core.cost_base = history.cost_usd;
                core.cost_persisted_usd = history.cost_usd;
            }
            for line in history.lines {
                Self::push(&mut core, line, true);
            }
        }

        let (tx, rx) = mpsc::channel::<Msg>();
        *session.events.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx.clone());
        let (readers, done_rx) = Self::attach_pipes(stdin, stdin_rx, stdout, stderr, &tx)?;
        *session.child.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);

        let wait_session = Arc::clone(&session);
        let wait_tx = tx.clone();
        crate::supervisor::spawn_one_of_many("mavi-wait", SUBSYSTEM, move || {
            wait_session.wait_loop(wait_tx, readers, done_rx, reg_arc, reconnect);
        })
        .map_err(|e| e.to_string())?;
        drop(tx);
        let processor = Arc::clone(&session);
        crate::supervisor::spawn_one_of_many("mavi-events", SUBSYSTEM, move || {
            processor.process(rx)
        })
        .map_err(|e| e.to_string())?;
        Ok(session)
    }

    /// Starts a Mavi session backed by `CodexAppServerClient` (`MaviBackend::Codex`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_codex(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        config: crate::remote::codex_app_server::CodexLaunchConfig,
        transport: super::codex::CodexTransport,
        emit: Emit,
        history: super::history::History,
        archive_key: Option<String>,
    ) -> Result<Arc<Session>, String> {
        let resumed = history.resumed.clone();
        let (ctrl_tx, ctrl_rx) =
            tokio::sync::mpsc::unbounded_channel::<super::codex::BackendControl>();
        let (session, msg_tx) = Self::new_backend_session(
            id,
            MaviBackend::Codex,
            None,
            target,
            mode.clone(),
            model.clone(),
            emit,
            history,
            archive_key,
            ctrl_tx,
        )?;
        super::codex::spawn_codex_driver(config, transport, mode, model, resumed, msg_tx, ctrl_rx)?;
        Ok(session)
    }

    /// Starts a Mavi session backed by `AcpClient` (`MaviBackend::Acp`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_acp(
        id: String,
        launcher_id: Option<String>,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        config: crate::acp::AcpLaunchConfig,
        transport: super::codex::AcpTransport,
        cwd: String,
        emit: Emit,
        history: super::history::History,
        archive_key: Option<String>,
    ) -> Result<Arc<Session>, String> {
        let (ctrl_tx, ctrl_rx) =
            tokio::sync::mpsc::unbounded_channel::<super::codex::BackendControl>();
        let (session, msg_tx) = Self::new_backend_session(
            id,
            MaviBackend::Acp,
            launcher_id,
            target,
            mode.clone(),
            model.clone(),
            emit,
            history,
            archive_key,
            ctrl_tx,
        )?;
        super::codex::spawn_acp_driver(config, transport, mode, cwd, model, msg_tx, ctrl_rx)?;
        Ok(session)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_backend_session(
        id: String,
        backend: MaviBackend,
        launcher_id: Option<String>,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        emit: Emit,
        history: super::history::History,
        archive_key: Option<String>,
        ctrl_tx: tokio::sync::mpsc::UnboundedSender<super::codex::BackendControl>,
    ) -> Result<(Arc<Session>, mpsc::Sender<Msg>), String> {
        let now = now_ms();
        let resumed = history.resumed.clone();
        let session = Arc::new(Session {
            id,
            backend,
            launcher_id,
            command_gated: false,
            target,
            started_at_ms: now,
            archive_key: Mutex::new(archive_key),
            child: Arc::new(Mutex::new(None)),
            registration: Arc::new(Mutex::new(None)),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            exited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            staged_remote: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            staged_cleanup_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            stage_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            resumed,
            thread_key: Mutex::new(None),
            events: Mutex::new(None),
            stdin: Arc::new(Mutex::new(None)),
            backend_ctrl: Mutex::new(Some(ctrl_tx)),
            core: Mutex::new(Core {
                mode,
                model,
                effort: None,
                per_turn_effort_active: None,
                ring: VecDeque::new(),
                ring_bytes: 0,
                next_seq: 1,
                pending: wire::Pending::default(),
                phase: MaviPhase::Ready,
                conversation_id: None,
                turns: 0,
                cost_usd: 0.0,
                cost_base: 0.0,
                cost_base_checked: false,
                cost_persisted_usd: 0.0,
                touched: Vec::new(),
                background: HashSet::new(),
                baseline: None,
                turn_trees: HashMap::new(),
                no_repo: false,
                last_activity_ms: now,
                exit: None,
                stderr_tail: VecDeque::new(),
                interrupts: 0,
                mode_requests: 0,
                model_requests: 0,
                effort_requests: 0,
                pending_mode_switch: None,
                pending_model_switch: None,
                pending_effort_switch: None,
                stopped: false,
                exit_ok: false,
                interrupting: false,
                finishing: false,
                reconnecting: false,
                last_turn: None,
                last_model: None,
                turn_message_ids: Vec::new(),
                turn_ends: 0,
                rate_limit: None,
                rate_limit_attempts: 0,
                auto_resume_enabled: true,
                rate_limit_gen: 0,
                context_telemetry: None,
                steering: false,
                spend_cap_tripped: None,
            }),
            phase_cv: Condvar::new(),
            alert: Mutex::new(super::alerts::Tracker::default()),
            rate_limit_wake: Arc::new((Mutex::new(0), Condvar::new())),
            #[cfg(test)]
            rate_limit_test_delay_ms: Mutex::new(None),
            emit,
        });
        {
            let mut core = session.core.lock().unwrap_or_else(|p| p.into_inner());
            core.turns = history.turns;
            if history.cost_usd.is_finite() && history.cost_usd > 0.0 {
                core.cost_usd = history.cost_usd;
                core.cost_base = history.cost_usd;
                core.cost_persisted_usd = history.cost_usd;
            }
            for line in history.lines {
                Self::push(&mut core, line, true);
            }
        }
        let (tx, rx) = mpsc::channel::<Msg>();
        *session.events.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx.clone());
        let processor = Arc::clone(&session);
        crate::supervisor::spawn_one_of_many("mavi-events", SUBSYSTEM, move || {
            processor.process(rx)
        })
        .map_err(|e| e.to_string())?;
        Ok((session, tx))
    }

    fn attach_pipes(
        mut stdin: std::process::ChildStdin,
        stdin_rx: mpsc::Receiver<String>,
        stdout: std::process::ChildStdout,
        stderr: Option<std::process::ChildStderr>,
        tx: &mpsc::Sender<Msg>,
    ) -> Result<(usize, mpsc::Receiver<()>), String> {
        crate::supervisor::spawn_one_of_many("mavi-stdin", SUBSYSTEM, move || {
            for line in stdin_rx {
                if stdin.write_all(line.as_bytes()).is_err()
                    || stdin.write_all(b"\n").is_err()
                    || stdin.flush().is_err()
                {
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;

        let (done_tx, done_rx) = mpsc::channel::<()>();
        let out_tx = tx.clone();
        let out_done = done_tx.clone();
        crate::supervisor::spawn_one_of_many("mavi-stdout", SUBSYSTEM, move || {
            read_lines(stdout, |line| {
                let _ = out_tx.send(Msg::Line(line));
            });
            let _ = out_done.send(());
        })
        .map_err(|e| e.to_string())?;
        let readers = if let Some(stderr) = stderr {
            let err_tx = tx.clone();
            let err_done = done_tx.clone();
            crate::supervisor::spawn_one_of_many("mavi-stderr", SUBSYSTEM, move || {
                read_lines(stderr, |line| {
                    let _ = err_tx.send(Msg::Stderr(line));
                });
                let _ = err_done.send(());
            })
            .map_err(|e| e.to_string())?;
            2
        } else {
            1
        };
        drop(done_tx);
        Ok((readers, done_rx))
    }

    fn wait_loop(
        &self,
        wait_tx: mpsc::Sender<Msg>,
        mut readers: usize,
        mut done_rx: mpsc::Receiver<()>,
        mut current_reg: Arc<crate::procguard::Registration>,
        reconnect: Option<ReconnectPolicy>,
    ) {
        let mut attempts = 0usize;
        let mut ssh_supervisor = crate::runner::transport::supervisor::MachineSupervisor::new(
            "mavi-ssh",
            crate::runner::transport::RemotePosture::Ungated,
            0,
        );
        ssh_supervisor.on_connected(0);
        let mut spawned_at = std::time::Instant::now();
        loop {
            let reaped = reap(&self.child, &current_reg);
            let lived = spawned_at.elapsed();
            let deadline = std::time::Instant::now() + READER_DRAIN;
            for _ in 0..readers {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if done_rx.recv_timeout(left).is_err() {
                    break;
                }
            }
            let (exit_code, exit_pair) = match reaped {
                Ok(status) => (status.code(), (describe_exit(status), status.success())),
                Err(e) => (None, (format!("could not be waited on: {e}"), false)),
            };

            if reconnect
                .as_ref()
                .is_some_and(|policy| lived >= policy.stable_after)
            {
                attempts = 0;
            }

            let should_retry = reconnect.as_ref().is_some_and(|policy| {
                !self.stopped.load(std::sync::atomic::Ordering::Acquire)
                    && attempts < policy.delays.len()
                    && {
                        // The readers hand each line to the processor, and the
                        // processor is what files stderr in `stderr_tail`.
                        // They have finished, but their last lines may still be
                        // queued behind a batch it is emitting, and a refusal
                        // ssh printed as it exited would then read as a dropped
                        // connection. Wait until it has taken everything sent
                        // so far. Bounded like the reader wait above, and like
                        // it this promises nothing once the bound has passed.
                        let (taken_tx, taken_rx) = mpsc::channel();
                        if wait_tx.send(Msg::Drained(taken_tx)).is_ok() {
                            let _ = taken_rx.recv_timeout(READER_DRAIN);
                        }
                        let tail: Vec<String> = self
                            .core
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .stderr_tail
                            .iter()
                            .cloned()
                            .collect();
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        super::ssh::evaluate_mavi_ssh_disconnect(
                            &mut ssh_supervisor,
                            exit_code,
                            &tail,
                            now_ms,
                        )
                        .is_some_and(|decision| {
                            decision.state
                                == crate::runner::transport::supervisor::MachineConnectionState::Unreachable
                                && decision.next_retry_in.is_some()
                        })
                    }
            });

            if !should_retry {
                self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = wait_tx.send(Msg::Exit(exit_pair));
                return;
            }

            let policy = reconnect.as_ref().expect("checked");
            // Retry loop: sleep through bounded backoff slices, rebuild the SSH
            // command (passing observed conversation_id when available), and
            // attach fresh child pipes without leaving MaviPhase::Ended.
            loop {
                if self.stopped.load(std::sync::atomic::Ordering::Acquire)
                    || attempts >= policy.delays.len()
                {
                    self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = wait_tx.send(Msg::Exit(exit_pair));
                    return;
                }
                let delay = policy.delays[attempts];
                attempts += 1;
                let _ = wait_tx.send(Msg::Reconnecting {
                    attempt: attempts,
                    max: policy.delays.len(),
                });
                let sleep_until = std::time::Instant::now() + delay;
                while std::time::Instant::now() < sleep_until {
                    if self.stopped.load(std::sync::atomic::Ordering::Acquire) {
                        self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                        let _ = wait_tx.send(Msg::Exit(("stopped".into(), false)));
                        return;
                    }
                    let left = sleep_until.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(left.min(Duration::from_millis(25)));
                }
                if self.stopped.load(std::sync::atomic::Ordering::Acquire) {
                    self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = wait_tx.send(Msg::Exit(("stopped".into(), false)));
                    return;
                }
                let (conv_id, current_mode, current_model, current_effort) = {
                    let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                    (
                        core.conversation_id.clone(),
                        core.mode.clone(),
                        core.model.clone(),
                        core.effort.clone(),
                    )
                };
                let mut command = match (policy.factory)(
                    conv_id.as_deref(),
                    &current_mode,
                    current_model.as_deref(),
                    current_effort.as_deref(),
                ) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        log::warn!(target: "mavi", "SSH reconnect command build failed: {err}");
                        continue;
                    }
                };
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let (mut new_child, new_reg) = match crate::procguard::spawn(
                    &mut command,
                    "mavi agent",
                    crate::procguard::Ownership::Owned,
                ) {
                    Ok(spawned) => spawned,
                    Err(err) => {
                        log::warn!(target: "mavi", "SSH reconnect spawn failed: {err}");
                        continue;
                    }
                };
                let Some(new_stdin) = new_child.stdin.take() else {
                    continue;
                };
                let Some(new_stdout) = new_child.stdout.take() else {
                    continue;
                };
                let new_stderr = new_child.stderr.take();
                let (new_stdin_tx, new_stdin_rx) = mpsc::channel::<String>();
                match Self::attach_pipes(new_stdin, new_stdin_rx, new_stdout, new_stderr, &wait_tx)
                {
                    Ok((new_readers, new_done_rx)) => {
                        let new_reg_arc = Arc::new(new_reg);
                        *self.registration.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(Arc::clone(&new_reg_arc));
                        *self.child.lock().unwrap_or_else(|p| p.into_inner()) = Some(new_child);
                        *self.stdin.lock().unwrap_or_else(|p| p.into_inner()) = Some(new_stdin_tx);
                        readers = new_readers;
                        done_rx = new_done_rx;
                        current_reg = new_reg_arc;
                        spawned_at = std::time::Instant::now();
                        let _ = wait_tx.send(Msg::Reconnected { attempt: attempts });
                        break;
                    }
                    Err(err) => {
                        log::warn!(target: "mavi", "SSH reconnect pipe setup failed: {err}");
                        continue;
                    }
                }
            }
        }
    }

    pub(crate) fn summary(&self) -> MaviSummary {
        let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
        self.summary_of(&core)
    }

    fn summary_of(&self, core: &Core) -> MaviSummary {
        MaviSummary {
            id: self.id.clone(),
            backend: self.backend,
            launcher_id: self.launcher_id.clone(),
            command_gated: self.command_gated,
            target: self.target.clone(),
            mode: core.mode.clone(),
            model: core.model.clone(),
            effort: core.effort.clone(),
            per_turn_effort_active: core.per_turn_effort_active,
            phase: core.phase,
            conversation_id: core.conversation_id.clone(),
            pending: core.pending.len(),
            turns: core.turns,
            cost_usd: core.cost_usd,
            touched: core.touched.clone(),
            background_tasks: core.background.len(),
            started_at_ms: self.started_at_ms,
            last_activity_ms: core.last_activity_ms,
            exit: core.exit.clone(),
            exit_ok: core.exit_ok,
            last_turn: core.last_turn.clone(),
            rate_limit: core.rate_limit.clone(),
            reconnecting: core.reconnecting,
            context_telemetry: core.context_telemetry.clone(),
        }
    }

    pub(crate) fn set_thread_key(&self, key: Option<String>) {
        *self.thread_key.lock().unwrap_or_else(|p| p.into_inner()) = key
            .map(|k| k.trim().to_owned())
            .filter(|k| super::cache::valid_thread_key(k));
    }

    /// Snapshots the session's replay ring to `<config dir>/mavi-cache/<thread_key>.jsonl`.
    pub(crate) fn persist_cache(&self) {
        let Some(key) = self
            .thread_key
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return;
        };
        let (conversation_id, turns, entries) = {
            let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            let entries: Vec<MaviEntry> = core.ring.iter().cloned().collect();
            (core.conversation_id.clone(), core.turns, entries)
        };
        if let Err(err) =
            super::cache::save_snapshot(&key, conversation_id.as_deref(), turns, &entries)
        {
            log::warn!(target: "mavi", "Could not persist Mavi replay cache for {key}: {err}");
        }
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))] // called by Unix-only tests
    pub(crate) fn persist_cache_in(&self, dir: &std::path::Path) -> Result<(), String> {
        let Some(key) = self
            .thread_key
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return Ok(());
        };
        let (conversation_id, turns, entries) = {
            let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            let entries: Vec<MaviEntry> = core.ring.iter().cloned().collect();
            (core.conversation_id.clone(), core.turns, entries)
        };
        super::cache::save_snapshot_in(
            dir,
            &key,
            conversation_id.as_deref(),
            turns,
            &entries,
            super::cache::MAX_THREAD_CACHE_BYTES,
            super::cache::MAX_CACHED_THREADS,
            super::cache::MAX_TOTAL_CACHE_BYTES,
        )
    }

    fn drain_processor(&self) {
        let sender = self
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(tx) = sender {
            let (taken_tx, taken_rx) = mpsc::channel();
            if tx.send(Msg::Drained(taken_tx)).is_ok() {
                let _ = taken_rx.recv_timeout(Duration::from_millis(500));
            }
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.summary().phase != MaviPhase::Ended
    }

    /// Entries after `after`, oldest first, plus the next sequence number.
    pub(crate) fn replay(&self, after: u64) -> (Vec<MaviEntry>, u64) {
        let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
        let entries = core
            .ring
            .iter()
            .filter(|e| e.seq > after)
            .cloned()
            .collect();
        (entries, core.next_seq)
    }

    fn push(core: &mut Core, line: String, keep: bool) -> MaviEntry {
        let entry = MaviEntry {
            seq: core.next_seq,
            line,
            at_ms: now_ms(),
        };
        core.next_seq += 1;
        if keep {
            core.ring_bytes += entry.line.len();
            core.ring.push_back(entry.clone());
            while core.ring_bytes > RING_MAX_BYTES || core.ring.len() > RING_MAX_ENTRIES {
                match core.ring.pop_front() {
                    Some(old) => core.ring_bytes -= old.line.len(),
                    None => break,
                }
            }
        }
        entry
    }

    fn emit_entries(&self, entries: Vec<MaviEntry>) {
        if !entries.is_empty() {
            (self.emit)(EVENT, json!({"id": self.id, "entries": entries}));
        }
    }

    fn emit_status(&self) {
        let summary = {
            let mut told = self.alert.lock().unwrap_or_else(|p| p.into_inner());
            let (summary, questions_only, turn_ends) = {
                let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                (
                    self.summary_of(&core),
                    core.pending.questions_only(),
                    core.turn_ends,
                )
            };
            let (next, event) = super::alerts::step(*told, &summary, questions_only, turn_ends);
            *told = next;
            if let Some(event) = event {
                super::alerts::offer(&summary, event);
            }
            summary
        };
        (self.emit)(
            STATUS_EVENT,
            serde_json::to_value(summary).unwrap_or(Value::Null),
        );
    }

    /// Adds a host line (a `mavi_*` marker). It goes through the processor,
    /// so it is numbered and emitted after every agent line received before
    /// it; once the processor has stopped (after the exit) it is pushed and
    /// emitted here.
    fn note(&self, kind: &str, fields: Value) {
        let line = wire::synthetic(kind, fields);
        let sender = self
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let line = match sender {
            Some(tx) => match tx.send(Msg::Note(line)) {
                Ok(()) => return,
                Err(mpsc::SendError(Msg::Note(line))) => line,
                Err(_) => return,
            },
            None => line,
        };
        let entry = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            Self::push(&mut core, line, true)
        };
        self.emit_entries(vec![entry]);
    }

    fn write(&self, line: String) -> Result<(), String> {
        let guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(line)
                .map_err(|_| "The agent is no longer reading input.".to_string()),
            None => Err("The agent has ended.".into()),
        }
    }

    fn has_backend_ctrl(&self) -> bool {
        self.backend != MaviBackend::Claude
    }

    fn send_backend(&self, cmd: super::codex::BackendControl) -> Result<(), String> {
        let guard = self.backend_ctrl.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(cmd)
                .map_err(|_| "The agent backend has ended.".to_string()),
            None => Err("The agent has ended.".into()),
        }
    }

    /// Sends one user turn. The turn's baseline fingerprint is taken first, so
    /// it describes the worktree before the agent could touch it.
    #[allow(dead_code)]
    pub(crate) fn send(&self, text: &str) -> Result<u64, String> {
        self.send_with_attachments(text, &[])
    }

    /// Sends one user turn with optional file/image attachments.
    pub(crate) fn send_with_attachments(
        &self,
        text: &str,
        attachments: &[wire::MaviAttachmentInput],
    ) -> Result<u64, String> {
        self.send_with_attachments_inner(text, attachments, false)
    }

    fn send_with_attachments_inner(
        &self,
        text: &str,
        attachments: &[wire::MaviAttachmentInput],
        allow_during_steer: bool,
    ) -> Result<u64, String> {
        // A Codex or ACP backend takes a turn as text only: refuse attachments
        // rather than send the turn without them.
        if self.has_backend_ctrl() && !attachments.is_empty() {
            return Err(
                "Attachments reach only Claude threads; this thread's agent cannot receive them."
                    .into(),
            );
        }
        let (line, timeline_attachments) = match &self.target {
            MaviTarget::Local { root } => {
                wire::user_message_with_attachments(text, attachments, Some(root.as_str()))?
            }
            MaviTarget::Ssh { host, .. } => {
                if !attachments.is_empty() {
                    // Reject early before staging files over SSH if the session
                    // cannot accept a turn right now.
                    {
                        let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        match core.phase {
                            MaviPhase::Ended => {
                                return Err(
                                    "The agent has ended. Start or resume the thread.".into()
                                )
                            }
                            MaviPhase::Working | MaviPhase::Approval => {
                                return Err(
                                    "A turn is still running; send this when it ends.".into()
                                )
                            }
                            MaviPhase::RateLimited => {
                                return Err(
                                    "This thread is paused for a usage limit; wait for auto-resume or click Resume now."
                                        .into(),
                                )
                            }
                            MaviPhase::Reconnecting => {
                                return Err(
                                    "Reconnecting SSH session; try again in a moment.".into()
                                )
                            }
                            MaviPhase::Ready | MaviPhase::Idle => {
                                if core.reconnecting {
                                    return Err(
                                        "Reconnecting SSH session; try again in a moment.".into()
                                    );
                                }
                            }
                        }
                    }
                    let plan = wire::plan_remote_staging(
                        attachments,
                        super::ssh::MAX_STAGED_FILE_BYTES,
                        super::ssh::MAX_STAGED_TURN_BYTES,
                    )?;
                    let mut staged = std::collections::HashMap::with_capacity(plan.len());
                    for item in plan {
                        let seq = self
                            .stage_seq
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let prefix = format!("a{seq}");
                        let (remote_path, size_bytes) = match &item.source {
                            wire::RemoteStageSource::LocalFile(local_path) => {
                                super::ssh::stage_file(
                                    host,
                                    &self.id,
                                    std::path::Path::new(local_path),
                                    &item.name,
                                    &prefix,
                                    super::ssh::STAGE_DEADLINE,
                                )?
                            }
                            wire::RemoteStageSource::Bytes(bytes) => super::ssh::stage_bytes(
                                host,
                                &self.id,
                                bytes,
                                &item.name,
                                &prefix,
                                super::ssh::STAGE_DEADLINE,
                            )?,
                        };
                        self.staged_remote
                            .store(true, std::sync::atomic::Ordering::Release);
                        staged.insert(
                            item.index,
                            wire::StagedRemoteAttachment {
                                remote_path,
                                kind: item.kind,
                                mime_type: item.mime_type,
                                size_bytes: Some(size_bytes),
                                warning: item.warning,
                            },
                        );
                    }
                    wire::user_message_with_attachments_remote(text, attachments, &staged)?
                } else {
                    wire::user_message_with_attachments(text, attachments, None)?
                }
            }
        };
        let started = std::time::Instant::now();
        loop {
            let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.steering && !allow_during_steer {
                return Err("A priority steer is in progress; try again in a moment.".into());
            }
            match core.phase {
                MaviPhase::Ended => {
                    return Err("The agent has ended. Start or resume the thread.".into())
                }
                MaviPhase::Working | MaviPhase::Approval => {
                    return Err("A turn is still running; send this when it ends.".into())
                }
                MaviPhase::RateLimited => {
                    return Err(
                        "This thread is paused for a usage limit; wait for auto-resume or click Resume now."
                            .into(),
                    )
                }
                MaviPhase::Reconnecting => {
                    return Err("Reconnecting SSH session; try again in a moment.".into());
                }
                MaviPhase::Ready | MaviPhase::Idle => {
                    if core.reconnecting {
                        return Err("Reconnecting SSH session; try again in a moment.".into());
                    }
                    let breakers = crate::insights::spend::load_breaker_config();
                    if let Some(reason) = session_spend_cap_refusal(
                        core.cost_usd,
                        core.conversation_id.as_deref(),
                        &breakers,
                    ) {
                        return Err(reason);
                    }
                }
            }
            // The last turn's closing fingerprint first, so this turn's edits
            // are never counted in it.
            if !core.finishing || started.elapsed() > FINISH_WAIT {
                break;
            }
            drop(core);
            std::thread::sleep(Duration::from_millis(50));
        }
        let (baseline, baseline_note) = turn_baseline(take_fingerprint(&self.target));
        let start_tree_oid = capture_local_turn_tree(&self.target);
        let turn = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.steering && !allow_during_steer {
                return Err("A priority steer is in progress; try again in a moment.".into());
            }
            if matches!(
                core.phase,
                MaviPhase::Working
                    | MaviPhase::Approval
                    | MaviPhase::RateLimited
                    | MaviPhase::Reconnecting
                    | MaviPhase::Ended
            ) {
                return Err("The thread changed state; try again.".into());
            }
            let breakers = crate::insights::spend::load_breaker_config();
            if let Some(reason) =
                session_spend_cap_refusal(core.cost_usd, core.conversation_id.as_deref(), &breakers)
            {
                core.spend_cap_tripped = Some(reason.clone());
                return Err(reason);
            }
            core.spend_cap_tripped = None;
            core.turns += 1;
            core.phase = MaviPhase::Working;
            core.rate_limit = None;
            core.rate_limit_attempts = 0;
            core.baseline = baseline;
            core.no_repo = baseline_note == Some("no_repo");
            core.interrupting = false;
            core.last_activity_ms = now_ms();
            let turn = core.turns;
            if let Some(tree_oid) = start_tree_oid {
                core.turn_trees.insert(
                    turn,
                    TurnTrees {
                        start_tree_oid: tree_oid,
                        end_tree_oid: None,
                    },
                );
            }
            turn
        };
        if baseline_note != Some("no_repo") {
            self.capture_local_turn_checkpoint(
                crate::engine::turn_checkpoint::TurnEvent::TurnStart,
                turn,
            );
        }
        let mut note = json!({
            "text": text.trim_end(),
            "turn": turn,
            "at": now_ms(),
            "baseline": baseline_note,
        });
        if !timeline_attachments.is_empty() {
            note["attachments"] = json!(timeline_attachments);
        }
        self.note("mavi_user", note);
        let deliver = if self.has_backend_ctrl() {
            self.send_backend(super::codex::BackendControl::SendTurn {
                text: text.trim_end().to_owned(),
            })
        } else {
            self.write(line)
        };
        if let Err(e) = deliver {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            // Only a turn this call started goes back to idle; an exit that
            // landed meanwhile stays ended.
            if core.phase == MaviPhase::Working {
                core.phase = MaviPhase::Idle;
                self.phase_cv.notify_all();
            }
            drop(core);
            self.emit_status();
            return Err(e);
        }
        self.emit_status();
        Ok(u64::from(turn))
    }

    /// Atomically interrupts a running turn (when active), waits up to
    /// [`STEER_TIMEOUT`] for the session to leave `Working`/`Approval`, and
    /// dispatches the priority prompt exactly once.
    pub(crate) fn steer_with_attachments(
        &self,
        text: &str,
        attachments: &[wire::MaviAttachmentInput],
    ) -> Result<u64, String> {
        self.steer_with_attachments_timeout(text, attachments, STEER_TIMEOUT)
    }

    pub(crate) fn steer_with_attachments_timeout(
        &self,
        text: &str,
        attachments: &[wire::MaviAttachmentInput],
        timeout: Duration,
    ) -> Result<u64, String> {
        // Validate up front so an invalid prompt never interrupts a running turn.
        if self.has_backend_ctrl() && !attachments.is_empty() {
            return Err(
                "Attachments reach only Claude threads; this thread's agent cannot receive them."
                    .into(),
            );
        }
        let local_root = match &self.target {
            MaviTarget::Local { root } => Some(root.as_str()),
            MaviTarget::Ssh { .. } => None,
        };
        let _ = wire::user_message_with_attachments(text, attachments, local_root)?;

        struct SteerGuard<'a>(&'a Session);
        impl Drop for SteerGuard<'_> {
            fn drop(&mut self) {
                self.0
                    .core
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .steering = false;
            }
        }

        let need_interrupt = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Start or resume the thread.".into());
            }
            if core.steering {
                return Err("Another steer is already in progress on this thread.".into());
            }
            core.steering = true;
            matches!(core.phase, MaviPhase::Working | MaviPhase::Approval)
        };
        let _guard = SteerGuard(self);

        if need_interrupt {
            // Only send a fresh interrupt if one is not already in flight.
            let already_interrupting = self
                .core
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .interrupting;
            if !already_interrupting {
                if let Err(err) = self.interrupt() {
                    // The turn may have finished between our check and `interrupt()`.
                    let phase = self.core.lock().unwrap_or_else(|p| p.into_inner()).phase;
                    if matches!(phase, MaviPhase::Working | MaviPhase::Approval) {
                        return Err(err);
                    }
                }
            }

            let deadline = std::time::Instant::now() + timeout;
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            while matches!(core.phase, MaviPhase::Working | MaviPhase::Approval) {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(
                        "Timed out waiting for the active turn to stop; prompt kept in queue."
                            .into(),
                    );
                }
                let (next_core, wait_res) = self
                    .phase_cv
                    .wait_timeout(core, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                core = next_core;
                if wait_res.timed_out()
                    && matches!(core.phase, MaviPhase::Working | MaviPhase::Approval)
                {
                    return Err(
                        "Timed out waiting for the active turn to stop; prompt kept in queue."
                            .into(),
                    );
                }
            }
            if core.phase == MaviPhase::Ended {
                return Err("The agent ended before the steered prompt could be sent.".into());
            }
        }

        self.send_with_attachments_inner(text, attachments, true)
    }

    /// Answers one open permission request.
    pub(crate) fn answer(
        &self,
        request_id: &str,
        decision: wire::Decision,
        message: Option<&str>,
    ) -> Result<(), String> {
        let (line, tool, input) = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            let (tool, input) = core
                .pending
                .peek(request_id)
                .ok_or("That request is no longer waiting for an answer.")?;
            // Built before the request closes: an answer the host refuses (a
            // question allowed without answers) leaves it open and answerable.
            let line = wire::Pending::respond(request_id, &tool, &input, decision, message)?;
            core.pending.take(request_id);
            if core.pending.len() == 0 && core.phase == MaviPhase::Approval {
                core.phase = MaviPhase::Working;
            }
            (line, tool, input)
        };
        let deliver = if self.has_backend_ctrl() {
            self.send_backend(super::codex::BackendControl::Answer {
                request_id: request_id.to_owned(),
                decision,
            })
        } else {
            self.write(line)
        };
        if let Err(e) = deliver {
            // Not delivered: the request is still open, and still answerable.
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            core.pending.restore(request_id, tool, input);
            if core.phase == MaviPhase::Working {
                core.phase = MaviPhase::Approval;
            }
            return Err(e);
        }
        let decision = match decision {
            wire::Decision::Allow => "allow",
            wire::Decision::Deny => "deny",
        };
        self.note(
            "mavi_answered",
            json!({"request_id": request_id, "decision": decision}),
        );
        self.emit_status();
        Ok(())
    }

    /// Asks the agent to stop the running turn. Open permission requests are
    /// void: the agent will not act on an answer to an interrupted turn.
    /// If the thread is paused on a rate limit, aborts the auto-resume timer
    /// and returns the thread to idle.
    pub(crate) fn interrupt(&self) -> Result<(), String> {
        let was_rate_limited = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::RateLimited {
                core.rate_limit = None;
                core.rate_limit_attempts = 0;
                core.rate_limit_gen = core.rate_limit_gen.wrapping_add(1);
                core.phase = MaviPhase::Idle;
                core.last_turn = Some("interrupted".to_owned());
                core.last_activity_ms = now_ms();
                true
            } else {
                false
            }
        };
        if was_rate_limited {
            self.bump_rate_limit_wake();
            self.note(
                "mavi_rate_limit_cancelled",
                json!({"reason": "interrupted"}),
            );
            self.emit_status();
            return Ok(());
        }
        let request_id = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if !matches!(core.phase, MaviPhase::Working | MaviPhase::Approval) {
                return Err("No turn is running.".into());
            }
            core.interrupts += 1;
            core.interrupting = true;
            core.pending.clear();
            format!("mavi-interrupt-{}", core.interrupts)
        };
        let deliver = if self.has_backend_ctrl() {
            self.send_backend(super::codex::BackendControl::Interrupt)
        } else {
            self.write(wire::interrupt(&request_id))
        };
        if let Err(e) = deliver {
            self.core
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .interrupting = false;
            return Err(e);
        }
        self.note("mavi_interrupt", json!({"request_id": request_id}));
        Ok(())
    }

    /// Changes a Codex or ACP thread's permission mode via controlled
    /// restart-and-resume on its backend driver.
    pub(crate) fn set_backend_mode(
        &self,
        mavi_mode: String,
        acknowledged: bool,
    ) -> Result<MaviSummary, String> {
        {
            let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Choose the mode and resume.".into());
            }
            if matches!(core.phase, MaviPhase::Working | MaviPhase::Approval) {
                return Err(
                    "Wait for the current turn to finish before changing permission mode.".into(),
                );
            }
            if core.reconnecting {
                return Err("Reconnecting SSH session; try again in a moment.".into());
            }
            if core.mode == mavi_mode {
                return Ok(self.summary_of(&core));
            }
        }
        let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
        self.send_backend(super::codex::BackendControl::SetMode {
            mode: mavi_mode.clone(),
            acknowledged,
            reply: tx,
        })?;
        match rx.recv_timeout(CONTROL_TIMEOUT) {
            Ok(Ok(())) => {
                let (mode_entry, summary) = {
                    let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                    let mode_entry = Self::apply_confirmed_mode(&mut core, &mavi_mode);
                    (mode_entry, self.summary_of(&core))
                };
                if let Some(entry) = mode_entry {
                    self.archive_line(&entry.line);
                    self.emit_entries(vec![entry]);
                }
                self.emit_status();
                Ok(summary)
            }
            Ok(Err(err)) => Err(err),
            Err(RecvTimeoutError::Timeout) => {
                Err("The agent did not confirm the permission mode change in time.".into())
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err("The agent ended before confirming the permission mode change.".into())
            }
        }
    }

    fn archive_line(&self, line: &str) {
        if self.backend == MaviBackend::Claude {
            return;
        }
        let key = self
            .archive_key
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(key) = key {
            super::history::append_archive_line(&key, line);
        }
    }

    /// Changes the running agent's permission mode via `control_request`
    /// `set_permission_mode`, waiting for the processor thread to apply Claude
    /// Code's `control_response` before returning the updated `MaviSummary`.
    pub(crate) fn set_mode(
        &self,
        mavi_mode: String,
        wire_mode: &'static str,
    ) -> Result<MaviSummary, String> {
        self.set_mode_with_timeout(mavi_mode, wire_mode, CONTROL_TIMEOUT)
    }

    fn set_mode_with_timeout(
        &self,
        mavi_mode: String,
        wire_mode: &'static str,
        timeout: Duration,
    ) -> Result<MaviSummary, String> {
        // `set_permission_mode` is a Claude Code control request; a Codex or
        // ACP backend has no live switch, so its mode is chosen at start.
        if self.has_backend_ctrl() {
            return Err(
                "This thread's agent cannot change mode while running. Stop it and resume in the new mode."
                    .into(),
            );
        }
        let (request_id, rx) = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Choose the mode and resume.".into());
            }
            if core.phase == MaviPhase::Reconnecting || core.reconnecting {
                return Err("Reconnecting SSH session; try again in a moment.".into());
            }
            if core.pending_mode_switch.is_some() {
                return Err("A permission mode change is already in progress.".into());
            }
            if core.mode == mavi_mode {
                return Ok(self.summary_of(&core));
            }
            core.mode_requests += 1;
            let request_id = format!("mavi-mode-{}", core.mode_requests);
            let (tx, rx) = mpsc::sync_channel(1);
            core.pending_mode_switch = Some(PendingModeSwitch {
                request_id: request_id.clone(),
                requested_mode: mavi_mode,
                requested_wire: wire_mode,
                tx,
            });
            (request_id, rx)
        };
        let clear_if_matching = || {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core
                .pending_mode_switch
                .as_ref()
                .is_some_and(|pending| pending.request_id == request_id)
            {
                core.pending_mode_switch = None;
            }
        };
        if let Err(e) = self.write(wire::set_permission_mode(&request_id, wire_mode)) {
            clear_if_matching();
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => {
                clear_if_matching();
                Err("The agent did not confirm the permission mode change in time.".into())
            }
            Err(RecvTimeoutError::Disconnected) => {
                clear_if_matching();
                Err("The agent ended before confirming the permission mode change.".into())
            }
        }
    }

    /// Changes the running Claude agent's model via `control_request`
    /// `set_model`, waiting for the processor thread to apply Claude Code's
    /// `control_response` before returning the updated `MaviSummary`.
    pub(crate) fn set_model(&self, model: Option<String>) -> Result<MaviSummary, String> {
        self.set_model_with_timeout(model, CONTROL_TIMEOUT)
    }

    fn set_model_with_timeout(
        &self,
        model: Option<String>,
        timeout: Duration,
    ) -> Result<MaviSummary, String> {
        if self.has_backend_ctrl() || self.backend != MaviBackend::Claude {
            return Err(
                "This thread's agent cannot change model while running. Stop it and resume with the new model."
                    .into(),
            );
        }
        let (request_id, rx) = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Choose the model and resume.".into());
            }
            if core.pending_model_switch.is_some() {
                return Err("A model change is already in progress.".into());
            }
            if core.model == model {
                return Ok(self.summary_of(&core));
            }
            core.model_requests += 1;
            let request_id = format!("mavi-model-{}", core.model_requests);
            let (tx, rx) = mpsc::sync_channel(1);
            core.pending_model_switch = Some(PendingModelSwitch {
                request_id: request_id.clone(),
                requested_model: model.clone(),
                tx,
            });
            (request_id, rx)
        };
        let clear_if_matching = || {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core
                .pending_model_switch
                .as_ref()
                .is_some_and(|pending| pending.request_id == request_id)
            {
                core.pending_model_switch = None;
            }
        };
        if let Err(e) = self.write(wire::set_model(&request_id, model.as_deref())) {
            clear_if_matching();
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => {
                clear_if_matching();
                Err("The agent did not confirm the model change in time.".into())
            }
            Err(RecvTimeoutError::Disconnected) => {
                clear_if_matching();
                Err("The agent ended before confirming the model change.".into())
            }
        }
    }

    /// Changes the running Claude agent's reasoning effort via `control_request`
    /// `apply_flag_settings`, waiting for the processor thread to apply Claude
    /// Code's `control_response` before returning the updated `MaviSummary`.
    pub(crate) fn set_effort(&self, effort: String) -> Result<MaviSummary, String> {
        self.set_effort_with_timeout(effort, CONTROL_TIMEOUT)
    }

    fn set_effort_with_timeout(
        &self,
        effort: String,
        timeout: Duration,
    ) -> Result<MaviSummary, String> {
        if self.has_backend_ctrl() || self.backend != MaviBackend::Claude {
            return Err("This thread's agent cannot change reasoning effort while running.".into());
        }
        let (request_id, rx) = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Choose the reasoning effort and resume.".into());
            }
            if core.per_turn_effort_active == Some(false) {
                return Err(
                    "This Claude Code session does not support live reasoning effort changes. Stop and resume the thread with the new effort."
                        .into(),
                );
            }
            if core.pending_effort_switch.is_some() {
                return Err("A reasoning effort change is already in progress.".into());
            }
            if core.effort.as_deref() == Some(effort.as_str()) {
                return Ok(self.summary_of(&core));
            }
            core.effort_requests += 1;
            let request_id = format!("mavi-effort-{}", core.effort_requests);
            let (tx, rx) = mpsc::sync_channel(1);
            core.pending_effort_switch = Some(PendingEffortSwitch {
                request_id: request_id.clone(),
                requested_effort: effort.clone(),
                tx,
            });
            (request_id, rx)
        };
        let clear_if_matching = || {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core
                .pending_effort_switch
                .as_ref()
                .is_some_and(|pending| pending.request_id == request_id)
            {
                core.pending_effort_switch = None;
            }
        };
        if let Err(e) = self.write(wire::apply_effort_level(&request_id, &effort)) {
            clear_if_matching();
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => {
                clear_if_matching();
                Err("The agent did not confirm the reasoning effort change in time.".into())
            }
            Err(RecvTimeoutError::Disconnected) => {
                clear_if_matching();
                Err("The agent ended before confirming the reasoning effort change.".into())
            }
        }
    }

    /// Ends the agent: closes its input, asks its process group to stop,
    /// then kills the group if it is still there after [`STOP_GRACE`].
    pub(crate) fn stop(self: &Arc<Self>) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
        self.bump_rate_limit_wake();
        self.spawn_remote_staging_cleanup();
        self.stdin.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(tx) = self
            .backend_ctrl
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(super::codex::BackendControl::Stop);
        }
        if self.has_exited() {
            return;
        }
        self.core.lock().unwrap_or_else(|p| p.into_inner()).stopped = true;
        if self.has_backend_ctrl() {
            return;
        }
        self.ask_to_stop();
        let me = Arc::clone(self);
        let _ = crate::supervisor::spawn_one_of_many("mavi-stop", SUBSYSTEM, move || {
            std::thread::sleep(STOP_GRACE);
            me.kill_now();
        });
    }

    /// SIGTERM to the agent's group while it is unreaped, through the guarded
    /// primitive (`procguard::signal`). Windows has no polite ask for a
    /// console process; closing its input is the ask there.
    fn ask_to_stop(&self) {
        #[cfg(unix)]
        {
            let held = self.child.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(child) = held.as_ref() {
                if let Ok(pgid) = i32::try_from(child.id()) {
                    let _ = crate::procguard::signal::signal_group(
                        pgid,
                        libc::SIGTERM,
                        crate::procguard::signal::Basis::Spawned,
                        "mavi agent",
                    );
                }
            }
        }
    }

    /// Spawns a bounded best-effort SSH cleanup of `/tmp/mavi-attachments/<id>`
    /// if this session staged any remote attachments.
    fn spawn_remote_staging_cleanup(&self) {
        if !self
            .staged_remote
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        if self
            .staged_cleanup_started
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let MaviTarget::Ssh { host, .. } = &self.target else {
            return;
        };
        let host = host.clone();
        let session_id = self.id.clone();
        let _ = crate::supervisor::spawn_one_of_many("mavi-stage-cleanup", SUBSYSTEM, move || {
            if let Err(err) = super::ssh::cleanup_staging_dir(&host, &session_id) {
                log::debug!(
                    target: "mavi",
                    "Best-effort SSH staging cleanup failed for {session_id} on {host}: {err}"
                );
            }
        });
    }

    /// Whether the process has been reaped.
    pub(crate) fn has_exited(&self) -> bool {
        self.exited.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Kills the process group now, unless the process has been reaped. For
    /// the app's exit, which cannot wait for [`Session::stop`]'s grace thread.
    pub(crate) fn kill_now(&self) {
        if self.has_backend_ctrl() {
            if let Some(tx) = self
                .backend_ctrl
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = tx.send(super::codex::BackendControl::Stop);
            }
            return;
        }
        let mut held = self.child.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(child) = held.as_mut() {
            let reg = self.registration.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(reg) = reg.as_ref() {
                reg.kill_tree(child);
            }
        }
    }

    fn bump_rate_limit_wake(&self) -> u64 {
        let (lock, cvar) = &*self.rate_limit_wake;
        let mut gen = lock.lock().unwrap_or_else(|p| p.into_inner());
        *gen = gen.wrapping_add(1);
        let current = *gen;
        cvar.notify_all();
        current
    }

    fn compute_delay(
        &self,
        now: u64,
        reset_at_ms: Option<u64>,
        retry_after_ms: Option<u64>,
        attempt: u32,
    ) -> (u64, u64) {
        #[cfg(test)]
        if let Some(override_ms) = *self
            .rate_limit_test_delay_ms
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            return (override_ms, now.saturating_add(override_ms));
        }
        compute_rate_limit_delay_ms(now, reset_at_ms, retry_after_ms, attempt)
    }

    fn spawn_rate_limit_timer(self: &Arc<Self>, expected_gen: u64, delay: Duration) {
        let me = Arc::clone(self);
        let wake = Arc::clone(&self.rate_limit_wake);
        let _ = crate::supervisor::spawn_one_of_many("mavi-rate-limit", SUBSYSTEM, move || {
            let deadline = std::time::Instant::now() + delay;
            let (lock, cvar) = &*wake;
            let mut gen = lock.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if *gen != expected_gen
                    || me.stopped.load(std::sync::atomic::Ordering::Acquire)
                    || me.has_exited()
                {
                    return;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                let (next_gen, _) = cvar
                    .wait_timeout(gen, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                gen = next_gen;
            }
            drop(gen);
            me.auto_resume_fire(expected_gen);
        });
    }

    fn auto_resume_fire(&self, expected_gen: u64) {
        if self.stopped.load(std::sync::atomic::Ordering::Acquire) || self.has_exited() {
            return;
        }
        let attempt = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase != MaviPhase::RateLimited
                || !core.auto_resume_enabled
                || core.pending.len() > 0
                || core.rate_limit_gen != expected_gen
            {
                return;
            }
            core.rate_limit_attempts = core.rate_limit_attempts.saturating_add(1);
            core.rate_limit = None;
            core.phase = MaviPhase::Idle;
            core.rate_limit_attempts
        };
        self.note(
            "mavi_rate_limit_resumed",
            json!({"attempt": attempt, "manual": false}),
        );
        if let Err(err) = self.send_continuation_turn() {
            log::warn!(target: "mavi", "auto-resume continuation failed for {}: {err}", self.id);
        }
    }

    /// Sends a continuation turn without resetting `rate_limit_attempts` (used by
    /// host auto-resume so retry cap tracking persists across consecutive stalls).
    fn send_continuation_turn(&self) -> Result<u64, String> {
        let local_root = match &self.target {
            MaviTarget::Local { root } => Some(root.as_str()),
            MaviTarget::Ssh { .. } => None,
        };
        let (line, _) =
            wire::user_message_with_attachments(RATE_LIMIT_CONTINUATION_PROMPT, &[], local_root)?;
        let (baseline, baseline_note) = turn_baseline(take_fingerprint(&self.target));
        let turn = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(
                core.phase,
                MaviPhase::Working | MaviPhase::Approval | MaviPhase::Ended
            ) || core.pending.len() > 0
            {
                return Err("The thread is not ready to resume.".into());
            }
            core.turns += 1;
            core.phase = MaviPhase::Working;
            core.rate_limit = None;
            core.baseline = baseline;
            core.no_repo = baseline_note == Some("no_repo");
            core.interrupting = false;
            core.last_activity_ms = now_ms();
            core.turns
        };
        self.note(
            "mavi_user",
            json!({
                "text": RATE_LIMIT_CONTINUATION_PROMPT,
                "turn": turn,
                "at": now_ms(),
                "baseline": baseline_note,
            }),
        );
        let deliver = if self.has_backend_ctrl() {
            self.send_backend(super::codex::BackendControl::SendTurn {
                text: RATE_LIMIT_CONTINUATION_PROMPT.to_owned(),
            })
        } else {
            self.write(line)
        };
        if let Err(e) = deliver {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Working {
                core.phase = MaviPhase::Idle;
            }
            drop(core);
            self.emit_status();
            return Err(e);
        }
        self.emit_status();
        Ok(u64::from(turn))
    }

    /// Immediately sends a continuation turn for a rate-limited session and clears its timer.
    pub(crate) fn resume_rate_limit(&self) -> Result<MaviSummary, String> {
        let new_gen = self.bump_rate_limit_wake();
        {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended. Start or resume the thread.".into());
            }
            if core.phase == MaviPhase::Approval || core.pending.len() > 0 {
                return Err("Answer the open approval request before resuming.".into());
            }
            if core.phase != MaviPhase::RateLimited {
                return Ok(self.summary_of(&core));
            }
            core.rate_limit_gen = new_gen;
            core.rate_limit = None;
            core.rate_limit_attempts = 0;
            core.phase = MaviPhase::Idle;
        }
        self.note("mavi_rate_limit_resumed", json!({"manual": true}));
        self.send_continuation_turn()?;
        Ok(self.summary())
    }

    /// Cancels the pending auto-resume timer and leaves the thread idle.
    pub(crate) fn cancel_rate_limit(&self) -> Result<MaviSummary, String> {
        let new_gen = self.bump_rate_limit_wake();
        let summary = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended.".into());
            }
            core.rate_limit_gen = new_gen;
            core.rate_limit = None;
            core.rate_limit_attempts = 0;
            if core.phase == MaviPhase::RateLimited {
                core.phase = MaviPhase::Idle;
                core.last_turn = Some("interrupted".to_owned());
                core.last_activity_ms = now_ms();
            }
            self.summary_of(&core)
        };
        self.note("mavi_rate_limit_cancelled", json!({"reason": "cancelled"}));
        self.emit_status();
        Ok(summary)
    }

    /// Toggles automatic resumption on rate limits for this thread.
    pub(crate) fn set_auto_resume(self: &Arc<Self>, enabled: bool) -> Result<MaviSummary, String> {
        let new_gen = self.bump_rate_limit_wake();
        let mut schedule: Option<(u64, Duration)> = None;
        let summary = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if core.phase == MaviPhase::Ended {
                return Err("The agent has ended.".into());
            }
            core.auto_resume_enabled = enabled;
            core.rate_limit_gen = new_gen;
            if core.phase == MaviPhase::RateLimited {
                if let Some(rl) = core.rate_limit.as_mut() {
                    rl.auto_resume = enabled;
                    if enabled {
                        let now = now_ms();
                        let (delay_ms, resume_at_ms) =
                            self.compute_delay(now, rl.reset_at_ms, None, rl.attempt);
                        rl.resume_at_ms = Some(resume_at_ms);
                        schedule = Some((new_gen, Duration::from_millis(delay_ms)));
                    } else {
                        rl.resume_at_ms = None;
                    }
                }
            }
            self.summary_of(&core)
        };
        if let Some((gen, delay)) = schedule {
            self.spawn_rate_limit_timer(gen, delay);
        }
        self.emit_status();
        Ok(summary)
    }

    fn process(self: Arc<Self>, rx: mpsc::Receiver<Msg>) {
        let mut batch: Vec<MaviEntry> = Vec::new();
        let mut status_dirty = false;
        let mut window_opened: Option<std::time::Instant> = None;
        loop {
            let wait = window_opened.map_or(COALESCE, |at| COALESCE.saturating_sub(at.elapsed()));
            let msg = match rx.recv_timeout(wait.max(Duration::from_millis(1))) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let window_closed = msg.is_none();
            match msg {
                Some(Msg::Line(line)) => {
                    let outcome = self.take_line(line);
                    if outcome.kept {
                        self.archive_line(&outcome.entry.line);
                    }
                    batch.push(outcome.entry);
                    let flush_now = outcome.control_entry.is_some()
                        || outcome.control_reply.is_some()
                        || outcome.rate_limit_entry.is_some()
                        || outcome.schedule_rate_limit.is_some();
                    if let Some(control_entry) = outcome.control_entry {
                        self.archive_line(&control_entry.line);
                        batch.push(control_entry);
                    }
                    if let Some(rl_entry) = outcome.rate_limit_entry {
                        batch.push(rl_entry);
                    }
                    status_dirty |= outcome.dirty;
                    if let Some(usage_rec) = outcome.turn_usage {
                        self.persist_turn_usage(&usage_rec);
                    }
                    if let Some((baseline, turn)) = outcome.turn_ended {
                        self.flush(&mut batch, &mut status_dirty);
                        self.finish_turn(baseline, turn);
                    } else if flush_now {
                        self.flush(&mut batch, &mut status_dirty);
                        window_opened = None;
                    }
                    if let Some((gen, delay)) = outcome.schedule_rate_limit {
                        self.spawn_rate_limit_timer(gen, delay);
                    }
                    if let Some((tx, reply)) = outcome.control_reply {
                        let _ = tx.send(reply);
                    }
                }
                Some(Msg::Note(line)) => {
                    self.archive_line(&line);
                    let entry = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        Self::push(&mut core, line, true)
                    };
                    batch.push(entry);
                    // A note answers something the person did: shown at once.
                    self.flush(&mut batch, &mut status_dirty);
                    window_opened = None;
                    continue;
                }
                Some(Msg::Stderr(line)) => {
                    let entry = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        if core.stderr_tail.len() >= MAX_STDERR_LINES {
                            core.stderr_tail.pop_front();
                        }
                        let text: String = dc_redact::redact_secrets(&line)
                            .chars()
                            .take(2000)
                            .collect();
                        core.stderr_tail.push_back(text.clone());
                        Self::push(
                            &mut core,
                            wire::synthetic("mavi_stderr", json!({"text": text})),
                            true,
                        )
                    };
                    batch.push(entry);
                }
                Some(Msg::Reconnecting { attempt, max }) => {
                    let unfinished = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        core.reconnecting = true;
                        core.pending.clear();
                        if matches!(core.phase, MaviPhase::Working | MaviPhase::Approval) {
                            let baseline = core.baseline.take();
                            core.finishing = baseline.is_some();
                            core.last_turn = Some("interrupted".to_owned());
                            core.phase = MaviPhase::Reconnecting;
                            self.phase_cv.notify_all();
                            Some((baseline, core.turns))
                        } else {
                            // A usage-limit pause keeps its own phase (and its
                            // auto-resume timer); `core.reconnecting` still
                            // blocks sends until the transport is back.
                            if !matches!(core.phase, MaviPhase::Ended | MaviPhase::RateLimited) {
                                core.phase = MaviPhase::Reconnecting;
                            }
                            None
                        }
                    };
                    self.flush(&mut batch, &mut status_dirty);
                    if let Some((baseline, turn)) = unfinished {
                        self.finish_turn(baseline, turn);
                    }
                    let entry = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        Self::push(
                            &mut core,
                            wire::synthetic(
                                "mavi_reconnecting",
                                json!({"attempt": attempt, "max": max}),
                            ),
                            true,
                        )
                    };
                    batch.push(entry);
                    status_dirty = true;
                    self.flush(&mut batch, &mut status_dirty);
                    window_opened = None;
                    continue;
                }
                Some(Msg::Reconnected { attempt }) => {
                    let entry = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        core.reconnecting = false;
                        if core.phase == MaviPhase::Reconnecting {
                            core.phase = if core.turns > 0 {
                                MaviPhase::Idle
                            } else {
                                MaviPhase::Ready
                            };
                        }
                        Self::push(
                            &mut core,
                            wire::synthetic("mavi_reconnected", json!({"attempt": attempt})),
                            true,
                        )
                    };
                    batch.push(entry);
                    status_dirty = true;
                    self.flush(&mut batch, &mut status_dirty);
                    window_opened = None;
                    continue;
                }
                Some(Msg::Exit((exit, success))) => {
                    self.spawn_remote_staging_cleanup();
                    let unfinished = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        core.reconnecting = false;
                        if matches!(core.phase, MaviPhase::Working | MaviPhase::Approval) {
                            let baseline = core.baseline.take();
                            core.finishing = baseline.is_some();
                            Some((baseline, core.turns))
                        } else {
                            None
                        }
                    };
                    self.flush(&mut batch, &mut status_dirty);
                    // A turn the process did not finish still changed files.
                    if let Some((baseline, turn)) = unfinished {
                        self.finish_turn(baseline, turn);
                    }
                    let entry = {
                        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                        core.phase = MaviPhase::Ended;
                        core.rate_limit = None;
                        self.phase_cv.notify_all();
                        core.pending.clear();
                        if let Some(pending) = core.pending_mode_switch.take() {
                            let _ = pending.tx.send(Err(
                                "The agent ended before confirming the permission mode change."
                                    .into(),
                            ));
                        }
                        if let Some(pending) = core.pending_model_switch.take() {
                            let _ = pending.tx.send(Err(
                                "The agent ended before confirming the model change.".into(),
                            ));
                        }
                        if let Some(pending) = core.pending_effort_switch.take() {
                            let _ = pending.tx.send(Err(
                                "The agent ended before confirming the reasoning effort change."
                                    .into(),
                            ));
                        }
                        core.exit = Some(exit.clone());
                        core.exit_ok = success || core.stopped;
                        let ok = core.exit_ok;
                        let tail: Vec<String> = core
                            .stderr_tail
                            .iter()
                            .rev()
                            .take(8)
                            .rev()
                            .cloned()
                            .collect();
                        Self::push(
                            &mut core,
                            wire::synthetic(
                                "mavi_exit",
                                json!({"exit": exit, "ok": ok, "stderr": tail}),
                            ),
                            true,
                        )
                    };
                    self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                    self.bump_rate_limit_wake();
                    batch.push(entry);
                    status_dirty = true;
                    self.stdin.lock().unwrap_or_else(|p| p.into_inner()).take();
                    self.backend_ctrl
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take();
                    // Nothing follows an exit: later notes (the unfinished
                    // turn's files) are pushed and emitted by their sender.
                    self.events.lock().unwrap_or_else(|p| p.into_inner()).take();
                    self.flush(&mut batch, &mut status_dirty);
                    self.persist_cache();
                    break;
                }
                Some(Msg::Drained(taken)) => {
                    let _ = taken.send(());
                }
                None => {}
            }
            if window_opened.is_none() && !batch.is_empty() {
                window_opened = Some(std::time::Instant::now());
            }
            // A window closes COALESCE after its first line (a steady stream
            // of deltas never lets the receive time out), when the receive
            // times out, or when the batch is full.
            let due = window_opened.is_some_and(|at| at.elapsed() >= COALESCE);
            if window_closed || due || batch.len() >= MAX_BATCH {
                self.flush(&mut batch, &mut status_dirty);
                window_opened = None;
            }
        }
        {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(pending) = core.pending_mode_switch.take() {
                let _ = pending.tx.send(Err(
                    "The agent ended before confirming the permission mode change.".into(),
                ));
            }
            if let Some(pending) = core.pending_model_switch.take() {
                let _ = pending.tx.send(Err(
                    "The agent ended before confirming the model change.".into()
                ));
            }
            if let Some(pending) = core.pending_effort_switch.take() {
                let _ = pending.tx.send(Err(
                    "The agent ended before confirming the reasoning effort change.".into(),
                ));
            }
        }
        self.flush(&mut batch, &mut status_dirty);
    }

    fn flush(&self, batch: &mut Vec<MaviEntry>, status_dirty: &mut bool) {
        self.emit_entries(std::mem::take(batch));
        if std::mem::take(status_dirty) {
            self.emit_status();
        }
    }

    /// Reconciles `core.mode` to `mavi_mode` on the processor thread while the
    /// session is still live, pushing a `mavi_mode` timeline entry when it
    /// actually changes.
    fn apply_confirmed_mode(core: &mut Core, mavi_mode: &str) -> Option<MaviEntry> {
        if core.phase == MaviPhase::Ended || core.mode == mavi_mode {
            return None;
        }
        let now = now_ms();
        core.mode = mavi_mode.to_owned();
        core.last_activity_ms = now;
        Some(Self::push(
            core,
            wire::synthetic("mavi_mode", json!({"mode": mavi_mode, "at": now})),
            true,
        ))
    }

    fn apply_confirmed_model(core: &mut Core, next_model: Option<&str>) -> Option<MaviEntry> {
        let next = next_model.map(str::to_owned);
        if core.phase == MaviPhase::Ended || core.model == next {
            return None;
        }
        let now = now_ms();
        core.model = next.clone();
        core.last_activity_ms = now;
        Some(Self::push(
            core,
            wire::synthetic("mavi_model", json!({"model": next, "at": now})),
            true,
        ))
    }

    fn apply_confirmed_effort(core: &mut Core, next_effort: &str) -> Option<MaviEntry> {
        if core.phase == MaviPhase::Ended || core.effort.as_deref() == Some(next_effort) {
            return None;
        }
        let now = now_ms();
        core.effort = Some(next_effort.to_owned());
        core.last_activity_ms = now;
        Some(Self::push(
            core,
            wire::synthetic("mavi_effort", json!({"effort": next_effort, "at": now})),
            true,
        ))
    }

    /// Takes one stdout line into the session. Returns the entry, any synthetic
    /// control entry produced on the processor thread, whether the summary
    /// changed, whether a turn just ended, and any pending control-switch reply.
    fn take_line(&self, line: String) -> LineOutcome {
        let prepared = wire::prepare(line);
        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
        core.last_activity_ms = now_ms();
        let mut dirty = false;
        if core.reconnecting {
            core.reconnecting = false;
            dirty = true;
        }
        if core.phase == MaviPhase::Reconnecting {
            core.phase = if core.turns > 0 {
                MaviPhase::Idle
            } else {
                MaviPhase::Ready
            };
            dirty = true;
        }
        let mut turn_ended = None;
        let mut turn_usage = None;
        let mut confirmed_mode: Option<String> = None;
        let mut confirmed_model: Option<Option<String>> = None;
        let mut confirmed_effort: Option<String> = None;
        let mut pending_reply: Option<(SummaryReply, Result<(), String>)> = None;
        let mut control_reply = None;
        let mut rate_limit_entry: Option<MaviEntry> = None;
        let mut schedule_rate_limit: Option<(u64, Duration)> = None;
        match &prepared.signal {
            Signal::PermissionRequest { request_id } => {
                // The input is recorded as the agent sent it, before the page
                // copy was slimmed or redacted: Allow echoes what the agent
                // asked to run, never a copy with `[REDACTED]` in it.
                if let Some(value) = prepared.raw.as_ref().or(prepared.value.as_ref()) {
                    core.pending.record(request_id, value);
                }
                if core.phase != MaviPhase::Ended {
                    core.phase = MaviPhase::Approval;
                }
                dirty = true;
            }
            Signal::TurnEnded => {
                core.turn_ends += 1;
                core.pending.clear();
                let value = prepared.value.as_ref();
                let succeeded = value.and_then(|v| v.get("subtype")).and_then(Value::as_str)
                    == Some("success")
                    && value
                        .and_then(|v| v.get("is_error"))
                        .and_then(Value::as_bool)
                        != Some(true);
                if succeeded {
                    if core.phase != MaviPhase::Ended {
                        core.phase = MaviPhase::Idle;
                    }
                    core.rate_limit = None;
                    core.rate_limit_attempts = 0;
                    core.last_turn = Some("ok".to_owned());
                } else if core.phase == MaviPhase::RateLimited && core.rate_limit.is_some() {
                    // Preserve active rate-limit pause when a failed `result` accompanies
                    // a `rate_limit_event` so alerts do not fire a false error.
                    core.last_turn = Some("rate_limited".to_owned());
                } else {
                    if core.phase != MaviPhase::Ended {
                        core.phase = MaviPhase::Idle;
                    }
                    core.last_turn = Some(
                        if core.interrupting {
                            "interrupted"
                        } else {
                            "failed"
                        }
                        .to_owned(),
                    );
                }
                core.interrupting = false;
                // Wake an atomic steer waiting for the turn to leave `Working`/`Approval`.
                self.phase_cv.notify_all();
                // The baseline leaves with the phase change, in one step, so a
                // turn sent right after cannot replace it first.
                let baseline = core.baseline.take();
                core.finishing = baseline.is_some();
                turn_ended = Some((baseline, core.turns));
                let prev_cost = core.cost_persisted_usd;
                if let Some(cost) = value
                    .and_then(|v| v.get("total_cost_usd"))
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                {
                    if core.cost_base > 0.0 && !core.cost_base_checked && cost > 0.0 {
                        core.cost_base_checked = true;
                        // If a resumed CLI already includes prior transcript cost in
                        // total_cost_usd, reset cost_base to avoid double-counting.
                        if cost > core.cost_base {
                            core.cost_base = 0.0;
                        }
                    }
                    core.cost_usd = core.cost_base + cost;
                }
                // Persist the per-turn delta of the session total (after the
                // resume `cost_base` adjustment and any Codex usage updates),
                // not of the raw CLI figure.
                let mut delta_usd = if core.cost_usd.is_finite() {
                    (core.cost_usd - prev_cost).max(0.0)
                } else {
                    0.0
                };
                if core.cost_usd.is_finite() {
                    core.cost_persisted_usd = core.cost_usd;
                }
                let mut message_ids = std::mem::take(&mut core.turn_message_ids);
                if let Some(begun) = value
                    .and_then(|v| v.get("begun_message_ids"))
                    .and_then(Value::as_array)
                {
                    for id in begun
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !message_ids.iter().any(|existing| existing == id) {
                            message_ids.push(id.to_string());
                        }
                    }
                }
                let (result_model, result_usage, result_delta_usd) = extract_result_usage(value);
                if delta_usd <= 0.0 && result_delta_usd > 0.0 {
                    delta_usd = result_delta_usd;
                }
                let cost_nano_usd = if delta_usd.is_finite() && delta_usd > 0.0 {
                    (delta_usd * 1_000_000_000.0)
                        .round()
                        .clamp(0.0, u64::MAX as f64) as u64
                } else {
                    0
                };
                let has_tokens = result_usage.input > 0
                    || result_usage.output > 0
                    || result_usage.cache_read > 0
                    || result_usage.cache_creation > 0
                    || result_usage.web_search_requests > 0;
                if cost_nano_usd > 0 || has_tokens {
                    let model = result_model
                        .or_else(|| core.last_model.clone())
                        .or_else(|| core.model.clone());
                    let session_id = core
                        .conversation_id
                        .clone()
                        .unwrap_or_else(|| self.id.clone());
                    turn_usage = Some(TurnUsageRecord {
                        session_id,
                        model,
                        cost_nano_usd,
                        message_ids,
                        usage: result_usage,
                    });
                }
                let breakers = crate::insights::spend::load_breaker_config();
                core.spend_cap_tripped = session_spend_cap_refusal(
                    core.cost_usd,
                    core.conversation_id.as_deref(),
                    &breakers,
                );
                if let Some(ref reason) = core.spend_cap_tripped {
                    log::warn!(target: "mavi", "session {}: {reason}", self.id);
                }
                dirty = true;
            }
            Signal::RateLimited {
                reset_at_ms,
                retry_after_ms,
                message,
                ..
            } => {
                // Never bypass an open approval prompt or transition an ended session.
                if core.phase != MaviPhase::Ended
                    && core.phase != MaviPhase::Approval
                    && core.pending.len() == 0
                {
                    let new_gen = self.bump_rate_limit_wake();
                    core.rate_limit_gen = new_gen;
                    if core.rate_limit_attempts >= MAX_RATE_LIMIT_RETRIES {
                        let attempts = core.rate_limit_attempts;
                        core.rate_limit = None;
                        core.phase = MaviPhase::Idle;
                        core.last_turn = Some("failed".to_owned());
                        rate_limit_entry = Some(Self::push(
                            &mut core,
                            wire::synthetic(
                                "mavi_rate_limit_exhausted",
                                json!({
                                    "attempts": attempts,
                                    "max_attempts": MAX_RATE_LIMIT_RETRIES,
                                    "message": message,
                                }),
                            ),
                            true,
                        ));
                    } else {
                        let now = now_ms();
                        let attempt = core.rate_limit_attempts.saturating_add(1);
                        let auto_resume = core.auto_resume_enabled;
                        let resume_at_ms = if auto_resume {
                            let (delay_ms, at_ms) =
                                self.compute_delay(now, *reset_at_ms, *retry_after_ms, attempt);
                            schedule_rate_limit = Some((new_gen, Duration::from_millis(delay_ms)));
                            Some(at_ms)
                        } else {
                            None
                        };
                        core.phase = MaviPhase::RateLimited;
                        core.last_turn = Some("rate_limited".to_owned());
                        core.rate_limit = Some(MaviRateLimit {
                            resume_at_ms,
                            reset_at_ms: *reset_at_ms,
                            attempt,
                            max_attempts: MAX_RATE_LIMIT_RETRIES,
                            auto_resume,
                            message: message.clone(),
                        });
                    }
                    // The phase left `Working`; wake an atomic steer waiting on it.
                    self.phase_cv.notify_all();
                    dirty = true;
                }
            }
            Signal::Init {
                session_id,
                per_turn_effort_active,
            } => {
                if core.conversation_id.as_deref() != Some(session_id) {
                    core.conversation_id = Some(session_id.clone());
                    dirty = true;
                }
                if per_turn_effort_active.is_some()
                    && core.per_turn_effort_active != *per_turn_effort_active
                {
                    core.per_turn_effort_active = *per_turn_effort_active;
                    dirty = true;
                }
                if self.backend != MaviBackend::Claude {
                    let mut guard = self.archive_key.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.is_none() {
                        *guard = Some(session_id.clone());
                    }
                }
                if let Some(model) = prepared
                    .value
                    .as_ref()
                    .and_then(|v| v.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    core.last_model = Some(model.to_string());
                }
            }
            Signal::ControlResponse {
                request_id,
                ok,
                mode,
                model,
                effort,
                error,
                ..
            } => {
                let mode_waiter = if core
                    .pending_mode_switch
                    .as_ref()
                    .is_some_and(|pending| pending.request_id == *request_id)
                {
                    core.pending_mode_switch.take()
                } else {
                    None
                };
                let model_waiter = if mode_waiter.is_none()
                    && core
                        .pending_model_switch
                        .as_ref()
                        .is_some_and(|pending| pending.request_id == *request_id)
                {
                    core.pending_model_switch.take()
                } else {
                    None
                };
                let effort_waiter = if mode_waiter.is_none()
                    && model_waiter.is_none()
                    && core
                        .pending_effort_switch
                        .as_ref()
                        .is_some_and(|pending| pending.request_id == *request_id)
                {
                    core.pending_effort_switch.take()
                } else {
                    None
                };

                if let Some(pending) = model_waiter {
                    if *ok {
                        let applied = model.clone().or(pending.requested_model);
                        confirmed_model = Some(applied);
                        pending_reply = Some((pending.tx, Ok(())));
                    } else {
                        let reason = error
                            .clone()
                            .filter(|e| !e.trim().is_empty())
                            .unwrap_or_else(|| "Claude refused the model change.".into());
                        control_reply = Some((pending.tx, Err(reason)));
                    }
                } else if let Some(pending) = effort_waiter {
                    if *ok {
                        let applied = effort
                            .as_deref()
                            .filter(|e| {
                                crate::workbench::terminal_command::validate_effort_level(e).is_ok()
                            })
                            .map(str::to_owned)
                            .unwrap_or(pending.requested_effort);
                        confirmed_effort = Some(applied);
                        pending_reply = Some((pending.tx, Ok(())));
                    } else {
                        let reason = error
                            .clone()
                            .filter(|e| !e.trim().is_empty())
                            .unwrap_or_else(|| {
                                "Claude refused the reasoning effort change.".into()
                            });
                        control_reply = Some((pending.tx, Err(reason)));
                    }
                } else if *ok {
                    match mode.as_deref() {
                        Some(raw_wire) => {
                            if let Some(mapped) =
                                crate::workbench::terminal_command::mavi_mode_from_claude_wire(
                                    raw_wire,
                                )
                            {
                                confirmed_mode = Some(mapped.to_owned());
                                if let Some(pending) = mode_waiter {
                                    let outcome = if mapped != pending.requested_mode {
                                        Err(format!(
                                            "Claude kept permission mode at {mapped} instead of {}.",
                                            pending.requested_mode
                                        ))
                                    } else {
                                        Ok(())
                                    };
                                    pending_reply = Some((pending.tx, outcome));
                                }
                            } else if let Some(pending) = mode_waiter {
                                control_reply = Some((
                                    pending.tx,
                                    Err(format!(
                                        "Claude returned unexpected permission mode {raw_wire:?} instead of {}.",
                                        pending.requested_wire
                                    )),
                                ));
                            }
                        }
                        None => {
                            if let Some(pending) = mode_waiter {
                                confirmed_mode = Some(pending.requested_mode);
                                pending_reply = Some((pending.tx, Ok(())));
                            }
                        }
                    }
                } else if let Some(pending) = mode_waiter {
                    let reason = error
                        .clone()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or_else(|| "Claude refused the permission mode change.".into());
                    control_reply = Some((pending.tx, Err(reason)));
                }
            }
            Signal::Status {
                permission_mode, ..
            } => {
                if let Some(wire_mode) = permission_mode {
                    if let Some(mapped) =
                        crate::workbench::terminal_command::mavi_mode_from_claude_wire(wire_mode)
                    {
                        confirmed_mode = Some(mapped.to_owned());
                    }
                }
            }
            Signal::None => {}
        }
        if let Some(value) = &prepared.value {
            dirty |= self.track(&mut core, value);
        }
        let entry = Self::push(&mut core, prepared.text, prepared.keep);
        let control_entry = if let Some(mode) = confirmed_mode.as_deref() {
            Self::apply_confirmed_mode(&mut core, mode)
        } else if let Some(next_model) = confirmed_model.as_ref() {
            Self::apply_confirmed_model(&mut core, next_model.as_deref())
        } else if let Some(next_effort) = confirmed_effort.as_deref() {
            Self::apply_confirmed_effort(&mut core, next_effort)
        } else {
            None
        };
        if control_entry.is_some() {
            dirty = true;
        }
        if let Some((tx, outcome)) = pending_reply {
            let reply = outcome.map(|()| self.summary_of(&core));
            control_reply = Some((tx, reply));
        }
        LineOutcome {
            entry,
            kept: prepared.keep,
            control_entry,
            rate_limit_entry,
            dirty,
            turn_ended,
            turn_usage,
            control_reply,
            schedule_rate_limit,
        }
    }

    /// Persists one completed Mavi turn's cost delta and model attribution into
    /// the local repository ledger as a `session.usage` event.
    fn persist_turn_usage(&self, rec: &TurnUsageRecord) {
        let MaviTarget::Local { root } = &self.target else {
            return;
        };
        let Some(repo_root) = resolve_local_git_root(root) else {
            return;
        };
        let mut usage_obj = json!({
            "input": rec.usage.input,
            "output": rec.usage.output,
            "cache_read": rec.usage.cache_read,
            "cache_creation": rec.usage.cache_creation,
        });
        if rec.usage.cache_creation_1h > 0 {
            usage_obj["cache_creation_1h"] = json!(rec.usage.cache_creation_1h);
        }
        if rec.usage.cache_creation_5m > 0 {
            usage_obj["cache_creation_5m"] = json!(rec.usage.cache_creation_5m);
        }
        if rec.usage.web_search_requests > 0 {
            usage_obj["web_search_requests"] = json!(rec.usage.web_search_requests);
        }
        let mut detail = json!({
            "source": "mavi",
            "usage": usage_obj,
        });
        if rec.cost_nano_usd > 0 {
            detail["cost_nano_usd"] = json!(rec.cost_nano_usd);
        }
        if let Some(model) = rec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            detail["model"] = json!(model);
        }
        if let Some(first_id) = rec.message_ids.last() {
            detail["message_id"] = json!(first_id);
        }
        if !rec.message_ids.is_empty() {
            detail["message_ids"] = json!(rec.message_ids);
        }
        let _ = crate::ledger::append(crate::ledger::Draft {
            repo_path: repo_root,
            action: crate::ingest::transcript::USAGE.into(),
            actor_kind: Some(crate::ledger::ActorKind::Agent),
            actor_id: Some("mavi".into()),
            session_id: Some(rec.session_id.clone()),
            outcome: Some(crate::ledger::Outcome::Ok),
            detail_json: Some(detail.to_string()),
            ..Default::default()
        });
    }

    /// Updates touched files and background tasks from one line.
    fn track(&self, core: &mut Core, value: &Value) -> bool {
        let mut dirty = false;
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                if let Some(model) = value
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    core.last_model = Some(model.to_string());
                }
                if let Some(msg_id) = value
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !core
                        .turn_message_ids
                        .iter()
                        .any(|existing| existing == msg_id)
                    {
                        core.turn_message_ids.push(msg_id.to_string());
                    }
                }
                let blocks = value.pointer("/message/content").and_then(Value::as_array);
                for block in blocks.into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !matches!(name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
                        continue;
                    }
                    let path = block
                        .pointer("/input/file_path")
                        .or_else(|| block.pointer("/input/notebook_path"))
                        .and_then(Value::as_str);
                    if let Some(path) = path {
                        let shown = self.relative(path);
                        if !core.touched.contains(&shown) && core.touched.len() < MAX_TOUCHED {
                            core.touched.push(shown);
                            dirty = true;
                        }
                    }
                }
            }
            Some("system")
                if value.get("subtype").and_then(Value::as_str)
                    == Some("background_tasks_changed") =>
            {
                let tasks: HashSet<String> = value
                    .get("tasks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.get("task_id").and_then(Value::as_str).map(str::to_owned))
                    .collect();
                if tasks != core.background {
                    core.background = tasks;
                    dirty = true;
                }
            }
            Some("user") if core.phase == MaviPhase::Approval && core.pending.len() == 0 => {
                core.phase = MaviPhase::Working;
                dirty = true;
            }
            Some("mavi_codex_diff") => {
                for path in value
                    .get("files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    let shown = self.relative(path);
                    if !core.touched.contains(&shown) && core.touched.len() < MAX_TOUCHED {
                        core.touched.push(shown);
                        dirty = true;
                    }
                }
            }
            Some("mavi_codex_usage") => {
                if let Some(cost) = value
                    .get("cost_usd")
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                {
                    core.cost_usd = core.cost_base + cost;
                    dirty = true;
                }
            }
            _ => {}
        }
        if update_context_telemetry(&mut core.context_telemetry, value) {
            dirty = true;
        }
        dirty
    }

    /// A path relative to the local worktree root when it lies inside it.
    fn relative(&self, path: &str) -> String {
        match &self.target {
            MaviTarget::Local { root } => {
                worktree::relative_text(root, path).unwrap_or_else(|| path.to_owned())
            }
            MaviTarget::Ssh { .. } => path.to_owned(),
        }
    }

    /// Returns the recorded Git ODB start/end tree OIDs for `turn`, if any.
    pub(crate) fn turn_trees(&self, turn: u32) -> Option<TurnTrees> {
        self.core
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .turn_trees
            .get(&turn)
            .cloned()
    }

    /// Captures a local turn checkpoint under `refs/gitpulse/turns/` and emits a
    /// `mavi_turn_checkpoint` marker when a checkpoint ref was recorded or reused.
    /// Remote SSH sessions are intentionally skipped.
    fn capture_local_turn_checkpoint(
        &self,
        event: crate::engine::turn_checkpoint::TurnEvent,
        turn: u32,
    ) {
        let MaviTarget::Local { root } = &self.target else {
            return;
        };
        let label = format!(
            "mavi turn {} {}",
            turn,
            match event {
                crate::engine::turn_checkpoint::TurnEvent::TurnStart => "start",
                crate::engine::turn_checkpoint::TurnEvent::TurnEnd => "end",
            }
        );
        // Same capture config and ledger row as the hook and app paths, so a
        // Mavi turn shows up in the turn-checkpoint ledger like any other.
        let result = crate::engine::turn_checkpoint::capture_and_record_turn_checkpoint(
            root,
            &crate::engine::turn_checkpoint::CaptureRequest {
                event,
                session_id: Some(&self.id),
                label: Some(&label),
            },
        );
        if let Some(ref_name) = result.ref_name.as_deref() {
            self.note(
                "mavi_turn_checkpoint",
                json!({
                    "turn": turn,
                    "event": result.event.as_str(),
                    "outcome": result.outcome.as_str(),
                    "ref_name": ref_name,
                    "commit": result.commit,
                }),
            );
        }
    }

    /// Fingerprints the worktree again and records what moved during the turn,
    /// off the processor thread (git status can take seconds).
    fn finish_turn(self: &Arc<Self>, baseline: Option<Fingerprint>, turn: u32) {
        let Some(baseline) = baseline else {
            let no_repo = self.core.lock().unwrap_or_else(|p| p.into_inner()).no_repo;
            if let Some(files) = unbaselined_turn_files(no_repo, turn) {
                self.note("mavi_turn_files", files);
            }
            if !no_repo && matches!(self.target, MaviTarget::Local { .. }) {
                let me = Arc::clone(self);
                let _ = crate::supervisor::spawn_one_of_many("mavi-turn", SUBSYSTEM, move || {
                    me.capture_local_turn_checkpoint(
                        crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
                        turn,
                    );
                });
            }
            let me = Arc::clone(self);
            let _ = crate::supervisor::spawn_one_of_many("mavi-cache", SUBSYSTEM, move || {
                me.drain_processor();
                me.persist_cache();
            });
            return;
        };
        let target = self.target.clone();
        let me = Arc::clone(self);
        let _ = crate::supervisor::spawn_one_of_many("mavi-turn", SUBSYSTEM, move || {
            let end_tree_oid = capture_local_turn_tree(&target);
            if let Some(tree_oid) = end_tree_oid {
                let mut core = me.core.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = core.turn_trees.get_mut(&turn) {
                    entry.end_tree_oid = Some(tree_oid);
                }
            }
            match take_fingerprint(&target).and_then(|print| {
                print.ok_or_else(|| "The directory is no longer in a Git repository.".to_string())
            }) {
                Ok(after) => {
                    let moved = worktree::moved(&baseline, &after);
                    me.note(
                        "mavi_turn_files",
                        json!({"turn": turn, "available": true, "partial": baseline.partial || after.partial, "moved": moved}),
                    );
                }
                Err(reason) => {
                    me.note(
                        "mavi_turn_files",
                        json!({"turn": turn, "available": false, "reason": reason}),
                    );
                }
            }
            me.capture_local_turn_checkpoint(
                crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
                turn,
            );
            me.core.lock().unwrap_or_else(|p| p.into_inner()).finishing = false;
            me.drain_processor();
            me.persist_cache();
        });
    }
}

/// Computes `(delay_ms, resume_at_ms)` for a rate-limit cooldown.
///
/// - When `reset_at_ms` is present: waits until `reset_at_ms` plus small jitter (1.5s–5s).
/// - When `retry_after_ms` is present: waits `retry_after_ms` plus small jitter (1.5s–5s).
/// - When neither is present: jittered exponential backoff with a 30s floor and 15m ceiling.
pub(crate) fn compute_rate_limit_delay_ms(
    now_ms: u64,
    reset_at_ms: Option<u64>,
    retry_after_ms: Option<u64>,
    attempt: u32,
) -> (u64, u64) {
    let small_jitter_ms = 1_500 + (now_ms % 3_500);
    let delay_ms = if let Some(reset_at) = reset_at_ms {
        reset_at
            .saturating_sub(now_ms)
            .saturating_add(small_jitter_ms)
    } else if let Some(retry_after) = retry_after_ms {
        retry_after.saturating_add(small_jitter_ms)
    } else {
        let shift = attempt.saturating_sub(1).min(10);
        let base = RATE_LIMIT_BACKOFF_FLOOR_MS
            .saturating_mul(1u64 << shift)
            .min(RATE_LIMIT_BACKOFF_CEILING_MS);
        let jitter_cap = (base / 10).max(1_000);
        let jitter = now_ms % jitter_cap;
        base.saturating_add(jitter)
            .clamp(RATE_LIMIT_BACKOFF_FLOOR_MS, RATE_LIMIT_BACKOFF_CEILING_MS)
    };
    (delay_ms, now_ms.saturating_add(delay_ms))
}

/// Captures a private-index Git ODB tree OID for a local Mavi worktree.
/// Returns `None` for SSH remote threads (remote ODB writes are out of scope)
/// or if capture cannot run (e.g. non-git directory or parked merge).
fn capture_local_turn_tree(target: &MaviTarget) -> Option<String> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    let cfg = crate::engine::turn_checkpoint::CaptureConfig::production();
    crate::engine::turn_checkpoint::capture_worktree_tree(std::path::Path::new(root), &cfg)
        .ok()
        .map(|cap| cap.tree_oid)
}

/// Extracts context saturation, per-turn token usage, and rate-limit status
/// from Claude Code stream-json lines and Codex `mavi_codex_usage` events.
/// Returns `true` when `slot` changed.
fn update_context_telemetry(slot: &mut Option<MaviContextTelemetry>, value: &Value) -> bool {
    let before = slot.clone();
    fn ensure(slot: &mut Option<MaviContextTelemetry>) -> &mut MaviContextTelemetry {
        slot.get_or_insert_with(MaviContextTelemetry::default)
    }

    fn sum_claude_context_tokens(usage: &Value) -> Option<u64> {
        let input = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_create = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = input
            .saturating_add(cache_create)
            .saturating_add(cache_read);
        (total > 0).then_some(total)
    }

    match value.get("type").and_then(Value::as_str) {
        Some("autocompact_state") => {
            if let Some(v) = value.get("value").and_then(Value::as_object) {
                let t = ensure(slot);
                if let Some(window) = v.get("effective_window").and_then(Value::as_u64) {
                    t.context_window = Some(window);
                }
                if let Some(threshold) = v.get("threshold").and_then(Value::as_u64) {
                    t.autocompact_threshold = Some(threshold);
                }
                if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
                    t.autocompact_enabled = Some(enabled);
                }
            }
        }
        Some("stream_event") => {
            if let Some(ev) = value.get("event") {
                let usage = match ev.get("type").and_then(Value::as_str) {
                    Some("message_start") => ev.pointer("/message/usage"),
                    Some("message_delta") => ev.get("usage"),
                    _ => None,
                };
                if let Some(usage) = usage {
                    if let Some(used) = sum_claude_context_tokens(usage) {
                        ensure(slot).used_tokens = Some(used);
                    }
                }
            }
        }
        Some("assistant") => {
            if let Some(usage) = value.pointer("/message/usage") {
                if let Some(used) = sum_claude_context_tokens(usage) {
                    ensure(slot).used_tokens = Some(used);
                }
            }
        }
        Some("result") => {
            if let Some(models) = value.get("modelUsage").and_then(Value::as_object) {
                if let Some(window) = models
                    .values()
                    .filter_map(|m| m.get("contextWindow").and_then(Value::as_u64))
                    .find(|&w| w > 0)
                {
                    let t = ensure(slot);
                    // Prefer autocompact effective_window when already known; otherwise set model window.
                    if t.context_window.is_none() {
                        t.context_window = Some(window);
                    }
                }
            }
            if let Some(usage) = value.get("usage") {
                let t = ensure(slot);
                // The last iteration reflects the active context occupancy at turn end.
                let iter_used = usage
                    .get("iterations")
                    .and_then(Value::as_array)
                    .and_then(|iters| iters.last())
                    .and_then(sum_claude_context_tokens);
                if let Some(used) = iter_used.or_else(|| sum_claude_context_tokens(usage)) {
                    t.used_tokens = Some(used);
                }
                if let Some(in_tok) = sum_claude_context_tokens(usage) {
                    t.last_turn_input_tokens = Some(in_tok);
                }
                if let Some(out_tok) = usage.get("output_tokens").and_then(Value::as_u64) {
                    t.last_turn_output_tokens = Some(out_tok);
                }
            }
        }
        Some("rate_limit_event") => {
            if let Some(info) = value.get("rate_limit_info").and_then(Value::as_object) {
                let t = ensure(slot);
                if let Some(status) = info.get("status").and_then(Value::as_str) {
                    t.rate_limit_status = Some(status.to_owned());
                }
                if let Some(util) = info.get("utilization").and_then(Value::as_f64) {
                    t.rate_limit_utilization = Some(util);
                }
                if let Some(resets) = info
                    .get("resetsAt")
                    .or_else(|| info.get("resets_at"))
                    .and_then(Value::as_u64)
                {
                    t.rate_limit_resets_at = Some(resets);
                }
            }
        }
        Some("mavi_codex_usage") => {
            if let Some(usage) = value.get("token_usage").filter(|v| v.is_object()) {
                let t = ensure(slot);
                if let Some(window) = usage
                    .get("modelContextWindow")
                    .or_else(|| usage.get("model_context_window"))
                    .or_else(|| usage.get("contextWindow"))
                    .or_else(|| usage.get("context_window"))
                    .and_then(Value::as_u64)
                    .filter(|&w| w > 0)
                {
                    t.context_window = Some(window);
                }
                let last_bucket = usage
                    .get("last")
                    .or_else(|| usage.get("last_token_usage"))
                    .or_else(|| usage.get("lastTokenUsage"))
                    .or_else(|| usage.get("total"))
                    .or_else(|| usage.get("total_token_usage"))
                    .or_else(|| usage.get("totalTokenUsage"))
                    .unwrap_or(usage);
                let input = last_bucket
                    .get("inputTokens")
                    .or_else(|| last_bucket.get("input_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cached = last_bucket
                    .get("cachedInputTokens")
                    .or_else(|| last_bucket.get("cached_input_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = last_bucket
                    .get("outputTokens")
                    .or_else(|| last_bucket.get("output_tokens"))
                    .and_then(Value::as_u64);
                let total = last_bucket
                    .get("totalTokens")
                    .or_else(|| last_bucket.get("total_tokens"))
                    .or_else(|| last_bucket.get("usedTokens"))
                    .or_else(|| last_bucket.get("used_tokens"))
                    .and_then(Value::as_u64);
                let context_used = if input > 0 || cached > 0 {
                    Some(input.saturating_add(cached))
                } else {
                    total
                };
                if let Some(used) = context_used.filter(|&u| u > 0) {
                    t.used_tokens = Some(used);
                    t.last_turn_input_tokens = Some(used);
                }
                if let Some(out_tok) = output {
                    t.last_turn_output_tokens = Some(out_tok);
                }
            }
        }
        _ => {}
    }

    *slot != before
}

/// What a turn starts from, given the fingerprint read before it: the
/// fingerprint and a note for the page (`"partial"` when it was cut short), or
/// none. A remote directory outside Git (`Ok(None)`) is `"no_repo"`: nothing to
/// compare, and the page shows no warning for it, since the probe said so when
/// the thread started. A read that failed is `"unavailable"`, which the page
/// warns about.
fn turn_baseline(
    read: Result<Option<Fingerprint>, String>,
) -> (Option<Fingerprint>, Option<&'static str>) {
    match read {
        Ok(Some(print)) => {
            let partial = print.partial;
            (Some(print), partial.then_some("partial"))
        }
        Ok(None) => (None, Some("no_repo")),
        Err(_) => (None, Some("unavailable")),
    }
}

/// The `mavi_turn_files` line a turn with no baseline closes with: none outside
/// Git (there was never anything to list), otherwise "not available".
fn unbaselined_turn_files(no_repo: bool, turn: u32) -> Option<Value> {
    (!no_repo).then(|| json!({"turn": turn, "available": false}))
}

/// The fingerprint of a thread's worktree, wherever the agent runs: read here
/// for a local thread (paths relative to the root, as the page shortens the
/// agent's paths against it), over ssh for a remote one (absolute paths on the
/// host, the form the agent's own edit paths have there, since the page holds
/// no remote root). `None` for a remote directory that is not in a Git
/// repository.
fn take_fingerprint(target: &MaviTarget) -> Result<Option<Fingerprint>, String> {
    match target {
        MaviTarget::Local { root } => worktree::fingerprint(&PathBuf::from(root)).map(Some),
        MaviTarget::Ssh { host, dir } => super::ssh::remote_fingerprint(host, dir),
    }
}

fn resolve_local_git_root(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for ancestor in std::path::Path::new(trimmed).ancestors() {
        if ancestor.is_dir() && ancestor.join(".git").exists() {
            return Some(ancestor.to_string_lossy().into_owned());
        }
    }
    None
}

fn extract_result_usage(
    value: Option<&Value>,
) -> (Option<String>, crate::insights::spend::TokenUsage, f64) {
    let mut usage = crate::insights::spend::TokenUsage::default();
    let Some(val) = value else {
        return (None, usage, 0.0);
    };
    let mut model: Option<String> = None;
    let mut delta_usd = 0.0;

    if let Some(map) = val
        .get("model_usage_since_last_result")
        .and_then(Value::as_object)
    {
        for (key, entry) in map {
            if model.is_none() {
                let name = entry
                    .get("canonicalModel")
                    .and_then(Value::as_str)
                    .unwrap_or(key)
                    .trim();
                if !name.is_empty() {
                    model = Some(name.to_string());
                }
            }
            usage.input = usage.input.saturating_add(
                entry
                    .get("inputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.output = usage.output.saturating_add(
                entry
                    .get("outputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.cache_read = usage.cache_read.saturating_add(
                entry
                    .get("cacheReadInputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.cache_creation = usage.cache_creation.saturating_add(
                entry
                    .get("cacheCreationInputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.cache_creation_1h = usage.cache_creation_1h.saturating_add(
                entry
                    .get("cacheCreationEphemeral1hInputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.cache_creation_5m = usage.cache_creation_5m.saturating_add(
                entry
                    .get("cacheCreationEphemeral5mInputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            usage.web_search_requests = usage.web_search_requests.saturating_add(
                entry
                    .get("webSearchRequests")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            if let Some(c) = entry
                .get("costUSD")
                .and_then(Value::as_f64)
                .filter(|c| c.is_finite() && *c > 0.0)
            {
                delta_usd += c;
            }
        }
        return (model, usage, delta_usd);
    }

    if let Some(map) = val.get("modelUsage").and_then(Value::as_object) {
        if let Some((key, entry)) = map.iter().next() {
            let name = entry
                .get("canonicalModel")
                .and_then(Value::as_str)
                .unwrap_or(key)
                .trim();
            if !name.is_empty() {
                model = Some(name.to_string());
            }
        }
    }
    if let Some(u) = val.get("usage") {
        usage.input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        usage.output = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        usage.cache_read = u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        usage.cache_creation = u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        usage.cache_creation_1h = u
            .pointer("/cache_creation/ephemeral_1h_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        usage.cache_creation_5m = u
            .pointer("/cache_creation/ephemeral_5m_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        usage.web_search_requests = u
            .pointer("/server_tool_use/web_search_requests")
            .and_then(Value::as_u64)
            .unwrap_or(0);
    }
    (model, usage, delta_usd)
}

/// Calls `each` with every line of `reader`, without the newline. A line
/// longer than [`MAX_READ_LINE`] is replaced by a marker and skipped to its
/// end, so one runaway line cannot exhaust memory.
pub(crate) fn read_lines(reader: impl Read, mut each: impl FnMut(String)) {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut buf: Vec<u8> = Vec::new();
    let mut overflow = 0usize;
    loop {
        let available = match reader.fill_buf() {
            Ok([]) => break,
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (chunk, found) = match available.iter().position(|b| *b == b'\n') {
            Some(at) => (&available[..at], true),
            None => (available, false),
        };
        if overflow > 0 || buf.len() + chunk.len() > MAX_READ_LINE {
            overflow += chunk.len() + buf.len();
            buf.clear();
        } else {
            buf.extend_from_slice(chunk);
        }
        let used = chunk.len() + usize::from(found);
        reader.consume(used);
        if found {
            if overflow > 0 {
                each(wire::synthetic(
                    "mavi_truncated",
                    json!({"bytes": overflow}),
                ));
                overflow = 0;
            } else {
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches('\r')
                    .to_owned();
                if !line.trim().is_empty() {
                    each(line);
                }
            }
            buf.clear();
        }
    }
    if !buf.is_empty() {
        each(String::from_utf8_lossy(&buf).into_owned());
    }
}

fn describe_exit(status: std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exited with code {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("stopped by signal {signal}");
        }
    }
    "ended".into()
}

/// Waits for the agent to exit, polling so a stop or a kill can reach it in
/// the meantime. The reap goes through its registration, which forgets the pid
/// at the moment it stops being ours.
fn reap(
    held: &Mutex<Option<Child>>,
    registration: &crate::procguard::Registration,
) -> std::io::Result<std::process::ExitStatus> {
    loop {
        {
            let mut guard = held.lock().unwrap_or_else(|p| p.into_inner());
            let Some(child) = guard.as_mut() else {
                return Err(std::io::Error::other("the agent was already reaped"));
            };
            match registration.poll(|| child.try_wait()) {
                Ok(Some(status)) => {
                    guard.take();
                    return Ok(status);
                }
                Ok(None) => {}
                Err(e) => {
                    guard.take();
                    return Err(e);
                }
            }
        }
        std::thread::sleep(WAIT_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_outside_git_has_no_baseline_and_no_warning() {
        let print = Fingerprint {
            partial: true,
            ..Fingerprint::default()
        };
        assert_eq!(
            turn_baseline(Ok(Some(print.clone()))),
            (Some(print), Some("partial"))
        );
        assert_eq!(
            turn_baseline(Ok(Some(Fingerprint::default()))),
            (Some(Fingerprint::default()), None)
        );
        assert_eq!(turn_baseline(Ok(None)), (None, Some("no_repo")));
        assert_eq!(
            turn_baseline(Err("ssh: unreachable".into())),
            (None, Some("unavailable"))
        );
        // Outside Git a turn closes with nothing; after a failed read, with
        // "not available".
        assert_eq!(unbaselined_turn_files(true, 3), None);
        assert_eq!(
            unbaselined_turn_files(false, 3),
            Some(json!({"turn": 3, "available": false}))
        );
    }
    // The process-level tests below drive a shell-script fake agent, so they
    // and their helpers are Unix-only; on Windows the helpers would be dead
    // code, which `-D warnings` rejects.
    #[cfg(unix)]
    use crate::procguard::LockedSpawn;
    #[cfg(unix)]
    use std::time::Instant;

    #[cfg(unix)]
    type Seen = Arc<Mutex<Vec<(&'static str, Value)>>>;

    #[cfg(unix)]
    fn collector() -> (Emit, Seen) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        (
            Arc::new(move |name, value| sink.lock().unwrap().push((name, value))),
            seen,
        )
    }

    #[cfg(unix)]
    fn wait_for(
        seen: &Arc<Mutex<Vec<(&'static str, Value)>>>,
        what: impl Fn(&[(&'static str, Value)]) -> bool,
    ) {
        let reached = crate::test_support::wait_until(Duration::from_secs(10), || {
            what(&seen.lock().unwrap())
        });
        assert!(reached, "timed out; saw {:?}", seen.lock().unwrap());
    }

    #[cfg(unix)]
    fn lines_of(seen: &[(&'static str, Value)]) -> Vec<Value> {
        seen.iter()
            .filter(|(name, _)| *name == EVENT)
            .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
            .map(|e| serde_json::from_str(e["line"].as_str().unwrap()).unwrap_or(Value::Null))
            .collect()
    }

    /// A fake agent that asks `AskUserQuestion` (two questions, one multi
    /// select) and writes the first line the host sends back to `answer.json`.
    /// Returns the session, the temp dir (kept alive) and the event collector.
    #[cfg(unix)]
    fn asking_session() -> (Arc<Session>, tempfile::TempDir, Seen) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut git = Command::new("git");
        assert!(crate::test_support::pin_git(&mut git)
            .args(["init", "-q"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(root);
        let root_text = root.to_string_lossy().into_owned();
        let script = r#"read first
echo '{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456","tools":["AskUserQuestion"]}'
echo '{"type":"control_request","request_id":"q1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which audit scope?","header":"Scope","multiSelect":false,"options":[{"label":"Quick","description":"fast"},{"label":"Full","description":"slow"}]},{"question":"Which checks?","header":"Checks","multiSelect":true,"options":[{"label":"lint","description":"l"},{"label":"tests","description":"t"}]}]},"tool_use_id":"t1"}}'
read answer
echo "$answer" > answer.json
echo '{"type":"result","subtype":"success","total_cost_usd":0.1}'
read never
"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "t".into(),
            MaviTarget::Local { root: root_text },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        session.send("audit").unwrap();
        wait_for(&seen, |s| {
            s.iter()
                .any(|(n, v)| *n == STATUS_EVENT && v["phase"] == "approval")
        });
        (session, dir, seen)
    }

    #[cfg(unix)]
    fn written_answer(dir: &tempfile::TempDir) -> Value {
        let path = dir.path().join("answer.json");
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if text.ends_with('\n') {
                    return serde_json::from_str(&text).unwrap();
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the agent never received an answer");
    }

    /// The incident: Allow on a question echoed the input with no `answers`,
    /// so Claude Code reported "The user did not answer the questions".
    #[cfg(unix)]
    #[test]
    fn a_question_answer_carries_the_chosen_labels_keyed_by_question_text() {
        let (session, dir, _seen) = asking_session();
        let answers = r#"{"answers":{"Which audit scope?":"Full","Which checks?":"lint, tests"}}"#;
        session
            .answer("q1", wire::Decision::Allow, Some(answers))
            .unwrap();
        let line = written_answer(&dir);
        let response = &line["response"]["response"];
        assert_eq!(response["behavior"], "allow");
        assert_eq!(
            response["updatedInput"]["answers"]["Which audit scope?"],
            "Full"
        );
        assert_eq!(
            response["updatedInput"]["answers"]["Which checks?"],
            "lint, tests"
        );
        assert_eq!(
            response["updatedInput"]["questions"][0]["question"], "Which audit scope?",
            "the agent's own questions are echoed, not the page's"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_question_cannot_be_allowed_without_answers_or_with_foreign_keys() {
        let (session, dir, _seen) = asking_session();
        // A bare Allow used to answer "no answers"; it is refused and the
        // request stays open.
        assert!(session.answer("q1", wire::Decision::Allow, None).is_err());
        assert!(session
            .answer("q1", wire::Decision::Allow, Some(r#"{"answers":{}}"#))
            .is_err());
        let foreign = r#"{"answers":{"Which audit scope?":"Full","Which checks?":"lint","Rm everything?":"yes"}}"#;
        assert!(session
            .answer("q1", wire::Decision::Allow, Some(foreign))
            .is_err());
        let blank = r#"{"answers":{"Which audit scope?":"  ","Which checks?":"lint"}}"#;
        assert!(session
            .answer("q1", wire::Decision::Allow, Some(blank))
            .is_err());
        let missing = r#"{"answers":{"Which audit scope?":"Full"}}"#;
        assert!(session
            .answer("q1", wire::Decision::Allow, Some(missing))
            .is_err());
        assert!(!dir.path().join("answer.json").exists());
        // Still open and answerable. A free-text answer is the person's text.
        let ok =
            r#"{"answers":{"Which audit scope?":"only the mavi folder","Which checks?":"lint"}}"#;
        session
            .answer("q1", wire::Decision::Allow, Some(ok))
            .unwrap();
        let line = written_answer(&dir);
        assert_eq!(
            line["response"]["response"]["updatedInput"]["answers"]["Which audit scope?"],
            "only the mavi folder"
        );
    }

    #[cfg(unix)]
    #[test]
    fn declining_a_question_says_it_is_not_consent() {
        let (session, dir, _seen) = asking_session();
        session.answer("q1", wire::Decision::Deny, None).unwrap();
        let line = written_answer(&dir);
        let response = &line["response"]["response"];
        assert_eq!(response["behavior"], "deny");
        let message = response["message"].as_str().unwrap();
        assert!(message.contains("declined"), "{message}");
        assert!(message.contains("not consent"), "{message}");
    }

    #[test]
    fn read_lines_bounds_runaway_lines() {
        let mut input = b"a\n\nb\r\n".to_vec();
        input.extend(vec![b'x'; MAX_READ_LINE + 10]);
        input.extend(b"\nc");
        let mut got = Vec::new();
        read_lines(&input[..], |l| got.push(l));
        assert_eq!(got[0], "a");
        assert_eq!(got[1], "b");
        assert!(got[2].contains("mavi_truncated"));
        assert_eq!(got[3], "c");
    }

    /// A fake agent (a shell script) that echoes stream-json the way Claude
    /// Code does: an init, a permission request, then a result.
    #[cfg(unix)]
    #[test]
    fn a_session_relays_lines_tracks_approvals_and_records_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            assert!(crate::test_support::pin_git(&mut command)
                .args([
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "user.name=t",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .current_dir(root)
                .status_locked()
                .unwrap()
                .success())
        };
        git(&["init", "-q"]);
        // The agent and its turn reads start through the trust-admitting seam.
        crate::test_support::trust_repo(root);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        let root_text = root.to_string_lossy().into_owned();
        let script = format!(
            r#"read first
echo '{{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456","tools":["Edit"]}}'
echo '{{"type":"assistant","message":{{"id":"m1","content":[{{"type":"tool_use","id":"t1","name":"Edit","input":{{"file_path":"{root_text}/a.txt","old_string":"a","new_string":"b"}}}}]}}}}'
echo '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"Edit","input":{{"file_path":"{root_text}/a.txt"}},"tool_use_id":"t1"}}}}'
read answer
echo "$answer" > answer.json
echo b > a.txt
echo shell > made-by-shell.txt
echo 'warning on stderr' >&2
echo '{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"ok"}}]}}}}'
echo '{{"type":"result","subtype":"success","total_cost_usd":0.5}}'
read never
"#
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]).current_dir(root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "t".into(),
            MaviTarget::Local {
                root: root_text.clone(),
            },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        assert_eq!(session.summary().phase, MaviPhase::Ready);
        session.send("change a").unwrap();
        wait_for(&seen, |s| {
            s.iter()
                .any(|(n, v)| *n == STATUS_EVENT && v["phase"] == "approval")
        });
        assert!(
            session.send("again").is_err(),
            "a second turn is refused while one runs"
        );
        assert!(session.answer("nope", wire::Decision::Allow, None).is_err());
        session.answer("r1", wire::Decision::Allow, None).unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_turn_files")
        });
        // stderr is its own pipe: its line may land after the turn's.
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_stderr")
        });

        let summary = session.summary();
        assert_eq!(summary.phase, MaviPhase::Idle);
        assert_eq!(summary.turns, 1);
        assert_eq!(summary.cost_usd, 0.5);
        assert_eq!(summary.last_turn.as_deref(), Some("ok"));
        assert_eq!(summary.touched, vec!["a.txt"]);
        assert_eq!(
            summary.conversation_id.as_deref(),
            Some("0d235a3d-03cf-44a9-ad04-effb59321456")
        );

        let lines = lines_of(&seen.lock().unwrap());
        let kinds: Vec<&str> = lines
            .iter()
            .map(|l| l["type"].as_str().unwrap_or("?"))
            .collect();
        // A local session records a turn-start checkpoint marker before the
        // user's line; the user's line is the first of the conversation itself.
        assert_eq!(
            kinds.iter().find(|kind| **kind != "mavi_turn_checkpoint"),
            Some(&"mavi_user")
        );
        assert!(kinds.contains(&"mavi_answered"));
        assert!(kinds.contains(&"mavi_stderr"));
        let turn = lines
            .iter()
            .find(|l| l["type"] == "mavi_turn_files")
            .unwrap();
        let moved: Vec<&str> = turn["moved"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap())
            .collect();
        assert!(
            moved.contains(&"a.txt") && moved.contains(&"made-by-shell.txt"),
            "{moved:?}"
        );

        // The answer echoed the agent's own input.
        let answer: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("answer.json")).unwrap())
                .unwrap();
        assert_eq!(
            answer["response"]["response"]["updatedInput"]["file_path"],
            format!("{root_text}/a.txt")
        );

        // MaviReplay returns every kept line, and nothing before the cursor.
        let (all, next) = session.replay(0);
        assert!(all.len() >= 6);
        let (tail, _) = session.replay(next - 1);
        assert!(tail.len() <= 1);

        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
        assert!(session.send("after").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn ssh_session_retries_transient_255_disconnect_before_ending() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("attempts.txt");
        let marker_first = marker.clone();
        let make_cmd = move |conv_id: Option<&str>,
                             _mode: &str,
                             _model: Option<&str>,
                             _effort: Option<&str>|
              -> Result<Command, String> {
            let marker_path = marker_first.to_string_lossy().into_owned();
            let conv = conv_id.unwrap_or("none").to_owned();
            let script = format!(
                r#"
count=$(wc -l < "{marker_path}" 2>/dev/null || echo 0)
count=$((count + 1))
echo "attempt:$count conv:{conv}" >> "{marker_path}"
if [ "$count" -eq 1 ]; then
  read first
  echo '{{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456","tools":[]}}'
  echo 'Connection closed by remote host' >&2
  exit 255
fi
read next
echo '{{"type":"result","subtype":"success","total_cost_usd":0.2}}'
read hold
"#
            );
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &script]).current_dir(dir.path());
            Ok(cmd)
        };
        let initial = make_cmd(None, "ask", None, None).unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(20), Duration::from_millis(20)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new(make_cmd),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-flap".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        session.send("hello before flap").unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_reconnected")
        });
        assert_ne!(
            session.summary().phase,
            MaviPhase::Ended,
            "transient SSH flap should not transition to Ended"
        );
        // Wait briefly for processor to finish settling `reconnecting = false`.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if session.send("after reconnect").is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        wait_for(&seen, |s| {
            s.iter()
                .any(|(n, v)| *n == STATUS_EVENT && v["phase"] == "idle" && v["turns"] == 2)
        });
        let attempts_log = std::fs::read_to_string(&marker).unwrap();
        assert!(
            attempts_log.contains("attempt:2 conv:0d235a3d-03cf-44a9-ad04-effb59321456"),
            "reconnect must pass observed conversation_id: {attempts_log}"
        );
        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_reconnect_emits_reconnecting_summary_flag() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("reconnecting-flag.txt");
        let marker_first = marker.clone();
        let make_cmd = move |conv_id: Option<&str>,
                             _mode: &str,
                             _model: Option<&str>,
                             _effort: Option<&str>|
              -> Result<Command, String> {
            let marker_path = marker_first.to_string_lossy().into_owned();
            let conv = conv_id.unwrap_or("none").to_owned();
            let script = format!(
                r#"
count=$(wc -l < "{marker_path}" 2>/dev/null || echo 0)
count=$((count + 1))
echo "attempt:$count conv:{conv}" >> "{marker_path}"
if [ "$count" -eq 1 ]; then
  read first
  echo '{{"type":"system","subtype":"init","session_id":"1d235a3d-03cf-44a9-ad04-effb59321456","tools":[]}}'
  echo 'Connection closed by remote host' >&2
  exit 255
fi
read hold
"#
            );
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &script]).current_dir(dir.path());
            Ok(cmd)
        };
        let initial = make_cmd(None, "ask", None, None).unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(20)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new(make_cmd),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-reconnecting-flag".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        assert!(!session.summary().reconnecting);
        session.send("hello before drop").unwrap();

        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_reconnected")
        });

        let saw_reconnecting_true = seen
            .lock()
            .unwrap()
            .iter()
            .any(|(n, v)| *n == STATUS_EVENT && v["reconnecting"].as_bool() == Some(true));
        assert!(
            saw_reconnecting_true,
            "expected STATUS_EVENT with reconnecting=true during SSH flap"
        );
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || !session.summary().reconnecting
        ));

        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert!(!session.summary().reconnecting);
        assert_eq!(session.summary().phase, MaviPhase::Ended);
    }

    #[cfg(unix)]
    #[test]
    fn persist_cache_in_round_trips_turn_files_and_redacts_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read hold"]).current_dir(dir.path());
        let (emit, seen) = collector();
        let session = Session::spawn(
            "mavi-cache-rt".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        session.set_thread_key(Some("thread-roundtrip".into()));
        session.note(
            "mavi_user",
            json!({
                "turn": 1,
                "text": "token ghp_0123456789abcdefghijklmnopqrstuvwxyz",
                "at": 100
            }),
        );
        session.note(
            "mavi_turn_files",
            json!({
                "turn": 1,
                "available": true,
                "partial": false,
                "moved": [{ "path": "src/lib.rs", "code": " M" }]
            }),
        );
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_turn_files")
        });

        session.persist_cache_in(dir.path()).unwrap();

        let loaded = super::super::cache::load_history_in(dir.path(), "thread-roundtrip", None)
            .expect("expected cached history to load");
        assert!(loaded
            .lines
            .iter()
            .any(|l| l.contains("mavi_turn_files") && l.contains("src/lib.rs")));
        assert!(
            loaded
                .lines
                .iter()
                .all(|l| !l.contains("ghp_0123456789abcdefghijklmnopqrstuvwxyz")),
            "credentials must be redacted before writing replay cache"
        );

        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
    }

    #[cfg(unix)]
    #[test]
    fn ssh_reconnecting_phase_is_emitted_blocks_send_and_restores_ready_or_idle() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let marker = dir.path().join("count.txt");
        let marker_clone = marker.clone();
        let make_cmd = move |_conv_id: Option<&str>,
                             _mode: &str,
                             _model: Option<&str>,
                             _effort: Option<&str>|
              -> Result<Command, String> {
            let p = marker_clone.to_string_lossy().into_owned();
            let script = format!(
                r#"
count=$(wc -l < "{p}" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" >> "{p}"
if [ "$count" -eq 1 ]; then
  echo 'Connection reset by peer' >&2
  exit 255
fi
read hold
"#
            );
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &script]).current_dir(&dir_path);
            Ok(cmd)
        };
        let initial = make_cmd(None, "ask", None, None).unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            // Long enough to observe MaviPhase::Reconnecting while waiting.
            delays: vec![Duration::from_millis(250)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new(make_cmd),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-phase".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        wait_for(&seen, |s| {
            s.iter()
                .any(|(n, v)| *n == STATUS_EVENT && v["phase"] == "reconnecting")
        });
        assert_eq!(session.summary().phase, MaviPhase::Reconnecting);
        let send_err = session.send("during drop").unwrap_err();
        assert!(send_err.contains("Reconnecting SSH session"), "{send_err}");

        // Since 0 turns were sent, Reconnected restores MaviPhase::Ready.
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_reconnected")
        });
        wait_for(&seen, |s| {
            s.iter()
                .rev()
                .find(|(n, _)| *n == STATUS_EVENT)
                .is_some_and(|(_, v)| v["phase"] == "ready")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ready);

        // Directory attachment is rejected on SSH before any transfer.
        let dir_att = vec![wire::MaviAttachmentInput {
            path: Some(dir.path().to_string_lossy().into_owned()),
            name: "dir".into(),
            kind: "directory".into(),
            mime_type: None,
            data_base64: None,
            size_bytes: None,
            element_context: None,
        }];
        let err = session
            .send_with_attachments("check dir", &dir_att)
            .unwrap_err();
        assert_eq!(err, wire::SSH_DIRECTORY_ATTACHMENT_ERROR);

        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_reconnect_is_built_in_the_mode_the_thread_is_in_now() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("reconnect-modes.txt");
        // The first agent confirms a live switch to plan, reads one more line
        // so the switch is applied before it drops, then drops like a lost
        // ssh link.
        let first = r#"
read line1
id1=$(printf '%s' "$line1" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"plan"}}}\n' "$id1"
read line2
echo 'Connection closed by remote host' >&2
exit 255
"#;
        let mut initial = Command::new("sh");
        initial.args(["-c", first]).current_dir(dir.path());
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(20), Duration::from_millis(20)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                let marker = marker.clone();
                move |_, mode: &str, _, _| {
                    std::fs::write(&marker, mode).map_err(|e| e.to_string())?;
                    let mut cmd = Command::new("sh");
                    cmd.args(["-c", "read hold"]).current_dir(&root);
                    Ok(cmd)
                }
            }),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-mode".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "edit".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();
        let switched = session.set_mode("inspect".into(), "plan").unwrap();
        assert_eq!(switched.mode, "inspect");
        session.send("drop now").unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_reconnected")
        });
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "inspect",
            "the reconnect must carry the mode the person switched to, not the start mode"
        );
        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
    }

    #[cfg(unix)]
    #[test]
    fn ssh_session_stops_retrying_after_bounded_attempts_or_permanent_error() {
        // Case 1: bounded retries exhausted -> Ended.
        let dir = tempfile::tempdir().unwrap();
        let mut initial = Command::new("sh");
        initial
            .args(["-c", "echo 'Network is unreachable' >&2; exit 255"])
            .current_dir(dir.path());
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(10), Duration::from_millis(10)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                move |_, _, _, _| {
                    let mut cmd = Command::new("sh");
                    cmd.args(["-c", "echo 'Network is unreachable' >&2; exit 255"])
                        .current_dir(&root);
                    Ok(cmd)
                }
            }),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-exhaust".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
        let reconnect_notes = lines_of(&seen.lock().unwrap())
            .into_iter()
            .filter(|l| l["type"] == "mavi_reconnecting")
            .count();
        assert_eq!(reconnect_notes, 2);

        // Case 2: permanent auth refusal does NOT retry at all.
        let mut perm_cmd = Command::new("sh");
        perm_cmd
            .args(["-c", "echo 'Permission denied (publickey).' >&2; exit 255"])
            .current_dir(dir.path());
        let (emit2, seen2) = collector();
        let policy2 = ReconnectPolicy {
            delays: vec![Duration::from_millis(10), Duration::from_millis(10)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                move |_, _, _, _| {
                    let mut cmd = Command::new("sh");
                    cmd.args(["-c", "exit 0"]).current_dir(&root);
                    Ok(cmd)
                }
            }),
        };
        let perm_session = Session::spawn_with_reconnect(
            "ssh-auth".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            perm_cmd,
            emit2,
            super::super::history::History::default(),
            Some(policy2),
        )
        .unwrap();
        wait_for(&seen2, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(perm_session.summary().phase, MaviPhase::Ended);
        assert!(
            !lines_of(&seen2.lock().unwrap())
                .iter()
                .any(|l| l["type"] == "mavi_reconnecting"),
            "permanent auth refusal must not retry"
        );
    }

    /// A refusal reaches `stderr_tail` through the processor, like every
    /// line. Here the processor is held emitting an earlier batch when ssh
    /// prints "Permission denied" and exits, so the line is still queued when
    /// the wait loop decides whether the exit was a dropped connection. It read
    /// an empty tail, and retried a refusal that retrying cannot change.
    #[cfg(unix)]
    #[test]
    fn a_refusal_still_queued_behind_a_held_batch_is_not_retried() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held");
        // Prints its refusal only once the processor is held (bounded, so a
        // failed test leaves no loop behind).
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "echo line; i=0; while [ ! -e held ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done; \
                 echo 'Permission denied (publickey).' >&2; exit 255",
            ])
            .current_dir(dir.path());
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let (open, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let test_thread = std::thread::current().id();
        let emit: Emit = Arc::new({
            let seen = Arc::clone(&seen);
            let held = held.clone();
            move |name, value| {
                seen.lock().unwrap().push((name, value));
                // The first thing the processor emits holds it until the test
                // opens the gate (or ends, which drops the sender).
                if std::thread::current().id() != test_thread && !held.exists() {
                    std::fs::write(&held, "").unwrap();
                    let _ = gate.lock().unwrap().recv();
                }
            }
        });
        let retries = Arc::new(AtomicUsize::new(0));
        let (retried, a_retry) = mpsc::channel::<()>();
        let retried = Mutex::new(retried);
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(10)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                let retries = Arc::clone(&retries);
                move |_, _, _, _| {
                    retries.fetch_add(1, Ordering::SeqCst);
                    let _ = retried.lock().unwrap().send(());
                    let mut cmd = Command::new("sh");
                    cmd.args(["-c", "exit 0"]).current_dir(&root);
                    Ok(cmd)
                }
            }),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-refusal-queued".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            command,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();
        assert!(
            crate::test_support::wait_until(Duration::from_secs(10), || held.exists()),
            "the processor never emitted the first line"
        );
        // Held for a third of the wait loop's own bound: long enough for a
        // retry to start if one is coming, and it ends early when one does.
        // Not `wait_until`: that stretches its limit under coverage and load,
        // here to past the bound, and the wait loop is then right to stop
        // waiting for a processor that has not answered.
        let _ = a_retry.recv_timeout(READER_DRAIN / 3);
        open.send(()).unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
        assert_eq!(
            retries.load(Ordering::SeqCst),
            0,
            "a permanent refusal was retried"
        );
        assert!(
            !lines_of(&seen.lock().unwrap())
                .iter()
                .any(|l| l["type"] == "mavi_reconnecting"),
            "a permanent refusal was announced as a reconnect"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ssh_session_resets_reconnect_attempts_after_stable_window() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let make_cmd = {
            let root = dir.path().to_path_buf();
            let runs = Arc::clone(&runs);
            move |_: Option<&str>, _: &str, _: Option<&str>, _: Option<&str>| {
                let run = runs.fetch_add(1, Ordering::SeqCst);
                let script = if run < 4 {
                    // Stay alive past `stable_after` (50ms), then drop like a transient SSH flap.
                    "sleep 0.15; echo 'Connection reset by peer' >&2; exit 255"
                } else {
                    "read hold"
                };
                let mut cmd = Command::new("sh");
                cmd.args(["-c", script]).current_dir(&root);
                Ok(cmd)
            }
        };
        let initial = make_cmd(None, "ask", None, None).unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(10), Duration::from_millis(10)],
            stable_after: Duration::from_millis(50),
            factory: Arc::new(make_cmd),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-multi-flap".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .filter(|l| l["type"] == "mavi_reconnected")
                .count()
                >= 4
        });
        assert_ne!(
            session.summary().phase,
            MaviPhase::Ended,
            "separated transient flaps after stable windows should not end the session"
        );
        let reconnecting_attempts: Vec<u64> = lines_of(&seen.lock().unwrap())
            .into_iter()
            .filter(|l| l["type"] == "mavi_reconnecting")
            .filter_map(|l| l["attempt"].as_u64())
            .collect();
        assert_eq!(
            reconnecting_attempts,
            vec![1, 1, 1, 1],
            "each flap after a stable window should restart at attempt 1"
        );
        session.stop();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_session_exhausts_retries_on_rapid_drops_shorter_than_stable_window() {
        let dir = tempfile::tempdir().unwrap();
        let make_cmd = {
            let root = dir.path().to_path_buf();
            move |_: Option<&str>, _: &str, _: Option<&str>, _: Option<&str>| {
                let mut cmd = Command::new("sh");
                cmd.args([
                    "-c",
                    "sleep 0.02; echo 'Connection closed by remote host' >&2; exit 255",
                ])
                .current_dir(&root);
                Ok(cmd)
            }
        };
        let initial = make_cmd(None, "ask", None, None).unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(10), Duration::from_millis(10)],
            stable_after: Duration::from_secs(5),
            factory: Arc::new(make_cmd),
        };
        let session = Session::spawn_with_reconnect(
            "ssh-rapid-drop".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            None,
            None,
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(
            session.summary().phase,
            MaviPhase::Ended,
            "rapid drops shorter than stable_after must exhaust retries and end the session"
        );
        let reconnecting_attempts: Vec<u64> = lines_of(&seen.lock().unwrap())
            .into_iter()
            .filter(|l| l["type"] == "mavi_reconnecting")
            .filter_map(|l| l["attempt"].as_u64())
            .collect();
        assert_eq!(
            reconnecting_attempts,
            vec![1, 2],
            "rapid drops must increment attempts through exhaustion without resetting"
        );
    }

    #[cfg(unix)]
    #[test]
    fn send_with_attachments_emits_lightweight_mavi_user_and_writes_multimodal_wire() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut git = Command::new("git");
        assert!(crate::test_support::pin_git(&mut git)
            .args(["init", "-q"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(root);
        let img = root.join("shot.png");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        std::fs::write(&img, png).unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let script = r#"read line
echo "$line" > sent.json
echo '{"type":"result","subtype":"success","total_cost_usd":0.1}'
read never
"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "att".into(),
            MaviTarget::Local {
                root: root_text.clone(),
            },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        let inputs = vec![
            wire::MaviAttachmentInput {
                path: Some(img.to_string_lossy().into_owned()),
                name: "shot.png".into(),
                kind: "image".into(),
                mime_type: Some("image/png".into()),
                data_base64: None,
                size_bytes: Some(png.len() as u64),
                element_context: None,
            },
            wire::MaviAttachmentInput {
                path: Some(root.join("src/app.rs").to_string_lossy().into_owned()),
                name: "app.rs".into(),
                kind: "file".into(),
                mime_type: None,
                data_base64: None,
                size_bytes: Some(42),
                element_context: None,
            },
        ];
        session
            .send_with_attachments("look at this", &inputs)
            .unwrap();
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_turn_files")
        });

        let sent: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("sent.json")).unwrap())
                .unwrap();
        let content = sent["message"]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert!(content[1]["text"]
            .as_str()
            .unwrap()
            .contains("- src/app.rs (file)"));

        let lines = lines_of(&seen.lock().unwrap());
        let user_line = lines.iter().find(|l| l["type"] == "mavi_user").unwrap();
        assert_eq!(user_line["text"], "look at this");
        assert_eq!(user_line["attachments"].as_array().unwrap().len(), 2);
        let user_raw = user_line.to_string();
        assert!(!user_raw.contains("previewDataUrl"));
        assert!(!user_raw.contains("data:image"));
        assert!(!user_raw.contains("iVBOR"));

        session.stop();
    }

    #[cfg(unix)]
    #[test]
    fn set_mode_updates_summary_emits_note_and_handles_rejections_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut git = Command::new("git");
        assert!(crate::test_support::pin_git(&mut git)
            .args(["init", "-q"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(root);
        let root_text = root.to_string_lossy().into_owned();

        // Fake agent: replies success to req 1, error to req 2, then exits on req 3 without replying.
        let script = r#"
read line1
echo "$line1" > req1.json
id1=$(printf '%s' "$line1" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"acceptEdits"}}}\n' "$id1"

read line2
echo "$line2" > req2.json
id2=$(printf '%s' "$line2" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"Cannot set permission mode to bypassPermissions","error_code":"bypass_not_launched"}}\n' "$id2"

read line3
exit 0
"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "mode-test".into(),
            MaviTarget::Local { root: root_text },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        // 1. Same-mode no-op returns current summary without writing to stdin.
        let noop = session.set_mode("ask".into(), "default").unwrap();
        assert_eq!(noop.mode, "ask");
        assert!(!root.join("req1.json").exists());

        // 2. Live switch success: updates summary, emits mavi_mode note and mavi-status.
        let updated = session.set_mode("edit".into(), "acceptEdits").unwrap();
        assert_eq!(updated.mode, "edit");
        assert_eq!(session.summary().mode, "edit");
        let req1: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("req1.json")).unwrap())
                .unwrap();
        assert_eq!(req1["type"], "control_request");
        assert_eq!(req1["request"]["subtype"], "set_permission_mode");
        assert_eq!(req1["request"]["mode"], "acceptEdits");
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .any(|l| l["type"] == "mavi_mode" && l["mode"] == "edit")
        });
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|(n, v)| *n == STATUS_EVENT && v["mode"] == "edit"));

        // 3. Agent error rejection (bypass_not_launched) translates to friendly text,
        // leaves Summary.mode unchanged, and emits no mavi_mode.
        let err = session
            .set_mode("bypass".into(), "bypassPermissions")
            .unwrap_err();
        assert!(
            err.contains("Stop and resume the thread in Bypass mode"),
            "{err}"
        );
        assert_eq!(session.summary().mode, "edit");
        assert!(!lines_of(&seen.lock().unwrap())
            .iter()
            .any(|l| l["type"] == "mavi_mode" && l["mode"] == "bypass"));

        // 4. Process exits while awaiting control_response: fails promptly instead of timing out.
        let started = Instant::now();
        let exit_err = session.set_mode("inspect".into(), "plan").unwrap_err();
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(5)),
            "set_mode hung on exit: {:?}",
            started.elapsed()
        );
        assert!(exit_err.contains("ended"), "{exit_err}");
        assert_eq!(session.summary().mode, "edit");

        // 5. Ended session refuses mode changes immediately and never emits mavi_mode after mavi_exit.
        wait_for(&seen, |s| {
            lines_of(s).iter().any(|l| l["type"] == "mavi_exit")
        });
        assert_eq!(session.summary().phase, MaviPhase::Ended);
        let ended_err = session.set_mode("ask".into(), "default").unwrap_err();
        assert!(ended_err.contains("ended"), "{ended_err}");
        let late_status = session.take_line(
            r#"{"type":"system","subtype":"status","status":null,"permissionMode":"bypassPermissions"}"#
                .into(),
        );
        assert!(
            late_status.control_entry.is_none(),
            "ended session must not emit mavi_mode after mavi_exit"
        );
        assert_eq!(session.summary().mode, "edit");
        let all_lines = lines_of(&seen.lock().unwrap());
        let exit_idx = all_lines
            .iter()
            .position(|l| l["type"] == "mavi_exit")
            .unwrap();
        assert!(
            !all_lines[exit_idx + 1..]
                .iter()
                .any(|l| l["type"] == "mavi_mode"),
            "no mavi_mode may follow mavi_exit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn set_mode_rejects_concurrent_handles_clamp_timeout_reconcile_and_status_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut git = Command::new("git");
        assert!(crate::test_support::pin_git(&mut git)
            .args(["init", "-q"])
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(root);
        let root_text = root.to_string_lossy().into_owned();

        // Fake agent script:
        // 1) req1: waits until `release1` exists, then replies success with `acceptEdits` + matching `system/status`
        // 2) req2: clamps requested `bypassPermissions` back to `default`
        // 3) req3: delays 0.35s (caller uses 0.12s timeout), then replies success with `bypassPermissions`
        // 4) emits autonomous `system/status` `plan` twice (Exit/EnterPlanMode)
        let script = r#"
read line1
id1=$(printf '%s' "$line1" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
touch got1
while [ ! -f release1 ]; do sleep 0.02; done
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"acceptEdits"}}}\n' "$id1"
printf '{"type":"system","subtype":"status","status":null,"permissionMode":"acceptEdits"}\n'

read line2
id2=$(printf '%s' "$line2" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"default"}}}\n' "$id2"

read line3
id3=$(printf '%s' "$line3" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
sleep 0.35
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mode":"bypassPermissions"}}}\n' "$id3"
printf '{"type":"system","subtype":"status","status":null,"permissionMode":"bypassPermissions"}\n'

while [ ! -f send_plan ]; do sleep 0.02; done
printf '{"type":"system","subtype":"status","status":null,"permissionMode":"plan"}\n'
printf '{"type":"system","subtype":"status","status":null,"permissionMode":"plan"}\n'
read never
"#;
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "mode-hardening".into(),
            MaviTarget::Local { root: root_text },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        // 1. Concurrent set_mode calls are rejected (even a same-mode call while in flight).
        let s1 = Arc::clone(&session);
        let first = std::thread::spawn(move || s1.set_mode("edit".into(), "acceptEdits"));
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || root.join("got1").exists()),
            "agent did not receive req1"
        );
        let concurrent_err = session.set_mode("inspect".into(), "plan").unwrap_err();
        assert!(
            concurrent_err.contains("already in progress"),
            "{concurrent_err}"
        );
        let cancel_same_err = session.set_mode("ask".into(), "default").unwrap_err();
        assert!(
            cancel_same_err.contains("already in progress"),
            "{cancel_same_err}"
        );

        std::fs::write(root.join("release1"), "go").unwrap();
        let updated = first.join().unwrap().unwrap();
        assert_eq!(updated.mode, "edit");
        assert_eq!(session.summary().mode, "edit");
        // Matching system/status must not emit a duplicate mavi_mode.
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .any(|l| l["type"] == "system" && l["subtype"] == "status")
        });
        let edit_notices = lines_of(&seen.lock().unwrap())
            .iter()
            .filter(|l| l["type"] == "mavi_mode" && l["mode"] == "edit")
            .count();
        assert_eq!(
            edit_notices, 1,
            "matching system/status must dedupe mavi_mode"
        );

        // 2. Clamped mode: requested bypass, Claude kept default -> Err AND core.mode reconciled to ask.
        let clamp_err = session
            .set_mode("bypass".into(), "bypassPermissions")
            .unwrap_err();
        assert!(
            clamp_err.contains("kept permission mode at ask instead of bypass"),
            "{clamp_err}"
        );
        assert_eq!(session.summary().mode, "ask");
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .any(|l| l["type"] == "mavi_mode" && l["mode"] == "ask")
        });

        // 3. Timeout followed by late ControlResponse still reconciles core.mode + emits mavi_mode + mavi-status.
        let timeout_err = session
            .set_mode_with_timeout(
                "bypass".into(),
                "bypassPermissions",
                Duration::from_millis(120),
            )
            .unwrap_err();
        assert!(timeout_err.contains("in time"), "{timeout_err}");
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .any(|l| l["type"] == "mavi_mode" && l["mode"] == "bypass")
        });
        assert_eq!(session.summary().mode, "bypass");
        // The late reply is flushed on the processor thread after set_mode has
        // already returned, and `flush` emits the timeline entries before the
        // status: seeing `mavi_mode` does not mean `mavi-status` has been sent.
        wait_for(&seen, |s| {
            s.iter()
                .any(|(n, v)| *n == STATUS_EVENT && v["mode"] == "bypass")
        });

        // 4. Autonomous system/status permissionMode reconciles core.mode and dedupes repeats.
        std::fs::write(root.join("send_plan"), "go").unwrap();
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .any(|l| l["type"] == "mavi_mode" && l["mode"] == "inspect")
        });
        assert_eq!(session.summary().mode, "inspect");
        // Wait for the second identical system/status line to arrive and ensure only 1 notice.
        wait_for(&seen, |s| {
            lines_of(s)
                .iter()
                .filter(|l| {
                    l["type"] == "system"
                        && l["subtype"] == "status"
                        && l["permissionMode"] == "plan"
                })
                .count()
                == 2
        });
        let inspect_notices = lines_of(&seen.lock().unwrap())
            .iter()
            .filter(|l| l["type"] == "mavi_mode" && l["mode"] == "inspect")
            .count();
        assert_eq!(
            inspect_notices, 1,
            "repeated system/status must not duplicate mavi_mode"
        );

        session.stop();
    }

    /// The real Claude Code CLI through the real host: an edit is requested,
    /// approved here, applied, and the turn's fingerprint sees the file.
    /// Opt-in (it spends tokens): `MAVI_LIVE_CLAUDE=1 cargo test --lib -- --ignored mavi_live`.
    #[cfg(unix)]
    #[test]
    #[ignore]
    fn mavi_live_claude_edit_round_trip() {
        if std::env::var("MAVI_LIVE_CLAUDE").as_deref() != Ok("1") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            assert!(crate::test_support::pin_git(&mut command)
                .args([
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "user.name=t",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .current_dir(&root)
                .status_locked()
                .unwrap()
                .success())
        };
        git(&["init", "-q"]);
        // The agent and its turn reads start through the trust-admitting seam.
        crate::test_support::trust_repo(&root);
        std::fs::write(root.join("a.txt"), "hello\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        let mut args: Vec<String> = super::super::CLAUDE_STRUCTURED
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        args = crate::workbench::terminal_command::apply_permission_mode(
            Some("claude"),
            Some("ask"),
            false,
            Some(args),
        )
        .unwrap()
        .unwrap();
        let mut command = Command::new("claude");
        command.args(&args).current_dir(&root);
        let (emit, seen) = collector();
        let root_text = root.to_string_lossy().into_owned();
        let session = Session::spawn(
            "live".into(),
            MaviTarget::Local { root: root_text },
            "ask".into(),
            None,
            command,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        session.send("Use the Edit tool to append the line world to a.txt. Do nothing else, then reply done.").unwrap();
        let started = Instant::now();
        loop {
            assert!(
                started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(180)),
                "timed out: {:?}",
                session.summary()
            );
            let request = lines_of(&seen.lock().unwrap())
                .into_iter()
                .find(|l| l["type"] == "control_request" && l["request"]["tool_name"] == "Edit")
                .and_then(|l| l["request_id"].as_str().map(str::to_owned));
            if let Some(id) = request {
                session.answer(&id, wire::Decision::Allow, None).unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let started = Instant::now();
        while !lines_of(&seen.lock().unwrap())
            .iter()
            .any(|l| l["type"] == "mavi_turn_files")
        {
            assert!(
                started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(180)),
                "no turn end: {:?}",
                session.summary()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "hello\nworld\n"
        );
        let lines = lines_of(&seen.lock().unwrap());
        let turn = lines
            .iter()
            .find(|l| l["type"] == "mavi_turn_files")
            .unwrap();
        assert!(
            turn["moved"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["path"] == "a.txt"),
            "{turn}"
        );
        let patched = lines
            .iter()
            .any(|l| l["type"] == "user" && l["tool_use_result"]["structuredPatch"].is_array());
        assert!(patched, "the edit's structuredPatch reached the page");
        assert!(
            lines
                .iter()
                .all(|l| l["tool_use_result"].get("originalFile").is_none()),
            "originalFile was slimmed"
        );
        let summary = session.summary();
        assert_eq!(summary.touched, vec!["a.txt"]);
        assert!(summary.conversation_id.is_some());
        session.stop();
    }
}

// Unix-only like its one test, which runs the agent through the same
// process plumbing as the tests above.
#[cfg(all(test, unix))]
mod live_resume {
    use super::*;
    use std::time::Instant;

    /// Resumes a real saved conversation through the host with its history
    /// seeded from the transcript, and asks the agent about it. Opt-in:
    /// `MAVI_LIVE_RESUME_DIR=<checkout> MAVI_LIVE_RESUME_ID=<uuid> cargo test --lib -- --ignored mavi_live_resume`
    #[cfg(unix)]
    #[test]
    #[ignore]
    fn mavi_live_resume_with_history() {
        let (Ok(dir), Ok(id)) = (
            std::env::var("MAVI_LIVE_RESUME_DIR"),
            std::env::var("MAVI_LIVE_RESUME_ID"),
        ) else {
            return;
        };
        let root = std::fs::canonicalize(&dir).unwrap();
        crate::test_support::trust_repo(&root);
        // Tests run under a hermetic HOME and CLAUDE_CONFIG_DIR; the saved
        // conversation lives under the real one (the test harness keeps it in
        // GITPULSE_TEST_REAL_HOME). Copy it to where both the locator and
        // `claude --resume` look in this process.
        let real_home =
            std::path::PathBuf::from(std::env::var_os("GITPULSE_TEST_REAL_HOME").unwrap());
        let project = crate::workbench::conversation::claude_project_dir_name(&root);
        let file = format!("{id}.jsonl");
        let source = real_home
            .join(".claude")
            .join("projects")
            .join(&project)
            .join(&file);
        let config = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
        let target = config.join("projects").join(&project);
        std::fs::create_dir_all(&target).unwrap();
        std::fs::copy(&source, target.join(&file)).expect("the real transcript exists");
        let history = super::super::history::load(&root, &id)
            .expect("the transcript is found for this checkout");
        assert!(history.turns >= 1, "history has turns");
        let seeded = history.lines.len();
        let mut args: Vec<String> = super::super::CLAUDE_STRUCTURED
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        args.extend(
            crate::workbench::terminal_command::resume("claude", &id, std::path::Path::new(""))
                .unwrap(),
        );
        let args = crate::workbench::terminal_command::apply_permission_mode(
            Some("claude"),
            Some("ask"),
            false,
            Some(args),
        )
        .unwrap()
        .unwrap();
        let mut command = Command::new("claude");
        command.args(&args).current_dir(&root);
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink = Arc::clone(&seen);
        let emit: Emit = Arc::new(move |name, value| {
            if name == EVENT {
                for entry in value["entries"].as_array().cloned().unwrap_or_default() {
                    if let Some(line) = entry["line"]
                        .as_str()
                        .and_then(|l| serde_json::from_str(l).ok())
                    {
                        sink.lock().unwrap().push(line);
                    }
                }
            }
        });
        let turns = history.turns;
        let session = Session::spawn(
            "resume".into(),
            MaviTarget::Local {
                root: root.to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            command,
            emit,
            history,
        )
        .unwrap();
        let (replay, _) = session.replay(0);
        assert_eq!(
            replay.len(),
            seeded,
            "the history is the first thing a page replays"
        );
        assert!(replay[0].line.contains("mavi_history"));
        session
            .send("In one short sentence: what file did you edit earlier in this conversation?")
            .unwrap();
        let started = Instant::now();
        let answer = loop {
            assert!(
                started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(120)),
                "no answer"
            );
            let lines = seen.lock().unwrap().clone();
            if lines.iter().any(|l| l["type"] == "result") {
                break lines
                    .iter()
                    .filter(|l| l["type"] == "assistant")
                    .flat_map(|l| {
                        l["message"]["content"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter_map(|b| b["text"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let user_turn = seen
            .lock()
            .unwrap()
            .iter()
            .find(|l| l["type"] == "mavi_user")
            .cloned()
            .unwrap();
        assert_eq!(
            user_turn["turn"],
            turns + 1,
            "numbering continues after the history"
        );
        assert!(
            answer.contains("a.txt"),
            "the resumed agent remembers the conversation: {answer}"
        );
        session.stop();
    }
}

#[cfg(all(test, unix))]
mod codex_session_tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::remote::codex_app_server::{
        CodexApprovalPolicy, CodexLaunchConfig, CodexSandboxMode,
    };
    use std::os::unix::fs::PermissionsExt;

    type Seen = Arc<Mutex<Vec<(&'static str, Value)>>>;

    fn collector() -> (Emit, Seen) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        (
            Arc::new(move |name, value| sink.lock().unwrap().push((name, value))),
            seen,
        )
    }

    #[test]
    fn codex_session_streams_approves_tracks_diff_and_cost() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let mut git = Command::new("git");
        assert!(crate::test_support::pin_git(&mut git)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "init",
                "-q"
            ])
            .current_dir(&root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(&root);
        std::fs::write(root.join("app.rs"), "fn main() {}\n").unwrap();
        let mut add = Command::new("git");
        assert!(crate::test_support::pin_git(&mut add)
            .args(["add", "."])
            .current_dir(&root)
            .status_locked()
            .unwrap()
            .success());
        let mut commit = Command::new("git");
        assert!(crate::test_support::pin_git(&mut commit)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "init"
            ])
            .current_dir(&root)
            .status_locked()
            .unwrap()
            .success());

        let script = root.join("mock-codex.sh");
        let answer_file = root.join("codex-answer.json");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"serverInfo":{{"name":"mock-codex"}}}}}}\n'
      ;;
    *'"method":"thread/start"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr-codex-99"}}}}\n'
      ;;
    *'"method":"turn/start"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"turnId":"turn-1"}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"turn/started","params":{{"turnId":"turn-1"}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{{"delta":"Editing app.rs"}}}}\n'
      printf '{{"jsonrpc":"2.0","id":77,"method":"item/commandExecution/requestApproval","params":{{"itemId":"cmd-77","threadId":"thr-codex-99","turnId":"turn-1","command":"echo hi"}}}}\n'
      IFS= read -r resp
      printf '%s\n' "$resp" > "{}"
      printf 'fn main() {{ println!("ok"); }}\n' > "{}/app.rs"
      printf '{{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"id":"fc-1","type":"fileChange","changes":[{{"path":"app.rs"}}],"diff":"+println"}}}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"status":"completed","totalCostUsd":0.08}}}}\n'
      ;;
  esac
done
"#,
                answer_file.display(),
                root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = CodexLaunchConfig {
            program: script,
            args: vec![],
            cwd: root.clone(),
            env: std::collections::BTreeMap::new(),
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            rpc_timeout: Duration::from_secs(5),
        };
        let (emit, seen) = collector();
        let session = Session::spawn_codex(
            "mavi-codex-test".into(),
            MaviTarget::Local {
                root: root.to_string_lossy().into_owned(),
            },
            "ask".into(),
            Some("gpt-5-codex".into()),
            cfg,
            crate::mavi::codex::CodexTransport::Local,
            emit,
            crate::mavi::history::History::default(),
            None,
        )
        .unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().conversation_id.as_deref() == Some("thr-codex-99") }
        ));
        assert_eq!(session.summary().backend, MaviBackend::Codex);
        assert!(session.set_model(Some("opus".into())).is_err());
        assert!(session.set_effort("high".into()).is_err());

        session.send("Update app.rs").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Approval }
        ));
        session
            .answer("cmd-77", wire::Decision::Allow, None)
            .unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 1 && !s.touched.is_empty()
            }
        ));

        let summary = session.summary();
        assert_eq!(summary.last_turn.as_deref(), Some("ok"));
        assert!((summary.cost_usd - 0.08).abs() < 1e-6);
        assert!(summary.touched.contains(&"app.rs".to_string()));

        let recorded_answer: Value =
            serde_json::from_str(&std::fs::read_to_string(&answer_file).unwrap()).unwrap();
        assert_eq!(recorded_answer["id"], 77);
        assert_eq!(recorded_answer["result"]["decision"], "accept");

        let has_turn_files = crate::test_support::wait_until(Duration::from_secs(5), || {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(n, _)| *n == EVENT)
                .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
                .any(|e| {
                    e["line"]
                        .as_str()
                        .is_some_and(|l| l.contains("mavi_turn_files"))
                })
        });
        assert!(has_turn_files);

        let has_turn_checkpoints = crate::test_support::wait_until(Duration::from_secs(5), || {
            let lines: Vec<String> = seen
                .lock()
                .unwrap()
                .iter()
                .filter(|(n, _)| *n == EVENT)
                .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
                .filter_map(|e| e["line"].as_str().map(str::to_owned))
                .collect();
            let has_start = lines
                .iter()
                .any(|l| l.contains("mavi_turn_checkpoint") && l.contains("turn_start"));
            let has_end = lines
                .iter()
                .any(|l| l.contains("mavi_turn_checkpoint") && l.contains("turn_end"));
            has_start && has_end
        });
        assert!(has_turn_checkpoints);
        let listed =
            crate::engine::turn_checkpoint::list_turn_checkpoints(&root.to_string_lossy(), 10)
                .unwrap();
        assert!(
            !listed.entries.is_empty(),
            "expected at least one refs/gitpulse/turns/ checkpoint for local turn"
        );

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[test]
    fn rate_limit_backoff_respects_floor_ceiling_and_reset_time() {
        let now = 1_700_000_000_000u64;
        // Omitted reset time: 30s floor, exponential growth, 15m ceiling.
        let (d1, _) = compute_rate_limit_delay_ms(now, None, None, 1);
        assert!((30_000..=33_000).contains(&d1), "attempt 1 delay: {d1}");
        let (d2, _) = compute_rate_limit_delay_ms(now, None, None, 2);
        assert!((60_000..=66_000).contains(&d2), "attempt 2 delay: {d2}");
        let (d10, _) = compute_rate_limit_delay_ms(now, None, None, 10);
        assert_eq!(d10, 900_000, "attempt 10 capped at 15m");

        // Explicit reset timestamp: waits until reset + small jitter (1.5s..5s).
        let reset_at = now + 120_000;
        let (d_reset, resume_at) = compute_rate_limit_delay_ms(now, Some(reset_at), None, 1);
        assert!(
            (121_500..=125_000).contains(&d_reset),
            "reset delay: {d_reset}"
        );
        assert_eq!(resume_at, now + d_reset);
    }

    #[cfg(unix)]
    #[test]
    fn rate_limit_auto_resumes_cancels_and_exhausts_retry_cap() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude-rl.sh");
        // Emits rate_limit_event + failed result on turn 1, then succeeds on turn 2.
        std::fs::write(
            &script,
            r#"#!/bin/sh
turn=0
while IFS= read -r line; do
  turn=$((turn + 1))
  if [ "$turn" -eq 1 ]; then
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1795890000,"message":"Limit reached"}}\n'
    printf '{"type":"result","subtype":"error","is_error":true}\n'
  else
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Resumed!"}]}}\n'
    printf '{"type":"result","subtype":"success","is_error":false}\n'
  fi
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (emit, _seen) = collector();
        let cmd = Command::new(&script);
        let session = Session::spawn(
            "mavi-rl-1".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        *session.rate_limit_test_delay_ms.lock().unwrap() = Some(60);

        session.send("Run long task").unwrap();
        // Auto-resume should fire after ~60ms and complete turn 2 with last_turn == "ok".
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 2 && s.last_turn.as_deref() == Some("ok")
            }
        ));
        assert!(session.summary().rate_limit.is_none());

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::Ended
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rate_limit_exhaustion_transitions_to_failed_and_cancel_leaves_idle() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude-rl-always.sh");
        // Always responds with a rate_limit_event + error result.
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","message":"Hard quota exhausted"}}\n'
  printf '{"type":"result","subtype":"error","is_error":true}\n'
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (emit, _seen) = collector();
        let session = Session::spawn(
            "mavi-rl-exhaust".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            Command::new(&script),
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        *session.rate_limit_test_delay_ms.lock().unwrap() = Some(30);

        session.send("Start").unwrap();
        // After 1 initial turn + 3 auto-resume attempts = 4 turns total, retry cap is exhausted -> Idle + failed.
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.last_turn.as_deref() == Some("failed")
            }
        ));
        assert_eq!(session.summary().turns, 4);
        assert!(session.summary().rate_limit.is_none());

        // Test cancel leaves thread idle without firing timer.
        *session.rate_limit_test_delay_ms.lock().unwrap() = Some(60_000);
        session.send("Try again").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::RateLimited
        ));
        let cancelled = session.cancel_rate_limit().unwrap();
        assert_eq!(cancelled.phase, MaviPhase::Idle);
        assert!(cancelled.rate_limit.is_none());

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::Ended
        ));
    }

    #[test]
    fn context_telemetry_updates_from_claude_and_codex_lines_and_deserializes_compatibly() {
        let mut slot: Option<MaviContextTelemetry> = None;

        // Claude autocompact_state
        let autocompact = json!({
            "type": "autocompact_state",
            "value": {
                "enabled": true,
                "effective_window": 980_000,
                "threshold": 901_600
            }
        });
        assert!(update_context_telemetry(&mut slot, &autocompact));
        assert!(
            !update_context_telemetry(&mut slot, &autocompact),
            "unchanged telemetry is not dirty"
        );
        let t = slot.as_ref().unwrap();
        assert_eq!(t.context_window, Some(980_000));
        assert_eq!(t.autocompact_threshold, Some(901_600));
        assert_eq!(t.autocompact_enabled, Some(true));

        // Claude assistant usage
        let assistant = json!({
            "type": "assistant",
            "message": {
                "usage": {
                    "input_tokens": 2,
                    "cache_creation_input_tokens": 21_312,
                    "cache_read_input_tokens": 29_498,
                    "output_tokens": 8
                }
            }
        });
        assert!(update_context_telemetry(&mut slot, &assistant));
        assert_eq!(slot.as_ref().unwrap().used_tokens, Some(50_812));

        // Claude result with modelUsage and iterations
        let result = json!({
            "type": "result",
            "subtype": "success",
            "usage": {
                "input_tokens": 6,
                "cache_creation_input_tokens": 24_430,
                "cache_read_input_tokens": 133_980,
                "output_tokens": 317,
                "iterations": [
                    { "input_tokens": 2, "cache_creation_input_tokens": 256, "cache_read_input_tokens": 53_672, "output_tokens": 33 }
                ]
            },
            "modelUsage": {
                "claude-opus-5-5": { "contextWindow": 1_000_000 }
            }
        });
        assert!(update_context_telemetry(&mut slot, &result));
        let t = slot.as_ref().unwrap();
        assert_eq!(t.used_tokens, Some(53_930));
        assert_eq!(t.last_turn_input_tokens, Some(158_416));
        assert_eq!(t.last_turn_output_tokens, Some(317));
        // Existing effective_window from autocompact_state is preserved over raw model contextWindow.
        assert_eq!(t.context_window, Some(980_000));

        // Claude rate_limit_event with allowed_warning
        let rate_limit = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed_warning",
                "utilization": 0.88,
                "resetsAt": 1_800_000_000u64
            }
        });
        assert!(update_context_telemetry(&mut slot, &rate_limit));
        let t = slot.as_ref().unwrap();
        assert_eq!(t.rate_limit_status.as_deref(), Some("allowed_warning"));
        assert_eq!(t.rate_limit_utilization, Some(0.88));
        assert_eq!(t.rate_limit_resets_at, Some(1_800_000_000));

        // Codex mavi_codex_usage
        let mut codex_slot: Option<MaviContextTelemetry> = None;
        let codex_usage = json!({
            "type": "mavi_codex_usage",
            "cost_usd": 0.35,
            "token_usage": {
                "modelContextWindow": 200_000,
                "last": {
                    "inputTokens": 45_000,
                    "cachedInputTokens": 15_000,
                    "outputTokens": 420,
                    "totalTokens": 60_420
                }
            }
        });
        assert!(update_context_telemetry(&mut codex_slot, &codex_usage));
        let ct = codex_slot.as_ref().unwrap();
        assert_eq!(ct.context_window, Some(200_000));
        assert_eq!(ct.used_tokens, Some(60_000));
        assert_eq!(ct.last_turn_input_tokens, Some(60_000));
        assert_eq!(ct.last_turn_output_tokens, Some(420));

        // Backward-compatible deserialization of MaviSummary without context_telemetry
        let legacy_json = json!({
            "id": "mavi-1",
            "target": { "kind": "local", "root": "/repo" },
            "mode": "ask",
            "model": null,
            "phase": "idle",
            "conversation_id": null,
            "pending": 0,
            "turns": 1,
            "cost_usd": 0.1,
            "touched": [],
            "background_tasks": 0,
            "started_at_ms": 1,
            "last_activity_ms": 2,
            "exit": null,
            "exit_ok": false,
            "last_turn": "ok"
        });
        let parsed: MaviSummary = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(parsed.context_telemetry, None);
    }

    #[cfg(unix)]
    #[test]
    fn steer_interrupts_running_turn_and_dispatches_priority_prompt_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("received.log");
        let script = dir.path().join("fake-claude.sh");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "{log}"
  case "$line" in
    *'"subtype":"interrupt"'*)
      printf '%s\n' '{{"type":"result","subtype":"error_during_execution","is_error":true}}'
      ;;
    *'"type":"user"'*)
      case "$line" in
        *'urgent priority'*)
          printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.05}}'
          ;;
        *)
          printf '%s\n' '{{"type":"system","subtype":"status","status":"requesting"}}'
          ;;
      esac
      ;;
  esac
done
"#,
                log = log_path.display()
            ),
        )
        .unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&script);
        let (emit, _seen) = collector();
        let session = Session::spawn(
            "mavi-steer-test".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        session.send("long running turn").unwrap();
        assert_eq!(session.summary().phase, MaviPhase::Working);

        let steered_turn = session
            .steer_with_attachments_timeout("urgent priority", &[], Duration::from_secs(5))
            .expect("steer interrupts active turn and sends priority prompt");
        assert_eq!(steered_turn, 2);

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 2 && s.last_turn.as_deref() == Some("ok")
            }
        ));

        let received = std::fs::read_to_string(&log_path).unwrap();
        let urgent_count = received.matches("urgent priority").count();
        assert_eq!(
            urgent_count, 1,
            "priority prompt sent exactly once: {received}"
        );
        assert!(received.contains("\"subtype\":\"interrupt\""));

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn steer_times_out_cleanly_when_agent_does_not_stop() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("wedged.sh");
        std::fs::write(&script, "#!/bin/sh\nwhile IFS= read -r _line; do :; done\n").unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&script);
        let (emit, _seen) = collector();
        let session = Session::spawn(
            "mavi-steer-timeout".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        session.send("wedged turn").unwrap();
        let err = session
            .steer_with_attachments_timeout("urgent", &[], Duration::from_millis(120))
            .expect_err("wedged turn must time out");
        assert!(
            err.to_lowercase().contains("timed out"),
            "expected timeout error, got: {err}"
        );
        // Steering flag must be cleared after timeout so session is not wedged.
        assert!(!session.core.lock().unwrap().steering);

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resumed_session_seeds_history_cost_and_accumulates_new_turns() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *"first"*)
      echo '{"type":"result","subtype":"success","total_cost_usd":0.05}'
      ;;
    *"second"*)
      echo '{"type":"result","subtype":"success","total_cost_usd":0.12}'
      ;;
  esac
done
"#;
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script).current_dir(dir.path());
        let (emit, _seen) = collector();
        let history = super::super::history::History {
            lines: vec![],
            turns: 2,
            cost_usd: 0.20,
            truncated: false,
            resumed: Some("conv-1".into()),
        };
        let session = Session::spawn(
            "mavi-resume-cost".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            command,
            emit,
            history,
        )
        .unwrap();

        assert!((session.summary().cost_usd - 0.20).abs() < 1e-9);

        session.send("first").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 3
            }
        ));
        assert!((session.summary().cost_usd - 0.25).abs() < 1e-9);

        session.send("second").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 4
            }
        ));
        assert!((session.summary().cost_usd - 0.32).abs() < 1e-9);

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resumed_session_avoids_double_counting_when_cli_already_includes_history_cost() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *"next"*)
      echo '{"type":"result","subtype":"success","total_cost_usd":0.25}'
      ;;
  esac
done
"#;
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script).current_dir(dir.path());
        let (emit, _seen) = collector();
        let history = super::super::history::History {
            lines: vec![],
            turns: 2,
            cost_usd: 0.20,
            truncated: false,
            resumed: Some("conv-2".into()),
        };
        let session = Session::spawn(
            "mavi-resume-cumulative".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            command,
            emit,
            history,
        )
        .unwrap();

        session.send("next").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 3
            }
        ));
        assert!((session.summary().cost_usd - 0.25).abs() < 1e-9);

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn turn_completions_persist_usage_update_spend_summary_and_trip_breaker_without_double_count() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        crate::insights::spend::save_breaker_config_in_dir(
            cfg_dir.path(),
            &crate::insights::spend::SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.50),
                session_cap_usd: Some(0.40),
                active_waivers: Vec::new(),
            },
        )
        .unwrap();

        let conv_id = "bb920b48-79eb-4fbf-8f10-3b4f654abf6f";
        let script = r#"
echo '{"type":"system","subtype":"init","session_id":"bb920b48-79eb-4fbf-8f10-3b4f654abf6f","model":"claude-opus-5-5"}'
read -r _
echo '{"type":"assistant","message":{"id":"msg_mavi_1","model":"claude-opus-5-5","content":[{"type":"text","text":"turn 1"}]}}'
echo '{"type":"result","subtype":"success","total_cost_usd":0.25,"begun_message_ids":["msg_mavi_1"],"model_usage_since_last_result":{"claude-opus-5-5":{"inputTokens":8,"outputTokens":706,"cacheReadInputTokens":134014,"cacheCreationInputTokens":24259,"cacheCreationEphemeral1hInputTokens":24259,"cacheCreationEphemeral5mInputTokens":0,"webSearchRequests":0,"costUSD":0.25,"canonicalModel":"claude-opus-5-5"}}}'
read -r _
echo '{"type":"assistant","message":{"id":"msg_mavi_2","model":"claude-opus-5-5","content":[{"type":"text","text":"turn 2"}]}}'
echo '{"type":"result","subtype":"success","total_cost_usd":0.45,"begun_message_ids":["msg_mavi_2"]}'
sleep 5
"#;
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script).current_dir(&repo_str);
        let emit: Emit = Arc::new(|_, _| {});
        let session = Session::spawn(
            "mavi-session-test".into(),
            MaviTarget::Local {
                root: repo_str.clone(),
            },
            "default".into(),
            Some("claude-opus-5-5".into()),
            cmd,
            emit,
            crate::mavi::history::History::default(),
        )
        .unwrap();

        session.send("first turn").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 1 && (s.cost_usd - 0.25).abs() < 1e-6
            }
        ));

        // Simulate a duplicate transcript row for the same (session_id, message_id).
        crate::ledger::append(crate::ledger::Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(crate::ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some(conv_id.into()),
            outcome: Some(crate::ledger::Outcome::Ok),
            detail_json: Some(
                json!({
                    "source": "transcript",
                    "model": "claude-opus-5-5",
                    "message_id": "msg_mavi_1",
                    "usage": {
                        "input": 8,
                        "output": 706,
                        "cache_read": 134_014,
                        "cache_creation": 24_259,
                        "cache_creation_1h": 24_259
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // After turn 1 ($0.25): must not double-count transcript row, and must not trip $0.40 session cap.
        let summary1 = crate::insights::spend::spend_summary_in_dir(
            &repo_str,
            Some(cfg_dir.path()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(summary1.today_cost_nano_usd, 250_000_000);
        assert!(crate::insights::spend::hook_refusal_in_dir(
            &repo_str,
            conv_id,
            Some(cfg_dir.path())
        )
        .is_none());

        // Turn 2 adds $0.20 delta ($0.45 cumulative) -> trips the $0.40 per-session cap!
        session.send("second turn").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.turns == 2 && (s.cost_usd - 0.45).abs() < 1e-6
            }
        ));

        let summary2 = crate::insights::spend::spend_summary_in_dir(
            &repo_str,
            Some(cfg_dir.path()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(summary2.today_cost_nano_usd, 450_000_000);
        assert_eq!(summary2.sessions.len(), 1);
        assert_eq!(summary2.sessions[0].session_id, conv_id);
        assert_eq!(summary2.sessions[0].model, "claude-opus-5-5");
        assert!(summary2.sessions[0].tripped);

        let refusal =
            crate::insights::spend::hook_refusal_in_dir(&repo_str, conv_id, Some(cfg_dir.path()))
                .expect("Mavi session reaching per-session cap must trip hook_refusal_in_dir");
        assert!(refusal.contains("spend_breaker_tripped"), "{refusal}");

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn local_mavi_session_captures_paired_turn_start_and_turn_end_checkpoints() {
        use crate::remote::codex_app_server::{
            CodexApprovalPolicy, CodexLaunchConfig, CodexSandboxMode,
        };
        use std::os::unix::fs::PermissionsExt;

        let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial());
        let home = tempfile::tempdir().unwrap();
        let _env = env
            .set("HOME", home.path())
            .set("XDG_CONFIG_HOME", home.path().join(".config"));
        let config_dir = crate::tool_config::default_config_dir().expect("default config dir");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("tools.json"),
            r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#,
        )
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&root, &["config", "user.name", "t"]);
        crate::test_support::git_in(&root, &["config", "user.email", "t@t"]);
        crate::test_support::git_in(&root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("app.rs"), "fn main() {}\n").unwrap();
        crate::test_support::git_in(&root, &["add", "app.rs"]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "init"]);

        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("mock-codex-checkpoint.sh");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"serverInfo":{{"name":"mock-codex"}}}}}}\n'
      ;;
    *'"method":"thread/start"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr-mavi-cp"}}}}\n'
      ;;
    *'"method":"turn/start"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"turnId":"turn-1"}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"turn/started","params":{{"turnId":"turn-1"}}}}\n'
      printf 'fn main() {{ println!("edited"); }}\n' > "{}/app.rs"
      printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"status":"completed","totalCostUsd":0.01}}}}\n'
      ;;
  esac
done
"#,
                root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = CodexLaunchConfig {
            program: script,
            args: vec![],
            cwd: root.clone(),
            env: std::collections::BTreeMap::new(),
            approval_policy: CodexApprovalPolicy::Never,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            rpc_timeout: Duration::from_secs(5),
        };
        let (emit, seen) = collector();
        let session = Session::spawn_codex(
            "mavi-checkpoint-test".into(),
            MaviTarget::Local {
                root: root.to_string_lossy().into_owned(),
            },
            "ask".into(),
            Some("gpt-5-codex".into()),
            cfg,
            crate::mavi::codex::CodexTransport::Local,
            emit,
            crate::mavi::history::History::default(),
            None,
        )
        .unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().conversation_id.as_deref() == Some("thr-mavi-cp") }
        ));

        session.send("Edit app.rs").unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(10),
            || {
                seen.lock()
                    .unwrap()
                    .iter()
                    .filter(|(n, _)| *n == EVENT)
                    .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
                    .any(|e| {
                        e["line"]
                            .as_str()
                            .is_some_and(|l| l.contains("mavi_turn_files"))
                    })
                    && !session.core.lock().unwrap().finishing
            }
        ));

        let taken =
            crate::engine::turn_checkpoint::list_turn_checkpoints(root.to_str().unwrap(), 10)
                .expect("list checkpoints")
                .entries;
        assert_eq!(taken.len(), 2, "{taken:?}");
        let events: Vec<Option<&str>> = taken.iter().map(|c| c.event.as_deref()).collect();
        assert!(events.contains(&Some("turn_start")), "{taken:?}");
        assert!(events.contains(&Some("turn_end")), "{taken:?}");
        assert!(
            taken
                .iter()
                .all(|c| c.session_id.as_deref() == Some("mavi-checkpoint-test")),
            "{taken:?}"
        );

        let ledger_rows = crate::ledger::tail(root.to_str().unwrap(), 0, 100)
            .unwrap()
            .into_iter()
            .filter(|r| r.action == crate::ledger::TURN_CHECKPOINT_ACTION)
            .count();
        assert_eq!(ledger_rows, 2);

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn blocks_follow_up_turns_when_session_cost_reaches_cap() {
        use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::harness::sidecar::test_serial();
        let cfg_dir = tempfile::tempdir().unwrap();
        let cfg_file = cfg_dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file);

        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(0.50),
                active_waivers: Vec::new(),
            },
        )
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock-claude.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r _line; do
  printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.75}\n'
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (emit, _seen) = collector();
        let session = Session::spawn(
            "mavi-spend-cap-test".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            Command::new(&script),
            emit,
            super::super::history::History::default(),
        )
        .unwrap();

        // Turn 1 succeeds and reports $0.75 >= $0.50 cap.
        session.send("first turn").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.cost_usd >= 0.75
            }
        ));

        // Follow-up turn must be blocked by spend_breaker_tripped.
        let err = session
            .send("second turn")
            .expect_err("follow-up turn must be blocked once core.cost_usd >= session_cap_usd");
        assert!(err.contains("spend_breaker_tripped"), "{err}");

        // Raising the session cap in Settings allows follow-up turns again.
        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(2.0),
                active_waivers: Vec::new(),
            },
        )
        .unwrap();
        session.send("third turn after cap raise").unwrap();

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn set_model_and_set_effort_update_summary_handle_refusals_and_forward_on_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("reconnect-state.txt");
        let script = r#"
printf '{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456","per_turn_effort_active":true}\n'
read line1
id1=$(printf '%s' "$line1" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"model":"claude-opus-5-5"}}}\n' "$id1"
read line2
id2=$(printf '%s' "$line2" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"settings":{"effortLevel":"high"}}}}\n' "$id2"
read line3
id3=$(printf '%s' "$line3" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"Model unavailable"}}\n' "$id3"
read drop_line
echo 'Connection closed by remote host' >&2
exit 255
"#;
        let mut initial = Command::new("sh");
        initial.args(["-c", script]).current_dir(dir.path());
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(20)],
            stable_after: Duration::from_secs(30),
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                let marker = marker.clone();
                move |_, mode, model, effort| {
                    let payload = format!(
                        "mode={mode};model={};effort={}",
                        model.unwrap_or(""),
                        effort.unwrap_or("")
                    );
                    std::fs::write(&marker, payload).map_err(|e| e.to_string())?;
                    let mut cmd = Command::new("sh");
                    cmd.args(["-c", "read hold"]).current_dir(&root);
                    Ok(cmd)
                }
            }),
        };
        let session = Session::spawn_with_reconnect(
            "live-model-effort".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            "ask".into(),
            Some("sonnet".into()),
            Some("medium".into()),
            initial,
            emit,
            super::super::history::History::default(),
            Some(policy),
        )
        .unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().per_turn_effort_active == Some(true)
        ));
        assert_eq!(session.summary().model.as_deref(), Some("sonnet"));
        assert_eq!(session.summary().effort.as_deref(), Some("medium"));

        // No-op calls return immediately without sending a control_request.
        assert_eq!(
            session
                .set_model(Some("sonnet".into()))
                .unwrap()
                .model
                .as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            session
                .set_effort("medium".into())
                .unwrap()
                .effort
                .as_deref(),
            Some("medium")
        );

        let updated_model = session.set_model(Some("opus".into())).unwrap();
        assert_eq!(updated_model.model.as_deref(), Some("claude-opus-5-5"));

        let updated_effort = session.set_effort("high".into()).unwrap();
        assert_eq!(updated_effort.effort.as_deref(), Some("high"));

        // CLI refusal leaves confirmed state intact.
        let refused = session.set_model(Some("haiku".into())).unwrap_err();
        assert!(refused.contains("Model unavailable"));
        assert_eq!(session.summary().model.as_deref(), Some("claude-opus-5-5"));

        // Drop triggers reconnect with latest confirmed model + effort.
        let has_event = |kind: &str| {
            seen.lock().unwrap().iter().any(|(name, payload)| {
                *name == "mavi-event"
                    && payload["entries"].as_array().is_some_and(|entries| {
                        entries.iter().any(|e| {
                            e["line"]
                                .as_str()
                                .and_then(|l| serde_json::from_str::<Value>(l).ok())
                                .is_some_and(|v| v["type"] == kind)
                        })
                    })
            })
        };
        session.send("trigger drop").unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || has_event("mavi_reconnected")
        ));
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "mode=ask;model=claude-opus-5-5;effort=high"
        );

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || has_event("mavi_exit")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn set_effort_refuses_when_per_turn_effort_inactive_and_times_out_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"printf '{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456","per_turn_effort_active":false}\n'; read hold"#,
        ])
        .current_dir(dir.path());
        let (emit, _seen) = collector();
        let session = Session::spawn(
            "no-live-effort".into(),
            MaviTarget::Local {
                root: dir.path().to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            super::super::history::History::default(),
        )
        .unwrap();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().per_turn_effort_active == Some(false)
        ));
        let err = session.set_effort("high".into()).unwrap_err();
        assert!(err.contains("does not support live reasoning effort"));
        assert_eq!(session.summary().effort, None);

        // Model switch timeout cleans up waiter and preserves model state.
        let timeout_err = session
            .set_model_with_timeout(Some("opus".into()), Duration::from_millis(40))
            .unwrap_err();
        assert!(timeout_err.contains("did not confirm the model change in time"));
        assert_eq!(session.summary().model, None);

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::Ended
        ));
    }
}
