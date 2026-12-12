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
use crate::harness::{self, Lane, PolicyVerdict};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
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
    Manvi,
}

/// Outcome of verifying a local Mavi turn with Manvi's `work.verify.task`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MaviTurnVerification {
    pub turn: u32,
    pub status: String,
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub summary: String,
    pub details: Option<String>,
    pub files_checked: usize,
    pub reason: Option<String>,
}

/// Where the agent runs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MaviTarget {
    Local { root: String },
    Ssh { host: String, dir: String },
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MaviPhase {
    /// Launched; no turn has been sent yet.
    Ready,
    /// Between turns.
    Idle,
    Working,
    /// Waiting for the person to answer a permission request.
    Approval,
    Ended,
}

/// What the rail, the Live pulse strip and a reloaded page read without
/// replaying a thread.
#[derive(Debug, Clone, Serialize)]
pub struct MaviSummary {
    pub id: String,
    #[serde(default)]
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub mode: String,
    pub model: Option<String>,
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

struct PendingPolicyCheck {
    request_id: String,
    tool_use_id: Option<String>,
    tool: String,
    input: Value,
}

struct LineOutcome {
    entry: MaviEntry,
    mode_entry: Option<MaviEntry>,
    dirty: bool,
    turn_ended: Option<(Option<Fingerprint>, u32)>,
    mode_reply: Option<(SummaryReply, Result<MaviSummary, String>)>,
    permission_check: Option<PendingPolicyCheck>,
}

struct Core {
    mode: String,
    ring: VecDeque<MaviEntry>,
    ring_bytes: usize,
    next_seq: u64,
    pending: wire::Pending,
    policy_verdicts: HashMap<String, PolicyVerdict>,
    phase: MaviPhase,
    conversation_id: Option<String>,
    turns: u32,
    cost_usd: f64,
    touched: Vec<String>,
    background: HashSet<String>,
    /// The worktree's fingerprint when the running turn was sent.
    baseline: Option<Fingerprint>,
    /// The thread's remote directory is outside Git, so its turns have no
    /// fingerprint by design: no "not tracked" note each turn.
    no_repo: bool,
    last_activity_ms: u64,
    exit: Option<String>,
    stderr_tail: VecDeque<String>,
    interrupts: u64,
    mode_requests: u64,
    pending_mode_switch: Option<PendingModeSwitch>,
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
    /// Every `result` this process has sent, including turns Claude Code
    /// started itself (a background task reporting back), which never pass
    /// through `Working`. The notifier counts them (`super::alerts::step`).
    turn_ends: u64,
}

/// Builds a fresh `Command` to re-establish a dropped SSH session, passing the
/// observed `conversation_id` (when known) so `--resume` continues the thread,
/// and the thread's current mode (`Core::mode`, which a live `set_mode` may
/// have changed since start) so the relaunched agent runs in that mode.
pub(crate) type ReconnectFactory =
    Arc<dyn Fn(Option<&str>, &str) -> Result<Command, String> + Send + Sync>;

/// Bounded auto-reconnect policy for transient transport drops (e.g. Mavi SSH
/// over VPN/sleep-wake).
#[derive(Clone)]
pub(crate) struct ReconnectPolicy {
    pub delays: Vec<Duration>,
    pub factory: ReconnectFactory,
}

/// Evaluates a local Mavi tool call against Manvi policy, injectable in tests.
#[cfg(test)]
pub(crate) type PolicyEvaluator =
    Arc<dyn Fn(&str, &str, &Value) -> Option<PolicyVerdict> + Send + Sync>;

pub(crate) struct Session {
    pub id: String,
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub model: Option<String>,
    pub started_at_ms: u64,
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
    /// The conversation this session was started to resume, for the
    /// one-process-per-conversation check before its `init` line arrives.
    pub resumed: Option<String>,
    events: Mutex<Option<mpsc::Sender<Msg>>>,
    stdin: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    backend_ctrl: Mutex<Option<tokio::sync::mpsc::UnboundedSender<super::codex::BackendControl>>>,
    core: Mutex<Core>,
    #[cfg(test)]
    policy_evaluator: Mutex<Option<PolicyEvaluator>>,
    /// What this thread last told the notification hub it stands asking for
    /// (`super::alerts`). Its own lock, taken before `core` and held while
    /// offering, so the hub hears status changes in the order they happened.
    alert: Mutex<super::alerts::Tracker>,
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
        Self::spawn_with_reconnect(id, target, mode, model, command, emit, history, None)
    }

    /// Starts `command` with an optional bounded auto-reconnect policy for
    /// transient SSH transport disconnects.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_reconnect(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        mut command: Command,
        emit: Emit,
        history: super::history::History,
        reconnect: Option<ReconnectPolicy>,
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
            target,
            model,
            started_at_ms: now,
            child: Arc::new(Mutex::new(None)),
            registration: Arc::new(Mutex::new(Some(Arc::clone(&reg_arc)))),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            exited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resumed,
            events: Mutex::new(None),
            stdin: Arc::new(Mutex::new(Some(stdin_tx))),
            backend_ctrl: Mutex::new(None),
            core: Mutex::new(Core {
                mode,
                ring: VecDeque::new(),
                ring_bytes: 0,
                next_seq: 1,
                pending: wire::Pending::default(),
                policy_verdicts: HashMap::new(),
                phase: MaviPhase::Ready,
                conversation_id: None,
                turns: 0,
                cost_usd: 0.0,
                touched: Vec::new(),
                background: HashSet::new(),
                baseline: None,
                no_repo: false,
                last_activity_ms: now,
                exit: None,
                stderr_tail: VecDeque::new(),
                interrupts: 0,
                mode_requests: 0,
                pending_mode_switch: None,
                stopped: false,
                exit_ok: false,
                interrupting: false,
                finishing: false,
                reconnecting: false,
                last_turn: None,
                turn_ends: 0,
            }),
            #[cfg(test)]
            policy_evaluator: Mutex::new(None),
            alert: Mutex::new(super::alerts::Tracker::default()),
            emit,
        });
        // Earlier turns of a resumed conversation go first in the ring, so a
        // page replays them like any other lines, and the next turn continues
        // their numbering.
        {
            let mut core = session.core.lock().unwrap_or_else(|p| p.into_inner());
            core.turns = history.turns;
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
        emit: Emit,
        resumed: Option<String>,
    ) -> Result<Arc<Session>, String> {
        let (ctrl_tx, ctrl_rx) =
            tokio::sync::mpsc::unbounded_channel::<super::codex::BackendControl>();
        let (session, msg_tx) = Self::new_backend_session(
            id,
            MaviBackend::Codex,
            target,
            mode,
            model.clone(),
            emit,
            resumed.clone(),
            ctrl_tx,
        )?;
        super::codex::spawn_codex_driver(config, model, resumed, msg_tx, ctrl_rx)?;
        Ok(session)
    }

    /// Starts a Mavi session backed by `AcpClient` (`MaviBackend::Acp`).
    pub(crate) fn spawn_acp(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        config: crate::acp::AcpLaunchConfig,
        cwd: String,
        emit: Emit,
    ) -> Result<Arc<Session>, String> {
        let (ctrl_tx, ctrl_rx) =
            tokio::sync::mpsc::unbounded_channel::<super::codex::BackendControl>();
        let (session, msg_tx) = Self::new_backend_session(
            id,
            MaviBackend::Acp,
            target,
            mode,
            model.clone(),
            emit,
            None,
            ctrl_tx,
        )?;
        super::codex::spawn_acp_driver(config, cwd, model, msg_tx, ctrl_rx)?;
        Ok(session)
    }

    /// Starts a Mavi session backed by Manvi's local-LLM driver (`MaviBackend::Manvi`).
    pub(crate) fn spawn_manvi(
        id: String,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        base_url: Option<String>,
        emit: Emit,
    ) -> Result<Arc<Session>, String> {
        let MaviTarget::Local { root } = &target else {
            return Err("Manvi Local LLM requires a local worktree.".into());
        };
        let config = super::manvi::ManviLaunchConfig {
            root: root.clone(),
            mode: mode.clone(),
            model: model.clone(),
            base_url,
        };
        let (ctrl_tx, ctrl_rx) =
            tokio::sync::mpsc::unbounded_channel::<super::codex::BackendControl>();
        let (session, msg_tx) = Self::new_backend_session(
            id.clone(),
            MaviBackend::Manvi,
            target,
            mode,
            model,
            emit,
            None,
            ctrl_tx,
        )?;
        super::manvi::spawn_manvi_driver(id, config, msg_tx, ctrl_rx)?;
        Ok(session)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_backend_session(
        id: String,
        backend: MaviBackend,
        target: MaviTarget,
        mode: String,
        model: Option<String>,
        emit: Emit,
        resumed: Option<String>,
        ctrl_tx: tokio::sync::mpsc::UnboundedSender<super::codex::BackendControl>,
    ) -> Result<(Arc<Session>, mpsc::Sender<Msg>), String> {
        let now = now_ms();
        let session = Arc::new(Session {
            id,
            backend,
            target,
            model,
            started_at_ms: now,
            child: Arc::new(Mutex::new(None)),
            registration: Arc::new(Mutex::new(None)),
            stopped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            exited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resumed,
            events: Mutex::new(None),
            stdin: Arc::new(Mutex::new(None)),
            backend_ctrl: Mutex::new(Some(ctrl_tx)),
            core: Mutex::new(Core {
                mode,
                ring: VecDeque::new(),
                ring_bytes: 0,
                next_seq: 1,
                pending: wire::Pending::default(),
                policy_verdicts: HashMap::new(),
                phase: MaviPhase::Ready,
                conversation_id: None,
                turns: 0,
                cost_usd: 0.0,
                touched: Vec::new(),
                background: HashSet::new(),
                baseline: None,
                no_repo: false,
                last_activity_ms: now,
                exit: None,
                stderr_tail: VecDeque::new(),
                interrupts: 0,
                mode_requests: 0,
                pending_mode_switch: None,
                stopped: false,
                exit_ok: false,
                interrupting: false,
                finishing: false,
                reconnecting: false,
                last_turn: None,
                turn_ends: 0,
            }),
            #[cfg(test)]
            policy_evaluator: Mutex::new(None),
            alert: Mutex::new(super::alerts::Tracker::default()),
            emit,
        });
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
        loop {
            let reaped = reap(&self.child, &current_reg);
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
                        super::ssh::is_transient_ssh_disconnect(exit_code, &tail)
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
                let (conv_id, current_mode) = {
                    let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                    (core.conversation_id.clone(), core.mode.clone())
                };
                let mut command = match (policy.factory)(conv_id.as_deref(), &current_mode) {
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
            target: self.target.clone(),
            mode: core.mode.clone(),
            model: self.model.clone(),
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
        // A Codex or ACP backend takes a turn as text only: refuse attachments
        // rather than send the turn without them.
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
        let (line, timeline_attachments) =
            wire::user_message_with_attachments(text, attachments, local_root)?;
        let started = std::time::Instant::now();
        loop {
            let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            match core.phase {
                MaviPhase::Ended => {
                    return Err("The agent has ended. Start or resume the thread.".into())
                }
                MaviPhase::Working | MaviPhase::Approval => {
                    return Err("A turn is still running; send this when it ends.".into())
                }
                MaviPhase::Ready | MaviPhase::Idle => {
                    if core.reconnecting {
                        return Err("Reconnecting SSH session; try again in a moment.".into());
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
        let turn = {
            let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(
                core.phase,
                MaviPhase::Working | MaviPhase::Approval | MaviPhase::Ended
            ) {
                return Err("The thread changed state; try again.".into());
            }
            core.turns += 1;
            core.phase = MaviPhase::Working;
            core.baseline = baseline;
            core.no_repo = baseline_note == Some("no_repo");
            core.interrupting = false;
            core.last_activity_ms = now_ms();
            core.turns
        };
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
            }
            drop(core);
            self.emit_status();
            return Err(e);
        }
        self.emit_status();
        Ok(u64::from(turn))
    }

    /// Answers one open permission request.
    ///
    /// For local sessions, every `Decision::Allow` passes through Manvi policy
    /// middleware before `wire::Pending::respond`: hard policy blocks and
    /// sidecar gate failures (`PolicyVerdict::gate_failed()`) are refused and
    /// never forwarded as `Allow`.
    pub(crate) fn answer(
        &self,
        request_id: &str,
        decision: wire::Decision,
        message: Option<&str>,
    ) -> Result<(), String> {
        // Policy enforcement before answering Allow on any local backend.
        if decision == wire::Decision::Allow {
            if let MaviTarget::Local { root } = &self.target {
                let (cached, pending_pair) = {
                    let core = self.core.lock().unwrap_or_else(|p| p.into_inner());
                    let cached = core.policy_verdicts.get(request_id).cloned();
                    let pending_pair = if cached.is_none() {
                        Some(
                            core.pending
                                .peek(request_id)
                                .ok_or("That request is no longer waiting for an answer.")?,
                        )
                    } else {
                        None
                    };
                    (cached, pending_pair)
                };
                let verdict = match cached {
                    Some(v) => Some(v),
                    None => {
                        let (tool, input) = pending_pair.expect("checked above");
                        let evaluated = self.evaluate_tool_policy(root, &tool, &input);
                        if let Some(ref v) = evaluated {
                            self.core
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .policy_verdicts
                                .insert(request_id.to_owned(), v.clone());
                            self.emit_policy_verdict(request_id, None, v, false);
                        }
                        evaluated
                    }
                };
                if let Some(verdict) = verdict {
                    if verdict.blocks() {
                        let rule = if verdict.rule.is_empty() {
                            "policy"
                        } else {
                            &verdict.rule
                        };
                        let detail = if verdict.reason.is_empty() {
                            "blocked by Manvi policy"
                        } else {
                            &verdict.reason
                        };
                        return Err(format!(
                            "Manvi policy blocked this tool call ({rule}): {detail}"
                        ));
                    }
                    if verdict.gate_failed() {
                        return Err(verdict.gate_failure());
                    }
                }
            }
        }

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
            core.policy_verdicts.remove(request_id);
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
    pub(crate) fn interrupt(&self) -> Result<(), String> {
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

    /// Ends the agent: closes its input, asks its process group to stop,
    /// then kills the group if it is still there after [`STOP_GRACE`].
    pub(crate) fn stop(self: &Arc<Self>) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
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
                    batch.push(outcome.entry);
                    let flush_now = outcome.mode_entry.is_some()
                        || outcome.mode_reply.is_some()
                        || outcome.permission_check.is_some();
                    if let Some(mode_entry) = outcome.mode_entry {
                        batch.push(mode_entry);
                    }
                    status_dirty |= outcome.dirty;
                    if let Some((baseline, turn)) = outcome.turn_ended {
                        self.flush(&mut batch, &mut status_dirty);
                        self.finish_turn(baseline, turn);
                    } else if flush_now {
                        self.flush(&mut batch, &mut status_dirty);
                        window_opened = None;
                    }
                    if let Some(check) = outcome.permission_check {
                        self.spawn_policy_check(check);
                    }
                    if let Some((tx, reply)) = outcome.mode_reply {
                        let _ = tx.send(reply);
                    }
                }
                Some(Msg::Note(line)) => {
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
                            core.phase = MaviPhase::Idle;
                            Some((baseline, core.turns))
                        } else {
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
                        core.pending.clear();
                        if let Some(pending) = core.pending_mode_switch.take() {
                            let _ = pending.tx.send(Err(
                                "The agent ended before confirming the permission mode change."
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

    /// Takes one stdout line into the session. Returns the entry, any synthetic
    /// `mavi_mode` entry produced on the processor thread, whether the summary
    /// changed, whether a turn just ended, and any pending mode-switch reply.
    fn take_line(&self, line: String) -> LineOutcome {
        let prepared = wire::prepare(line);
        let mut core = self.core.lock().unwrap_or_else(|p| p.into_inner());
        core.last_activity_ms = now_ms();
        core.reconnecting = false;
        let mut dirty = false;
        let mut turn_ended = None;
        let mut confirmed_mode: Option<String> = None;
        let mut pending_reply: Option<(SummaryReply, Result<(), String>)> = None;
        let mut mode_reply = None;
        let mut permission_check = None;
        match &prepared.signal {
            Signal::PermissionRequest { request_id } => {
                // The input is recorded as the agent sent it, before the page
                // copy was slimmed or redacted: Allow echoes what the agent
                // asked to run, never a copy with `[REDACTED]` in it.
                if let Some(value) = prepared.raw.as_ref().or(prepared.value.as_ref()) {
                    if core.pending.record(request_id, value) {
                        if let MaviTarget::Local { .. } = &self.target {
                            if let Some((tool, input)) = core.pending.peek(request_id) {
                                let tool_use_id = value
                                    .pointer("/request/tool_use_id")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                                permission_check = Some(PendingPolicyCheck {
                                    request_id: request_id.clone(),
                                    tool_use_id,
                                    tool,
                                    input,
                                });
                            }
                        }
                    }
                }
                if core.phase != MaviPhase::Ended {
                    core.phase = MaviPhase::Approval;
                }
                dirty = true;
            }
            Signal::TurnEnded => {
                core.turn_ends += 1;
                if core.phase != MaviPhase::Ended {
                    core.phase = MaviPhase::Idle;
                }
                core.pending.clear();
                core.policy_verdicts.clear();
                let value = prepared.value.as_ref();
                let succeeded = value.and_then(|v| v.get("subtype")).and_then(Value::as_str)
                    == Some("success")
                    && value
                        .and_then(|v| v.get("is_error"))
                        .and_then(Value::as_bool)
                        != Some(true);
                core.last_turn = Some(
                    if succeeded {
                        "ok"
                    } else if core.interrupting {
                        "interrupted"
                    } else {
                        "failed"
                    }
                    .to_owned(),
                );
                core.interrupting = false;
                // The baseline leaves with the phase change, in one step, so a
                // turn sent right after cannot replace it first.
                let baseline = core.baseline.take();
                core.finishing = baseline.is_some();
                turn_ended = Some((baseline, core.turns));
                if let Some(cost) = prepared
                    .value
                    .as_ref()
                    .and_then(|v| v.get("total_cost_usd"))
                    .and_then(Value::as_f64)
                {
                    core.cost_usd = cost;
                }
                dirty = true;
            }
            Signal::Init { session_id } => {
                if core.conversation_id.as_deref() != Some(session_id) {
                    core.conversation_id = Some(session_id.clone());
                    dirty = true;
                }
            }
            Signal::ControlResponse {
                request_id,
                ok,
                mode,
                error,
                ..
            } => {
                let waiter = if core
                    .pending_mode_switch
                    .as_ref()
                    .is_some_and(|pending| pending.request_id == *request_id)
                {
                    core.pending_mode_switch.take()
                } else {
                    None
                };
                if *ok {
                    match mode.as_deref() {
                        Some(raw_wire) => {
                            if let Some(mapped) =
                                crate::workbench::terminal_command::mavi_mode_from_claude_wire(
                                    raw_wire,
                                )
                            {
                                confirmed_mode = Some(mapped.to_owned());
                                if let Some(pending) = waiter {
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
                            } else if let Some(pending) = waiter {
                                mode_reply = Some((
                                    pending.tx,
                                    Err(format!(
                                        "Claude returned unexpected permission mode {raw_wire:?} instead of {}.",
                                        pending.requested_wire
                                    )),
                                ));
                            }
                        }
                        None => {
                            if let Some(pending) = waiter {
                                confirmed_mode = Some(pending.requested_mode);
                                pending_reply = Some((pending.tx, Ok(())));
                            }
                        }
                    }
                } else if let Some(pending) = waiter {
                    let reason = error
                        .clone()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or_else(|| "Claude refused the permission mode change.".into());
                    mode_reply = Some((pending.tx, Err(reason)));
                }
            }
            Signal::StatusPermissionMode(wire_mode) => {
                if let Some(mapped) =
                    crate::workbench::terminal_command::mavi_mode_from_claude_wire(wire_mode)
                {
                    confirmed_mode = Some(mapped.to_owned());
                }
            }
            Signal::None => {}
        }
        if let Some(value) = &prepared.value {
            dirty |= self.track(&mut core, value);
        }
        let entry = Self::push(&mut core, prepared.text, prepared.keep);
        let mode_entry = confirmed_mode
            .as_deref()
            .and_then(|mode| Self::apply_confirmed_mode(&mut core, mode));
        if mode_entry.is_some() {
            dirty = true;
        }
        if let Some((tx, outcome)) = pending_reply {
            let reply = outcome.map(|()| self.summary_of(&core));
            mode_reply = Some((tx, reply));
        }
        LineOutcome {
            entry,
            mode_entry,
            dirty,
            turn_ended,
            mode_reply,
            permission_check,
        }
    }

    /// Updates touched files and background tasks from one line.
    fn track(&self, core: &mut Core, value: &Value) -> bool {
        let mut dirty = false;
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => {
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
                if let Some(cost) = value.get("cost_usd").and_then(Value::as_f64) {
                    core.cost_usd = cost;
                    dirty = true;
                }
            }
            _ => {}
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

    /// Evaluates one local tool request on `Lane::Hook` via Manvi policy gates.
    fn evaluate_tool_policy(&self, root: &str, tool: &str, input: &Value) -> Option<PolicyVerdict> {
        #[cfg(test)]
        if let Some(eval) = self
            .policy_evaluator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return eval(root, tool, input);
        }
        evaluate_local_tool_policy(root, tool, input)
    }

    #[cfg(test)]
    pub(crate) fn set_policy_evaluator(&self, evaluator: PolicyEvaluator) {
        *self
            .policy_evaluator
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(evaluator);
    }

    fn emit_policy_verdict(
        &self,
        request_id: &str,
        tool_use_id: Option<&str>,
        verdict: &PolicyVerdict,
        auto_denied: bool,
    ) {
        let mut payload = serde_json::to_value(verdict).unwrap_or_else(|_| json!({}));
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("request_id".into(), json!(request_id));
            if let Some(tid) = tool_use_id {
                obj.insert("tool_use_id".into(), json!(tid));
            }
            obj.insert("gate_failed".into(), json!(verdict.gate_failed()));
            obj.insert("auto_denied".into(), json!(auto_denied));
        }
        self.note("mavi_policy_verdict", payload);
    }

    /// Evaluates a local permission request off the processor thread, emits a
    /// `mavi_policy_verdict` line, and auto-denies blocked or gate-failed calls.
    fn spawn_policy_check(self: &Arc<Self>, check: PendingPolicyCheck) {
        let MaviTarget::Local { root } = self.target.clone() else {
            return;
        };
        let me = Arc::clone(self);
        let _ = crate::supervisor::spawn_one_of_many("mavi-policy", SUBSYSTEM, move || {
            let Some(verdict) = me.evaluate_tool_policy(&root, &check.tool, &check.input) else {
                return;
            };
            let must_deny = verdict.blocks() || verdict.gate_failed();
            {
                let mut core = me.core.lock().unwrap_or_else(|p| p.into_inner());
                if core.pending.peek(&check.request_id).is_none() {
                    return;
                }
                core.policy_verdicts
                    .insert(check.request_id.clone(), verdict.clone());
            }
            me.emit_policy_verdict(
                &check.request_id,
                check.tool_use_id.as_deref(),
                &verdict,
                must_deny,
            );
            if must_deny {
                let reason = if verdict.blocks() {
                    let rule = if verdict.rule.is_empty() {
                        "policy"
                    } else {
                        &verdict.rule
                    };
                    if verdict.reason.is_empty() {
                        format!("Blocked by Manvi rule {rule}.")
                    } else {
                        format!("Blocked by Manvi rule {rule}: {}", verdict.reason)
                    }
                } else {
                    verdict.gate_failure()
                };
                let _ = me.answer(&check.request_id, wire::Decision::Deny, Some(&reason));
            }
        });
    }

    /// Fingerprints the worktree again and records what moved during the turn,
    /// off the processor thread (git status can take seconds).
    fn finish_turn(self: &Arc<Self>, baseline: Option<Fingerprint>, turn: u32) {
        let Some(baseline) = baseline else {
            let no_repo = self.core.lock().unwrap_or_else(|p| p.into_inner()).no_repo;
            if let Some(files) = unbaselined_turn_files(no_repo, turn) {
                self.note("mavi_turn_files", files);
            }
            return;
        };
        let target = self.target.clone();
        let me = Arc::clone(self);
        let _ = crate::supervisor::spawn_one_of_many("mavi-turn", SUBSYSTEM, move || {
            let moved_count = match take_fingerprint(&target).and_then(|print| {
                print.ok_or_else(|| "The directory is no longer in a Git repository.".to_string())
            }) {
                Ok(after) => {
                    let moved = worktree::moved(&baseline, &after);
                    let count = moved.len();
                    me.note(
                        "mavi_turn_files",
                        json!({"turn": turn, "available": true, "partial": baseline.partial || after.partial, "moved": moved}),
                    );
                    count
                }
                Err(reason) => {
                    me.note(
                        "mavi_turn_files",
                        json!({"turn": turn, "available": false, "reason": reason}),
                    );
                    0
                }
            };
            // Release `finishing` immediately after fingerprinting: never block
            // worktree fingerprinting or the next turn on `work.verify.task`.
            me.core.lock().unwrap_or_else(|p| p.into_inner()).finishing = false;

            if moved_count > 0 {
                if let MaviTarget::Local { root } = target {
                    let verify_me = Arc::clone(&me);
                    let _ =
                        crate::supervisor::spawn_one_of_many("mavi-verify", SUBSYSTEM, move || {
                            if let Ok(Some(binding)) =
                                crate::ledger::bindings::resolve_binding_readonly(&root, &root)
                            {
                                let _ = verify_me.run_turn_verification(
                                    turn,
                                    &root,
                                    &binding.task_id,
                                    moved_count,
                                );
                            }
                        });
                }
            }
        });
    }

    /// Manually triggers (or re-runs) `work.verify.task` verification for a local
    /// Mavi turn, emitting `mavi_turn_verification` timeline events.
    pub(crate) fn verify_turn(&self, turn: Option<u32>) -> Result<MaviTurnVerification, String> {
        let MaviTarget::Local { root } = &self.target else {
            return Err("Turn verification runs only on local worktree threads.".into());
        };
        let resolved_turn = turn.unwrap_or_else(|| {
            self.core
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .turns
                .max(1)
        });
        let files_checked = self
            .core
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .touched
            .len();
        let binding = crate::ledger::bindings::resolve_binding_readonly(root, root)
            .map_err(|e| format!("Could not resolve task binding for this worktree: {e}"))?;
        let Some(binding) = binding else {
            let degraded = MaviTurnVerification {
                turn: resolved_turn,
                status: "degraded".into(),
                task_id: None,
                request_id: None,
                summary: "Worktree is not bound to a workbench task.".into(),
                details: None,
                files_checked,
                reason: Some("unbound_worktree".into()),
            };
            self.emit_turn_verification(&degraded);
            return Ok(degraded);
        };
        self.run_turn_verification(resolved_turn, root, &binding.task_id, files_checked)
    }

    fn emit_turn_verification(&self, verification: &MaviTurnVerification) {
        self.note(
            "mavi_turn_verification",
            serde_json::to_value(verification).unwrap_or_else(|_| json!({})),
        );
    }

    fn run_turn_verification(
        &self,
        turn: u32,
        root: &str,
        task_id: &str,
        files_checked: usize,
    ) -> Result<MaviTurnVerification, String> {
        let request_id = format!("mavi-verify-{}-{turn}-{}", self.id, now_ms());
        let running = MaviTurnVerification {
            turn,
            status: "running".into(),
            task_id: Some(task_id.to_owned()),
            request_id: Some(request_id.clone()),
            summary: format!("Verifying task {task_id}…"),
            details: None,
            files_checked,
            reason: None,
        };
        self.emit_turn_verification(&running);

        let head =
            crate::engine::git_cli::git_text(std::path::Path::new(root), &["rev-parse", "HEAD"])
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|_| "HEAD".to_owned());
        let base =
            crate::engine::git_cli::git_text(std::path::Path::new(root), &["rev-parse", "HEAD~1"])
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|_| head.clone());

        let start_params = json!({
            "item_id": task_id,
            "request_id": request_id,
            "worktree": root,
            "base": base,
            "head": head,
        });
        let started = match harness::sidecar::call_typed::<Value>(
            "work.verify.task",
            start_params,
            harness::DEFAULT_CALL_TIMEOUT,
        ) {
            Ok(v) => v,
            Err(err) => {
                let degraded = MaviTurnVerification {
                    turn,
                    status: "degraded".into(),
                    task_id: Some(task_id.to_owned()),
                    request_id: Some(request_id),
                    summary: "Manvi verification could not start.".into(),
                    details: Some(err.message()),
                    files_checked,
                    reason: Some(err.code().to_owned()),
                };
                self.emit_turn_verification(&degraded);
                return Ok(degraded);
            }
        };

        let mut latest = started;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while !is_verify_settled(&latest)
            && std::time::Instant::now() < deadline
            && !self.stopped.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(500));
            match harness::sidecar::call_typed::<Value>(
                "work.verify.get",
                json!({ "item_id": task_id, "request_id": request_id }),
                harness::DEFAULT_CALL_TIMEOUT,
            ) {
                Ok(v) => latest = v,
                Err(err) => {
                    let degraded = MaviTurnVerification {
                        turn,
                        status: "degraded".into(),
                        task_id: Some(task_id.to_owned()),
                        request_id: Some(request_id),
                        summary: "Lost connection while polling verification.".into(),
                        details: Some(err.message()),
                        files_checked,
                        reason: Some(err.code().to_owned()),
                    };
                    self.emit_turn_verification(&degraded);
                    return Ok(degraded);
                }
            }
        }

        let settled = parse_verify_record(turn, task_id, &request_id, files_checked, &latest);
        self.emit_turn_verification(&settled);
        Ok(settled)
    }
}

/// Evaluates a local Mavi tool call on `Lane::Hook`, reusing the same
/// `harness::check_command_in_scope` and `harness::check_file_in_scope_on`
/// rules as Claude Code hooks.
pub(crate) fn evaluate_local_tool_policy(
    root: &str,
    tool: &str,
    input: &Value,
) -> Option<PolicyVerdict> {
    match tool {
        "Bash" => {
            let cmd = input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if cmd.trim().is_empty() {
                return None;
            }
            Some(harness::check_command_in_scope(Lane::Hook, root, cmd).verdict)
        }
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let path = input
                .get("file_path")
                .or_else(|| input.get("notebook_path"))
                .or_else(|| input.get("path"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if path.trim().is_empty() {
                return None;
            }
            let rel = worktree::relative_text(root, path).unwrap_or_else(|| path.to_owned());
            let op = if tool == "Write" {
                let candidate = std::path::Path::new(root).join(&rel);
                if candidate.exists() {
                    "write"
                } else {
                    "create"
                }
            } else {
                "modify"
            };
            match harness::check_file_in_scope_on(Lane::Hook, root, &rel, op) {
                harness::FileScopeCheck::Judged(judged) => Some(judged.verdict),
                harness::FileScopeCheck::Unbound { .. } => Some(harness::policy::check_file_on(
                    Lane::Hook,
                    root,
                    &rel,
                    op,
                    None,
                )),
            }
        }
        _ => None,
    }
}

fn is_verify_settled(record: &Value) -> bool {
    let state = record
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if state.eq_ignore_ascii_case("settled")
        || state.eq_ignore_ascii_case("completed")
        || state.eq_ignore_ascii_case("done")
    {
        return true;
    }
    let outcome = record
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or_default();
    matches!(
        outcome.to_ascii_lowercase().as_str(),
        "passed" | "failed" | "degraded"
    )
}

fn parse_verify_record(
    turn: u32,
    task_id: &str,
    request_id: &str,
    files_checked: usize,
    record: &Value,
) -> MaviTurnVerification {
    let outcome = record
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("degraded")
        .to_ascii_lowercase();
    let status = match outcome.as_str() {
        "passed" | "pass" | "ok" => "passed",
        "failed" | "fail" => "failed",
        _ => "degraded",
    };
    let summary = record
        .get("summary")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match status {
            "passed" => format!(
                "{files_checked} {} checked · rigor gates passed",
                if files_checked == 1 { "file" } else { "files" }
            ),
            "failed" => "Verification gates failed.".into(),
            _ => "Verification completed with degraded checks.".into(),
        });
    let details = record
        .get("details")
        .or_else(|| record.get("detail"))
        .or_else(|| record.get("reason"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let reason = record
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    MaviTurnVerification {
        turn,
        status: status.into(),
        task_id: Some(task_id.to_owned()),
        request_id: Some(request_id.to_owned()),
        summary,
        details,
        files_checked,
        reason,
    }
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
        assert_eq!(kinds.first(), Some(&"mavi_user"));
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
        let make_cmd = move |conv_id: Option<&str>, _mode: &str| -> Result<Command, String> {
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
        let initial = make_cmd(None, "ask").unwrap();
        let (emit, seen) = collector();
        let policy = ReconnectPolicy {
            delays: vec![Duration::from_millis(20), Duration::from_millis(20)],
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
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                let marker = marker.clone();
                move |_, mode: &str| {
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
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                move |_, _| {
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
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                move |_, _| {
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
            factory: Arc::new({
                let root = dir.path().to_path_buf();
                let retries = Arc::clone(&retries);
                move |_, _| {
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
            },
            wire::MaviAttachmentInput {
                path: Some(root.join("src/app.rs").to_string_lossy().into_owned()),
                name: "app.rs".into(),
                kind: "file".into(),
                mime_type: None,
                data_base64: None,
                size_bytes: Some(42),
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
            late_status.mode_entry.is_none(),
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
            emit,
            None,
        )
        .unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().conversation_id.as_deref() == Some("thr-codex-99") }
        ));
        assert_eq!(session.summary().backend, MaviBackend::Codex);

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

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { session.summary().phase == MaviPhase::Ended }
        ));
    }

    #[cfg(unix)]
    fn test_verdict(
        status: crate::harness::policy::PolicyStatus,
        target: &str,
        rule: &str,
        reason: &str,
        detail: &str,
        detail_code: &str,
    ) -> PolicyVerdict {
        PolicyVerdict {
            status,
            checked: status != crate::harness::policy::PolicyStatus::Unchecked,
            target: target.into(),
            rule: rule.into(),
            severity: if status == crate::harness::policy::PolicyStatus::Blocked {
                "critical".into()
            } else {
                String::new()
            },
            reason: reason.into(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: String::new(),
            detail: detail.into(),
            detail_code: detail_code.into(),
        }
    }

    #[test]
    fn blocked_policy_verdict_auto_denies_and_refuses_manual_allow() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let script = root.join("mock-claude-block.sh");
        let answer_file = root.join("claude-answer.json");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
printf '{{"type":"system","subtype":"init","session_id":"conv-block-1","model":"claude-sonnet-4-6"}}\n'
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '{{"type":"control_request","request_id":"req-block-1","request":{{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"tu-block-1","input":{{"command":"git push --force"}}}}}}\n'
      IFS= read -r resp
      printf '%s\n' "$resp" > "{}"
      printf '{{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.0}}\n'
      ;;
  esac
done
"#,
                answer_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cmd = Command::new("sh");
        cmd.arg(&script).current_dir(&root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "mavi-policy-block".into(),
            MaviTarget::Local {
                root: root.to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            crate::mavi::history::History::default(),
        )
        .unwrap();

        session.set_policy_evaluator(Arc::new(|_root, tool, input| {
            assert_eq!(tool, "Bash");
            let cmd = input["command"].as_str().unwrap_or_default();
            Some(test_verdict(
                crate::harness::policy::PolicyStatus::Blocked,
                cmd,
                "command.force_push",
                "Force push is disallowed on protected branches.",
                "",
                "",
            ))
        }));

        session.send("Push changes").unwrap();

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || answer_file.exists()
        ));

        let recorded: Value =
            serde_json::from_str(&std::fs::read_to_string(&answer_file).unwrap()).unwrap();
        assert_eq!(recorded["response"]["response"]["behavior"], "deny");

        let verdict_emitted = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(n, _)| *n == EVENT)
            .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
            .any(|e| {
                e["line"].as_str().is_some_and(|l| {
                    l.contains("mavi_policy_verdict")
                        && l.contains("command.force_push")
                        && l.contains("\"auto_denied\":true")
                })
            });
        assert!(
            verdict_emitted,
            "expected mavi_policy_verdict with auto_denied:true"
        );

        // Even if the client attempts to answer Allow for a blocked request, Session::answer refuses it.
        {
            let mut core = session.core.lock().unwrap();
            core.policy_verdicts.insert(
                "req-block-manual".into(),
                test_verdict(
                    crate::harness::policy::PolicyStatus::Blocked,
                    "git push --force",
                    "command.force_push",
                    "Force push is disallowed.",
                    "",
                    "",
                ),
            );
        }
        let err = session
            .answer("req-block-manual", wire::Decision::Allow, None)
            .expect_err("Allow must be refused when policy verdict blocks");
        assert!(err.contains("command.force_push"), "unexpected err: {err}");

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::Ended
        ));
    }

    #[test]
    fn gate_failed_refuses_allow_while_not_installed_allows_manual_approval() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let script = root.join("mock-claude-unchecked.sh");
        let answer_file = root.join("claude-unchecked-answer.json");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
printf '{{"type":"system","subtype":"init","session_id":"conv-unchecked-1","model":"claude-sonnet-4-6"}}\n'
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '{{"type":"control_request","request_id":"req-uninstalled-1","request":{{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"tu-uninstalled-1","input":{{"command":"cargo test"}}}}}}\n'
      IFS= read -r resp
      printf '%s\n' "$resp" > "{}"
      printf '{{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.0}}\n'
      ;;
  esac
done
"#,
                answer_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cmd = Command::new("sh");
        cmd.arg(&script).current_dir(&root);
        let (emit, seen) = collector();
        let session = Session::spawn(
            "mavi-policy-unchecked".into(),
            MaviTarget::Local {
                root: root.to_string_lossy().into_owned(),
            },
            "ask".into(),
            None,
            cmd,
            emit,
            crate::mavi::history::History::default(),
        )
        .unwrap();

        // Simulate manvi not installed: Unchecked + detail_code="not_installed" -> gate_failed() is false.
        session.set_policy_evaluator(Arc::new(|_root, _tool, _input| {
            Some(test_verdict(
                crate::harness::policy::PolicyStatus::Unchecked,
                "cargo test",
                "",
                "",
                "manvi is not installed.",
                "not_installed",
            ))
        }));

        session.send("Run tests").unwrap();

        // Wait for mavi_policy_verdict with auto_denied:false and phase == Approval.
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || {
                session.summary().phase == MaviPhase::Approval
                    && seen
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(n, _)| *n == EVENT)
                        .flat_map(|(_, v)| v["entries"].as_array().cloned().unwrap_or_default())
                        .any(|e| {
                            e["line"].as_str().is_some_and(|l| {
                                l.contains("mavi_policy_verdict")
                                    && l.contains("\"detail_code\":\"not_installed\"")
                                    && l.contains("\"auto_denied\":false")
                            })
                        })
            }
        ));

        // Manual Allow succeeds when manvi is not installed.
        session
            .answer("req-uninstalled-1", wire::Decision::Allow, None)
            .expect("manual Allow should succeed when manvi is not installed");

        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || answer_file.exists()
        ));
        let recorded: Value =
            serde_json::from_str(&std::fs::read_to_string(&answer_file).unwrap()).unwrap();
        assert_eq!(recorded["response"]["response"]["behavior"], "allow");

        // Now verify gate_failed() (e.g. sidecar timeout) refuses Allow.
        {
            let mut core = session.core.lock().unwrap();
            core.policy_verdicts.insert(
                "req-timeout-1".into(),
                test_verdict(
                    crate::harness::policy::PolicyStatus::Unchecked,
                    "cargo test",
                    "",
                    "",
                    "Manvi timed out after 5s.",
                    "timed_out",
                ),
            );
        }
        let err = session
            .answer("req-timeout-1", wire::Decision::Allow, None)
            .expect_err("gate_failed() must refuse Allow");
        assert!(
            err.contains("Manvi") || err.contains("timed out") || err.contains("check"),
            "unexpected gate_failed error: {err}"
        );

        session.stop();
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || session.summary().phase == MaviPhase::Ended
        ));
    }

    #[test]
    fn parse_verify_record_maps_outcomes_and_settled_states() {
        let running = json!({ "state": "running" });
        assert!(!is_verify_settled(&running));

        let passed = json!({
            "state": "settled",
            "outcome": "passed",
            "summary": "2 files checked · rigor gates passed"
        });
        assert!(is_verify_settled(&passed));
        let parsed = parse_verify_record(1, "task-42", "req-1", 2, &passed);
        assert_eq!(parsed.status, "passed");
        assert_eq!(parsed.task_id.as_deref(), Some("task-42"));
        assert_eq!(parsed.files_checked, 2);

        let failed = json!({
            "state": "settled",
            "outcome": "failed",
            "reason": "clippy_failed",
            "details": "unused variable in src/main.rs"
        });
        let parsed_fail = parse_verify_record(2, "task-42", "req-2", 1, &failed);
        assert_eq!(parsed_fail.status, "failed");
        assert_eq!(parsed_fail.reason.as_deref(), Some("clippy_failed"));
        assert!(parsed_fail
            .details
            .as_deref()
            .unwrap()
            .contains("unused variable"));
    }
}
