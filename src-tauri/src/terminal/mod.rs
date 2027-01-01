// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Terminal execution module: PTY session management and bounded command execution.

use crate::coverage_toolchain::{
    repo_local_program, GCOVR_MODULE, GCOVR_PACKAGES, JS_COVERAGE_PROVIDERS,
    NATIVE_COVERAGE_BUILD_DIR, NATIVE_COVERAGE_FLAG, NATIVE_COVERAGE_LCOV, PYTEST_PACKAGES,
    VENV_DIR_NAMES,
};
use crate::engine::git_cli::{sandbox_join, sandbox_join_canonical, validate_repo};
use crate::engine::process::read_cancel::{is_cancelled_error, ReadCancel};
use crate::engine::process::{
    extended_child_path, not_startable, program_to_start, run_captured_cancellable,
    run_captured_with_project, RunOutcome,
};
use crate::harness::{guard_command, is_git_program, normalized_program, PolicyVerdict};
use crate::ipc_error::CommandError;
use crate::isolation::signing_profile::{saved_session_signing, session_notice, SessionSigning};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
pub mod console_context;
mod cursor_query;
pub mod events;
mod executor;
mod flow;
pub(crate) mod foreground;
pub mod host;
pub mod incident;
#[cfg(unix)]
mod input;
mod ipc;
#[cfg(unix)]
mod jobs;
pub mod lifecycle;
pub mod orchestrate;
pub mod port_probe;
#[cfg(unix)]
mod readiness;
mod ring;
pub mod scratch_media;
mod screen_feed;
pub mod session_identity;
pub mod session_ledger;
pub mod shell_integration;
mod shell_text;
mod sink;
#[cfg(unix)]
mod sync_scan;
mod transcript;
#[cfg(feature = "gui")]
pub use events::AppEvents;
pub use events::{SessionEnded, SessionEvents};
use executor::Executor;
use flow::{OutputFlow, Route};
#[cfg(unix)]
pub use host::legacy::LegacyHostReport;
pub use ipc::{ack_async, control_async, deliver_peer_wake_async, resize_async, write_async};
pub use lifecycle::{KillOrigin, KillOutcome};
pub use ring::RING_BYTES;
use serde::{Deserialize, Serialize};
pub use session_ledger::{
    SessionEndState, SessionLedger, SessionLedgerOffer, SessionLedgerView, SessionReopenCheck,
    TerminalResume, SESSION_LEDGER_EVENT,
};
#[cfg(feature = "gui")]
pub use sink::OutputChannel;
use sink::OutputSlot;
pub use sink::{OutputSink, END_OF_OUTPUT};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
#[cfg(feature = "gui")]
use tauri::AppHandle;
pub use transcript::{TranscriptRead, TranscriptTail, MAX_TRANSCRIPT_TAIL_BYTES};

/// Bounds for one-shot command execution timeout.
const MIN_RUN_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// Per-stream output tail cap (64 KB).
const TERMINAL_TAIL_CAP_BYTES: usize = 64 * 1024;
/// Command payload bounds. These protect both the process launcher and the
/// policy sidecar from an IPC caller sending an effectively unbounded argv.
const TERMINAL_ARG_COUNT_CAP: usize = 256;
const TERMINAL_ARG_BYTES_CAP: usize = 16 * 1024;
const TERMINAL_ARGV_BYTES_CAP: usize = 128 * 1024;
/// Interactive terminal resource bounds. The PTY is user-owned, but its IPC
/// surface must not permit unbounded processes, allocations, or resize work.
/// Public so frontend contract tests and native stress tests share one number.
///
/// How many sessions may be open at once is the user's
/// (`tool_config::AgentDefaults::max_terminal_sessions`), held live on
/// [`TerminalSessions`]: this many until they change it.
pub const DEFAULT_PTY_SESSIONS: usize = 32;
/// The most a user may choose. Each session is a PTY pair, a reader thread
/// and an output window of `flow::OUTPUT_WINDOW` (512 KiB), so this bounds
/// those at 256 descriptors, 128 reader threads and 64 MiB — and stays well
/// inside macOS's system-wide PTY allowance (`kern.tty.ptmx_max`, 511 by
/// default), which every other terminal on the machine shares. Threads beyond
/// the readers are on demand and end when idle (see `executor`): at most two
/// per session (its input and geometry lanes), and a control pool as wide as
/// this, so 128 + 256 + 128 at the very worst.
pub const MAX_PTY_SESSIONS: usize = 128;
const MAX_PTY_INPUT_BYTES: usize = 64 * 1024;
/// Canonical terminal session identifier alias exported alongside
/// `WAYLODE_SESSION_ID` (`crate::alerts::bridge::SESSION_ENV`) so agent skills
/// and hooks can read either name without ambiguity.
pub const TERMINAL_SESSION_ENV: &str = "WAYLODE_TERMINAL_SESSION";
/// Legacy environment variable for [`TERMINAL_SESSION_ENV`].
pub const LEGACY_TERMINAL_SESSION_ENV: &str = "GITPULSE_TERMINAL_SESSION";
/// Writes that may wait behind the one being delivered to a session. The
/// frontend sends one at a time and waits for each, so this is headroom for a
/// burst of IPC calls, not a working depth; past it a write is refused at once.
/// Public so the native latency tests and the queue bound share one number.
pub const INPUT_QUEUE_CAPACITY: usize = 64;
/// Resizes that may wait behind the one being applied to a session.
pub const GEOMETRY_QUEUE_CAPACITY: usize = 16;
/// Slow terminal commands (context, close, attach) that may wait for a thread.
const CONTROL_QUEUE_CAPACITY: usize = 256;
/// Threads that release output credit on Unix. Its own pool, so slow control
/// commands filling theirs cannot refuse or delay an acknowledgement.
#[cfg(unix)]
const ACK_MAX_THREADS: usize = 8;
/// Output acknowledgements that may wait for one of those threads.
#[cfg(unix)]
const ACK_QUEUE_CAPACITY: usize = 256;
/// How long a session's lane thread outlives its last job.
const LANE_IDLE: Duration = Duration::from_secs(30);
/// How long a control-pool thread outlives its last job.
const CONTROL_IDLE: Duration = Duration::from_secs(5);

/// The pool output acknowledgements run on (`ipc::ack_async`).
#[cfg(unix)]
fn ack_executor() -> Executor {
    Executor::new("ack", ACK_MAX_THREADS, ACK_QUEUE_CAPACITY, CONTROL_IDLE)
}
/// Words that mark an answer as "there is no session any more". The frontend
/// ends a tab's input on an answer carrying one (`inputQueue.ts::sessionIsGone`,
/// matched as whole words, ignoring case) and on nothing else a backend says;
/// every other refusal drops one chunk of a session that is still there. Its
/// `SESSION_GONE_MARKERS` is checked against this line by text, so a message
/// that means "gone" must carry one of these, and one that does not must not.
pub const SESSION_GONE_MARKERS: [&str; 3] = ["not found", "session is closed", "Terminal closed"];

/// Whether the frontend reads `message` as a session that is gone: the same
/// rule as `sessionIsGone`, for tests that hold a backend answer to it.
#[doc(hidden)]
pub fn reads_as_session_gone(message: &str) -> bool {
    let lower = message.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    SESSION_GONE_MARKERS.iter().any(|marker| {
        let marker = marker.to_lowercase();
        lower.match_indices(&marker).any(|(at, _)| {
            !word(lower[..at].chars().next_back())
                && !word(lower[at + marker.len()..].chars().next())
        })
    })
}

#[cfg(test)]
#[test]
fn reads_as_session_gone_matches_whole_words_ignoring_case() {
    for gone in [
        "Terminal session 'term-1' not found",
        "Terminal session is closed",
        "terminal closed after writing 0 of 9 input bytes",
        "x: NOT FOUND.",
    ] {
        assert!(reads_as_session_gone(gone), "{gone}");
    }
    for live in [
        "The terminal input queue is full (64 waiting); try again in a moment",
        "Terminal is busy; the resize gave up after 2000ms",
        "Terminal input timed out after writing 3 of 6 bytes; input was not retried",
        "cannot_found",
        "xnot found",
        "not foundry",
        "Terminal closedown",
    ] {
        assert!(!reads_as_session_gone(live), "{live}");
    }
}

/// How long a resize waits for the master lock before it answers "busy".
const MASTER_LOCK_BUDGET: Duration = Duration::from_secs(2);
const MAX_PTY_ROWS: u16 = 1_000;
const MAX_PTY_COLS: u16 = 1_000;

/// Why a model-authored command is being requested. The value is not merely
/// telemetry: it selects a purpose-specific allowlist before any process is
/// spawned, so a coverage *analysis* plan cannot become a package install and
/// a remediation plan cannot become an arbitrary shell. Coverage *generation*
/// may install one locked crate (`cargo-llvm-cov`) and add `llvm-tools-preview`
/// when the scanner planned that setup; it still cannot install arbitrary crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManviActionKind {
    Health,
    Coverage,
    CoverageGenerator,
}

impl ManviActionKind {
    fn label(self) -> &'static str {
        match self {
            Self::Health => "health remediation",
            Self::Coverage => "coverage analysis",
            Self::CoverageGenerator => "coverage generation",
        }
    }
}

/// Result of one-shot command execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalRunResult {
    pub command: String,
    pub gated: bool,
    pub policy: Option<PolicyVerdict>,
    pub timed_out: bool,
    /// Stopped by the person before it finished: neither a pass nor a failure.
    #[serde(default)]
    pub cancelled: bool,
    pub exit_code: Option<i32>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub truncated: bool,
    /// Why the tails are a prefix, when they are; `None` when they are whole.
    /// The UI renders this rather than assuming the cause: an output that
    /// could not be read to the end is not an output that was too big.
    pub truncation_reason: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpawned {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    /// The isolation the process runs under, judged where it was started and
    /// from the spec as launched; `None` for a session started without any.
    /// Kept on the session entry, so a later attach hands back the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::EffectiveIsolation>,
}

/// Bytes one output message may carry, and reserve. The renderer refuses a
/// message longer than `OUTPUT_CHUNK_BYTES` (and repays its credit) instead of
/// painting it. Written as a literal: the frontend's
/// `MAX_TERMINAL_OUTPUT_CHUNK` is checked against this line by text.
///
/// This is the size of a *message*, not of a `read`: the reader gathers what
/// the program has printed into one message because each one costs the webview
/// a script evaluation and a fetch, and the kernel hands a macOS PTY reader at
/// most 1 KiB at a time. A message per read made a flood cost one round trip per
/// KiB. `flow::OUTPUT_WINDOW` holds eight of these.
pub const OUTPUT_CHUNK_BYTES: usize = 65536;

/// What an in-process listener of [`OutputSink::events`] receives per chunk.
/// A view receives raw bytes on its channel and never this.
#[derive(Clone, Serialize)]
pub struct TerminalOutputPayload {
    pub id: String,
    pub data_b64: String,
    /// Length passed to `OutputFlow::reserve` for this chunk.
    pub bytes: usize,
}

#[cfg(test)]
#[test]
fn output_payload_names_the_reserved_length() {
    let payload = TerminalOutputPayload {
        id: "s".into(),
        data_b64: "QQ==".into(),
        bytes: 1,
    };
    let value = serde_json::to_value(&payload).unwrap();
    assert_eq!(value["bytes"], 1);
    assert_eq!(value["data_b64"], "QQ==");
    assert_eq!(OUTPUT_CHUNK_BYTES, 65536);
}

/// Output a live session's view will never see. The process keeps running;
/// the view says what was lost. Emitted as `terminal-loss`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalLossPayload {
    pub id: String,
    pub message: String,
    /// `None`, and absent on the wire, for output that was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TerminalLossKind>,
}

/// What a `terminal-loss` that is not skipped output says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalLossKind {
    /// The kept output is about to be replayed into the view: it must leave
    /// any escape sequence the break cut short. Carries no message.
    ScreenReset,
    /// A message to show. No gap in the output goes with it.
    Status,
}

impl TerminalLossPayload {
    /// Output was skipped, and `message` says so.
    pub fn skipped(id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            kind: None,
        }
    }
}

/// What a view is told when it fell behind and output was dropped for it.
pub const SHED_NOTICE: &str = "Terminal output was skipped while this window was not keeping up \
     (hidden, minimized, or busy). The session kept running; the screen was redrawn when it caught up.";

/// How long the reader waits for a view to repay its output window before it
/// sheds instead. Long enough that a busy page is not shed for a hiccup;
/// shedding no longer costs the process, only skipped output.
pub const DEFAULT_OUTPUT_STALL: Duration = Duration::from_secs(30);

/// Output at least this large, read and still dry, is the front of a stream
/// rather than an echo or a prompt, and is worth a short wait for more. Below
/// it the reader sends at once: a typed character must not pay for batching.
#[cfg(unix)]
const GATHER_MIN_BYTES: usize = 512;
/// How long a stream may go quiet before what has been gathered is sent. A
/// producer faster than the reader leaves gaps far shorter than this; a
/// finished frame leaves a longer one.
#[cfg(unix)]
const GATHER_QUIET: Duration = Duration::from_millis(2);
/// The longest output waits to be sent once it has begun to be gathered, so a
/// steady trickle still reaches the view this often.
#[cfg(unix)]
const GATHER_MAX_HOLD: Duration = Duration::from_millis(8);
/// The same bound for a session whose tab is not on screen. Nobody is reading
/// it, so it is sent a few times a second rather than at frame rate; its
/// credit is still repaid, only later, which the output window (and its 30 s
/// stall timeout) absorbs. A session that becomes visible waits at most this
/// long for its backlog.
#[cfg(unix)]
const HIDDEN_MAX_HOLD: Duration = Duration::from_millis(250);
/// How often a reader sitting on a hidden session's gathered output looks up to
/// see whether its tab has been shown, so that a session that becomes visible
/// is sent its tail within `HIDDEN_WAKE_SLICE` instead of up to
/// `HIDDEN_MAX_HOLD`. The wait is a `poll` on the master, which nothing else can
/// interrupt (the readiness backend is only entered once the hold is over), so
/// the slice is the show latency; 40 ms keeps it under a few frames and a
/// 250 ms hold to about seven laps. Every lap is counted in `wakeups`.
#[cfg(unix)]
const HIDDEN_WAKE_SLICE: Duration = Duration::from_millis(40);

/// How often a reader whose session is being closed looks up from its wait. It
/// holds back its question about the shell while a close runs (only the closer
/// reaps meanwhile), and must ask soon after the close is over rather than
/// sleep until the next event: with no more output and no hangup, there may
/// not be one.
#[cfg(unix)]
const CLOSING_LAP: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExitPayload {
    pub id: String,
    pub exit_code: Option<i32>,
    pub signal: String,
    pub error: Option<String>,
    pub reaped: bool,
    /// GitPulse ended it: a Close (from its tab or from Sessions), the app's
    /// shutdown, or the reader stopping a session it could no longer serve
    /// (then `error` says why). False for an end nobody here asked for: the
    /// program exiting on its own, or a signal from outside. A view offers to
    /// resume a conversation only for the second kind, and only when GitPulse
    /// did not end it deliberately.
    pub ended_by_gitpulse: bool,
}

/// Task-run bookkeeping at the existing PTY boundary. The observer cannot
/// replace argv or execute a second child. A refused claim prevents spawning.
pub(crate) trait SessionObserver: Send + Sync {
    fn run_id(&self) -> &str;
    fn before_spawn(&self, session_id: &str) -> Result<(), String>;
    /// The process started: its id and creation identity, read right after
    /// the fork, or why they could not be read.
    fn started(
        &self,
        session_id: &str,
        process: Result<(u32, String), String>,
    ) -> Result<(), String>;
    fn spawn_failed(&self, session_id: &str, reason: &str);
    fn finished(&self, payload: &TerminalExitPayload);
}

/// The observer of a session nobody observes: it has no values, so a
/// [`start_session_with`] instantiated with it carries no observer calls.
///
/// The terminal host starts every session this way. Through `dyn
/// SessionObserver` its copy of the engine was shared with the app's, and
/// release LTO folded those calls into the app's one implementor
/// (`workbench::terminal_run::RunObserver<Wry>`), whose window-stack code the
/// host's own LTO had already dropped: `gitpulse-ptyd` stopped linking.
#[cfg(unix)]
pub(crate) enum NoObserver {}

#[cfg(unix)]
impl SessionObserver for NoObserver {
    fn run_id(&self) -> &str {
        match *self {}
    }
    fn before_spawn(&self, _session_id: &str) -> Result<(), String> {
        match *self {}
    }
    fn started(
        &self,
        _session_id: &str,
        _process: Result<(u32, String), String>,
    ) -> Result<(), String> {
        match *self {}
    }
    fn spawn_failed(&self, _session_id: &str, _reason: &str) {
        match *self {}
    }
    fn finished(&self, _payload: &TerminalExitPayload) {
        match *self {}
    }
}

pub const AGENT_META_EVENT: &str = "terminal-agent-meta";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionMeta {
    pub agent: String,
    pub conversation_id: String,
    pub artifact_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalAgentMetaPayload {
    pub id: String,
    pub agent: String,
    pub conversation_id: String,
    pub artifact_dir: Option<String>,
}

pub const AGENT_TOUCHED_FILE_EVENT: &str = "terminal-agent-touched-file";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalAgentTouchedFilePayload {
    pub id: String,
    pub repo_path: String,
    pub path: String,
    pub artifact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentArtifactRead {
    pub title: String,
    pub absolute_path: String,
    pub repo_relative_path: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub last_exit_code: Option<i32>,
    pub command_running: bool,
    pub command_seq: u64,
    #[serde(default)]
    pub event_seq: u64,
    #[serde(default)]
    pub last_command_event_seq: u64,
    #[serde(default)]
    pub last_herdr_event_seq: u64,
    #[serde(default)]
    pub last_dev_event_seq: u64,
    pub herdr_status: Option<crate::alerts::scan::HerdrStatus>,
    pub dev_server_url: Option<String>,
    pub ended: bool,
    /// An interactive dialog the agent in this session is showing and waiting
    /// on. Set from its rendered output (see [`AgentPrompt`]), cleared when the
    /// user answers, a hook reports the agent working again, or the session ends.
    #[serde(default)]
    pub agent_prompt: Option<AgentPrompt>,
    #[serde(default)]
    pub last_prompt_event_seq: u64,
    /// Sticky DECSET/DECRST `?2004h`/`?2004l` bracketed paste mode state.
    #[serde(default)]
    pub bracketed_paste_mode: bool,
    /// True once the agent TUI or `SessionStart` hook signals readiness.
    #[serde(default)]
    pub boot_ready: bool,
    /// Unix milliseconds of the most recent PTY output byte observed.
    #[serde(default)]
    pub last_output_ms: u64,
    /// The key of the latest prompt the shell integration reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_key: Option<String>,
    /// How the reader cut this session's output into messages. Filled when the
    /// snapshot is read (the reader counts in atomics, not under this lock);
    /// absent from the wire while nothing has been sent.
    #[serde(default, skip_serializing_if = "OutputMessageStats::is_empty")]
    pub output_messages: OutputMessageStats,
}

/// Upper bounds, in bytes, of the message-size buckets: below 512, below
/// 1024, below 4096, below 16384, and up to `OUTPUT_CHUNK_BYTES`.
pub const MESSAGE_SIZE_BOUNDS: [usize; 5] = [512, 1024, 4096, 16384, 65536];

/// Messages and bytes the reader has sent a view, bucketed by message size
/// (see [`MESSAGE_SIZE_BOUNDS`]). A message is one flush of the reader's
/// gather, counted whatever its route (delivered, held or shed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputMessageStats {
    pub messages: u64,
    pub bytes: u64,
    pub buckets: [u64; 5],
}

impl OutputMessageStats {
    fn is_empty(&self) -> bool {
        self.messages == 0
    }
}

/// [`OutputMessageStats`] as the reader keeps it: atomics, so a flush costs
/// three relaxed increments and no lock.
#[derive(Default)]
struct OutputMessageCounters {
    messages: AtomicU64,
    bytes: AtomicU64,
    buckets: [AtomicU64; 5],
}

impl OutputMessageCounters {
    fn record(&self, len: usize) {
        let bucket = MESSAGE_SIZE_BOUNDS
            .iter()
            .position(|bound| len < *bound)
            .unwrap_or(MESSAGE_SIZE_BOUNDS.len() - 1);
        self.messages.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(unix)]
    fn snapshot(&self) -> OutputMessageStats {
        OutputMessageStats {
            messages: self.messages.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            buckets: std::array::from_fn(|i| self.buckets[i].load(Ordering::Relaxed)),
        }
    }
}

/// Origin of a PTY write, used by the per-session input arbiter so only human
/// keystrokes dismiss standing permission dialogs or latch active human drafts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputOrigin {
    Human,
    Orchestrator,
    // A peer wake is delivered through the Unix terminal host.
    #[cfg_attr(not(unix), allow(dead_code))]
    PeerWake,
}

/// What an agent's dialog asks. Only commands waiting for a permission are
/// read from the screen today, so `kind` is `"permission"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPrompt {
    pub kind: String,
    /// The command the dialog names, secret-redacted and bounded.
    pub detail: Option<String>,
    /// Unix milliseconds when the dialog was first seen.
    pub since_ms: u64,
}

/// `AgentPrompt::kind` of a command permission dialog.
pub(crate) const AGENT_PROMPT_PERMISSION: &str = "permission";
/// Characters of a dialog's command kept in telemetry and sent in banners.
const MAX_AGENT_PROMPT_DETAIL_CHARS: usize = 400;

/// Whether keystrokes answer or dismiss a dialog: anything but cursor
/// navigation (`ESC [ … final`, `ESC O x`), which only moves the highlight.
pub(crate) fn input_answers_prompt(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        // A terminal's reply in a control string (OSC, DCS, APC), up to the BEL
        // or `ESC \` that ends it.
        if bytes[i] == 0x1b && matches!(bytes.get(i + 1), Some(b']' | b'P' | b'_')) {
            let body = &bytes[i + 2..];
            let end = body.iter().enumerate().find_map(|(at, &b)| {
                (b == 0x07)
                    .then_some(at + 1)
                    .or_else(|| body[at..].starts_with(b"\x1b\\").then_some(at + 2))
            });
            if let Some(end) = end {
                i += 2 + end;
                continue;
            }
        }
        if bytes[i] == 0x1b && matches!(bytes.get(i + 1), Some(b'[' | b'O')) {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            i += 1;
            continue;
        }
        return true;
    }
    false
}

/// Whether one keystroke can end a dialog: Enter, Escape, a digit, or y and n
/// where `takes_y_n` says its dialogs do. Letters, Tab and arrows move within
/// one.
pub(crate) fn ends_dialog(bytes: &[u8], takes_y_n: bool) -> bool {
    // A key may arrive with the Enter that follows it.
    let key = bytes
        .strip_suffix(b"\r")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .filter(|key| !key.is_empty())
        .unwrap_or(bytes);
    matches!(
        key,
        b"\r" | b"\n" | b"\r\n" | b"\x1b" | b"\x1b[13u" | b"\x1b[27u" | [b'0'..=b'9']
    ) || (takes_y_n && matches!(key, [b'y' | b'Y' | b'n' | b'N']))
}

/// Whether a person's keystroke moves about or types in an open dialog, as
/// against what the terminal answers by itself.
pub(crate) fn moves_in_dialog(bytes: &[u8]) -> bool {
    const ARROWS: [&[u8]; 8] = [
        b"\x1b[A", b"\x1b[B", b"\x1b[C", b"\x1b[D", b"\x1bOA", b"\x1bOB", b"\x1bOC", b"\x1bOD",
    ];
    input_answers_prompt(bytes) || ARROWS.contains(&bytes)
}

/// Drops the standing dialog, if any. `true` when there was one.
pub(crate) fn clear_agent_prompt(state: &mut SessionTelemetry) -> bool {
    state.agent_prompt.take().is_some()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedSessionMeta {
    pub session_id: String,
    pub repo: String,
    pub cwd: String,
    pub rows: u16,
    pub cols: u16,
    pub launcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_meta: Option<AgentSessionMeta>,
    #[serde(default)]
    pub isolation_posture: crate::isolation::policy::IsolationPosture,
    pub telemetry: SessionTelemetry,
}

pub type SharedSessionTelemetry = Arc<(Mutex<SessionTelemetry>, std::sync::Condvar)>;

pub fn new_shared_telemetry() -> SharedSessionTelemetry {
    Arc::new((
        Mutex::new(SessionTelemetry::default()),
        std::sync::Condvar::new(),
    ))
}

/// The pipes that attach a sandboxed session's network. Only Linux has them.
#[cfg(target_os = "linux")]
type SandboxPipes = crate::isolation::os_sandbox::BwrapSlirpPipes;
#[cfg(not(target_os = "linux"))]
type SandboxPipes = std::convert::Infallible;

/// Runs `spawn` with the child's ends of `pipes` inheritable, and closes our
/// copies whatever came of it. Called under the inheritance lock, so no other
/// child can take them.
fn offer<T>(
    pipes: Option<&mut SandboxPipes>,
    spawn: impl FnOnce() -> T,
) -> Result<T, CommandError> {
    #[cfg(target_os = "linux")]
    if let Some(pipes) = pipes {
        let offered = pipes.make_child_ends_inheritable();
        let spawned = offered.map(|()| spawn()).map_err(CommandError::plain);
        pipes.close_child_ends();
        return spawned;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pipes;
    Ok(spawn())
}

/// A session's PTY master. `None` once its console was closed because the
/// shell had exited (Windows: see `close_console_when_the_shell_exits`); a
/// resize or a size read then answers that the terminal has closed. On Unix it
/// is always `Some`.
type SharedMaster = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

/// What a resize or size read of a closed terminal answers.
const MASTER_CLOSED: &str = "the terminal has closed";

struct SessionEntry {
    master: SharedMaster,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Bracketed-paste state of the input stream, across chunked writes.
    #[cfg(unix)]
    paste_state: Arc<Mutex<input::PasteState>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    dead: Arc<AtomicBool>,
    flow: Arc<OutputFlow>,
    /// Times the reader returned from waiting for this session to do
    /// something: output, an exit, or a timer. An idle session adds none.
    wakeups: Arc<AtomicU64>,
    /// Where the reader sends output: the channel of the view showing this
    /// session, replaced when another view takes it over.
    output: Arc<OutputSlot>,
    /// The view reports this session's tab is not on screen, so its output is
    /// batched harder (see `HIDDEN_MAX_HOLD`). Unreported is visible.
    hidden: Arc<AtomicBool>,
    /// How the reader has cut this session's output into messages. Read by the
    /// telemetry snapshot, which only Unix hosts serve.
    #[cfg_attr(not(unix), allow(dead_code))]
    output_messages: Arc<OutputMessageCounters>,
    /// Closes in progress on this session (see `ClosingGuard`).
    closing: Arc<AtomicUsize>,
    /// Whether requests its views were shown may still be waiting on an
    /// answer (see `cursor_query::ConsoleWait`). The Windows console watcher
    /// holds its own handle; this one is for the tests that drive the close.
    #[cfg_attr(not(all(test, unix)), allow(dead_code))]
    console_wait: Arc<cursor_query::ConsoleWait>,
    tracked_run: Option<String>,
    spawned: TerminalSpawned,
    /// Canonical repository root. `spawned.cwd` is where the process started,
    /// which may be a directory inside it.
    repo: std::path::PathBuf,
    /// Where this session's keystrokes are written: one thread, in order, so a
    /// child that has stopped reading delays only its own input.
    input: Executor,
    /// Where this session's resizes are applied, apart from `input` so a
    /// write spinning on a full tty never holds a resize behind it.
    geometry: Executor,
    /// Where this session's losses and its end are reported.
    events: Arc<dyn SessionEvents>,
    /// Its newest output, whatever its view did with it. Also the order of
    /// delivery: the reader holds it from keeping a chunk to sending it, and
    /// a view taking the session over holds it across its replay, so the two
    /// never interleave.
    ring: Arc<Mutex<ring::Ring>>,
    /// Structured OSC 7 / 133 / 7501 and loopback readiness telemetry observed
    /// by `SessionWatcher`, plus a condition variable woken on transitions.
    telemetry: SharedSessionTelemetry,
    rows: Arc<AtomicU16>,
    cols: Arc<AtomicU16>,
    /// Where in the output the PTY last changed size. Output drawn before that
    /// was laid out for another width, so replaying it is not enough to
    /// rebuild the screen at the current one (see `Nudge::Attach`).
    size_mark: Arc<ring::SizeMark>,
    parent_session_id: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    child_launcher: Option<String>,
    child_title: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    token_hash_hex: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    isolation_posture: crate::isolation::policy::IsolationPosture,
    container_lane: Option<Arc<ContainerLaneGuard>>,
    os_sandbox_proxy: Option<Arc<ProxyThreadGuard>>,
    #[cfg(target_os = "linux")]
    os_sandbox_slirp: Option<Arc<crate::isolation::os_sandbox::Slirp4netnsGuard>>,
    os_sandbox_signing_broker: Option<Arc<ProxyThreadGuard>>,
    /// [`clock_ms`] when the reader last got output from the child: the
    /// session's own clock for "this terminal has been quiet for".
    last_output_ms: Arc<AtomicU64>,
}

struct ProxyGuardState {
    shutdown: std::sync::mpsc::Sender<()>,
    #[cfg_attr(not(unix), allow(dead_code))]
    cleanup_dir: Option<std::path::PathBuf>,
}

struct ProxyThreadGuard(Mutex<Option<ProxyGuardState>>);

impl ProxyThreadGuard {
    fn new(tx: std::sync::mpsc::Sender<()>) -> Self {
        Self::new_with_cleanup(tx, None)
    }

    fn new_with_cleanup(
        tx: std::sync::mpsc::Sender<()>,
        cleanup_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self(Mutex::new(Some(ProxyGuardState {
            shutdown: tx,
            cleanup_dir,
        })))
    }

    fn stop(&self) {
        if let Some(state) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = state.shutdown.send(());
            if let Some(dir) = state.cleanup_dir {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}

impl Drop for ProxyThreadGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ContainerLaneState {
    runtime: crate::isolation::policy::ContainerRuntimeKind,
    lane_id: String,
    isolated_git: crate::isolation::git_boundary::IsolatedGitLane,
    lane_root: std::path::PathBuf,
    proxy_shutdown: Option<std::sync::mpsc::Sender<()>>,
    signing_broker_shutdown: Option<std::sync::mpsc::Sender<()>>,
    preserve_on_drop: bool,
}

impl Drop for ContainerLaneState {
    fn drop(&mut self) {
        if !self.preserve_on_drop {
            remove_container_lane_files(&self.lane_root);
        }
    }
}

/// The clone a container lane works in, and its signing helper: all Waylode
/// puts in a lane's folder.
const CONTAINER_LANE_WORKSPACE: &str = "workspace";
const CONTAINER_LANE_SIGNING: &str = "signing";

/// Removes what Waylode put in a lane's folder, then the folder if that leaves
/// it empty. Anything else in it is somebody's.
fn remove_container_lane_files(lane_root: &std::path::Path) {
    for ours in [CONTAINER_LANE_WORKSPACE, CONTAINER_LANE_SIGNING] {
        let _ = std::fs::remove_dir_all(lane_root.join(ours));
    }
    match std::fs::remove_dir(lane_root) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => log::warn!(
            target: "terminal",
            "container lane folder '{}' was kept: {error}",
            lane_root.display()
        ),
        _ => {}
    }
}

/// The folder of a container lane that is still starting. Dropping it undoes
/// the start, so every early return does.
struct StartingContainerLane(Option<std::path::PathBuf>);

impl StartingContainerLane {
    /// Makes the folder, in one step that fails if anything is at the path. A
    /// folder that is already there belongs to another start of the same lane,
    /// or holds what a lane or a person left, and undoing this start would
    /// delete it.
    fn claim(lane_root: std::path::PathBuf, lane_id: &str) -> Result<Self, CommandError> {
        lane_root
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::create_dir(&lane_root))
            .map_err(|error| {
                CommandError::plain(if error.kind() == std::io::ErrorKind::AlreadyExists {
                    format!(
                        "container lane folder '{}' already exists; resolve or remove it before reusing lane '{lane_id}'",
                        lane_root.display()
                    )
                } else {
                    format!("failed to create container lane dir: {error}")
                })
            })?;
        Ok(Self(Some(lane_root)))
    }

    /// The lane has started: its folder is the running lane's to remove.
    fn started(mut self) -> std::path::PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for StartingContainerLane {
    fn drop(&mut self) {
        if let Some(lane_root) = self.0.take() {
            remove_container_lane_files(&lane_root);
        }
    }
}

fn finalize_container_lane_git(state: &mut ContainerLaneState) {
    match crate::isolation::git_boundary::fetch_lane_back_to_host(&state.isolated_git) {
        Ok(sha) => {
            log::info!(
                target: "terminal",
                "fetched container lane branch '{}' back to host ({sha})",
                state.isolated_git.lane_branch
            );
            match crate::isolation::git_boundary::verify_lane_clone_clean(
                &state.isolated_git.clone_dir,
                &state.isolated_git.lane_branch,
            ) {
                Ok(report) if report.clean => {}
                Ok(report) => {
                    state.preserve_on_drop = true;
                    log::warn!(
                        target: "terminal",
                        "container lane '{}' has unsaved workspace state (dirty={}, stashes={}, extra_branches={}); preserving clone at '{}' so no work is lost",
                        state.isolated_git.lane_branch,
                        report.dirty_entries.len(),
                        report.stash_entries.len(),
                        report.extra_branches.len(),
                        state.isolated_git.clone_dir.display()
                    );
                }
                Err(err) => {
                    state.preserve_on_drop = true;
                    log::warn!(
                        target: "terminal",
                        "container lane '{}' cleanliness check failed (preserving clone at '{}'): {err}",
                        state.isolated_git.lane_branch,
                        state.isolated_git.clone_dir.display()
                    );
                }
            }
        }
        Err(err) => {
            // #27: Preserve clone_dir on fetch failure so user/agent work is never deleted.
            state.preserve_on_drop = true;
            log::warn!(
                target: "terminal",
                "container lane '{}' fetch-back failed (preserving clone at '{}'): {err}",
                state.isolated_git.lane_branch,
                state.isolated_git.clone_dir.display()
            );
        }
    }
}

struct ContainerLaneGuard {
    state: Mutex<Option<ContainerLaneState>>,
}

impl ContainerLaneGuard {
    fn new(state: ContainerLaneState) -> Self {
        Self {
            state: Mutex::new(Some(state)),
        }
    }

    fn stop(&self) {
        let Some(mut state) = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        if let Ok(backend) = crate::isolation::backend::select_backend(state.runtime) {
            if let Err(err) = backend.stop_lane(&state.lane_id) {
                log::warn!(
                    target: "terminal",
                    "failed to stop container lane {}: {err}",
                    state.lane_id
                );
            }
        }
        if let Some(ref tx) = state.proxy_shutdown {
            let _ = tx.send(());
        }
        if let Some(ref tx) = state.signing_broker_shutdown {
            let _ = tx.send(());
        }
        finalize_container_lane_git(&mut state);
    }
}

impl Drop for ContainerLaneGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

struct EgressProxyThread {
    addr: String,
    shutdown: std::sync::mpsc::Sender<()>,
}

struct SigningBrokerThread {
    endpoint: String,
    format: crate::isolation::git_signing_broker::SigningFormat,
    shutdown: std::sync::mpsc::Sender<()>,
}

fn spawn_signing_broker_thread(
    config: crate::isolation::git_signing_broker::SigningBrokerConfig,
    unix_socket_path: Option<std::path::PathBuf>,
) -> Result<SigningBrokerThread, String> {
    let format = config.signer.format();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    crate::supervisor::spawn_one_of_many(
        "isolation-git-signing-broker",
        "isolation git signing broker",
        move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ =
                        ready_tx.send(Err(format!("failed to build signing broker runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let started = match unix_socket_path {
                    #[cfg(unix)]
                    Some(ref sock_path) => {
                        crate::isolation::git_signing_broker::start_signing_broker_unix(
                            sock_path, config,
                        )
                        .await
                    }
                    #[cfg(not(unix))]
                    Some(_) => {
                        Err("Unix socket signing broker unsupported on this platform".to_owned())
                    }
                    None => {
                        crate::isolation::git_signing_broker::start_signing_broker_tcp(config).await
                    }
                };
                match started {
                    Ok((handle, server)) => {
                        let endpoint = handle.endpoint.clone();
                        let _ = ready_tx.send(Ok(endpoint));
                        let stop = tokio::task::spawn_blocking(move || {
                            let _ = stop_rx.recv();
                        });
                        tokio::select! {
                            () = server.serve() => {}
                            _ = stop => {}
                        }
                        handle.shutdown();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            });
        },
    )
    .map_err(|e| format!("failed to spawn git signing broker thread: {e}"))?;

    let endpoint = ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "git signing broker startup timed out".to_owned())??;
    Ok(SigningBrokerThread {
        endpoint,
        format,
        shutdown: stop_tx,
    })
}

fn resolve_signing_helper_binary() -> Result<std::path::PathBuf, String> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(if cfg!(windows) {
                "waylode-hook.exe"
            } else {
                "waylode-hook"
            });
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }
    Err("Fail-closed: waylode-hook binary not found for scoped git signing helper".to_owned())
}

fn write_container_signing_helper(dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create container signing helper dir: {e}"))?;
    let helper = dir.join("waylode-git-sign");
    let script = r#"#!/usr/bin/env python3
import base64, json, os, socket, sys

ep = os.environ.get("WAYLODE_SIGNING_BROKER", "").strip()
tok = os.environ.get("WAYLODE_SIGNING_TOKEN", "").strip()
fmt = os.environ.get("WAYLODE_SIGNING_FORMAT", "").strip().lower()
if not ep or not tok:
    sys.stderr.write("waylode-git-sign: scoped signing broker is not configured\n")
    sys.exit(1)

if fmt == "ssh" or "-Y" in sys.argv[1:]:
    fmt = "ssh"
    buf_path = sys.argv[-1]
    with open(buf_path, "rb") as f:
        payload = f.read()
else:
    fmt = "openpgp"
    buf_path = None
    payload = sys.stdin.buffer.read()

req = (json.dumps({
    "token": tok,
    "format": fmt,
    "payload_b64": base64.b64encode(payload).decode("ascii"),
}) + "\n").encode("utf-8")

if ep.startswith("unix://"):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(15.0)
    s.connect(ep[len("unix://"):])
else:
    hostport = ep[len("tcp://"):] if ep.startswith("tcp://") else ep
    host, port = hostport.rsplit(":", 1)
    s = socket.create_connection((host, int(port)), timeout=15.0)

s.sendall(req)
data = b""
while not data.endswith(b"\n"):
    chunk = s.recv(65536)
    if not chunk:
        break
    data += chunk
s.close()

resp = json.loads(data.decode("utf-8"))
if not resp.get("ok"):
    sys.stderr.write("waylode-git-sign: " + str(resp.get("error", "rejected")) + "\n")
    sys.exit(1)

sig = base64.b64decode(resp["signature_b64"])
if fmt == "ssh":
    with open(buf_path + ".sig", "wb") as f:
        f.write(sig)
else:
    status_b64 = resp.get("status_b64")
    if status_b64:
        sys.stderr.buffer.write(base64.b64decode(status_b64))
    else:
        sys.stderr.write("[GNUPG:] SIG_CREATED \n")
    sys.stdout.buffer.write(sig)
"#;
    std::fs::write(&helper, script)
        .map_err(|e| format!("failed to write container signing helper: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod container signing helper: {e}"))?;
    }
    Ok(helper)
}

fn spawn_egress_proxy_thread(
    policy: crate::isolation::policy::EgressPolicy,
    secrets: crate::isolation::egress_proxy::ProxySecretStore,
    auth_token: String,
) -> Result<EgressProxyThread, String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    // One proxy thread per isolated session, supervised so a panic is
    // recorded in Diagnostics; the proxy's accept loop runs on this thread's
    // own runtime, never detached.
    crate::supervisor::spawn_one_of_many(
        "isolation-egress-proxy",
        "isolation egress proxy",
        move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to build proxy runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let audit = crate::isolation::effective::global_egress_audit_log().clone();
                match crate::isolation::egress_proxy::start_egress_proxy_with_audit(
                    policy,
                    secrets,
                    audit,
                    Some(auth_token),
                )
                .await
                {
                    Ok((handle, server)) => {
                        let addr = handle.addr.to_string();
                        let _ = ready_tx.send(Ok(addr));
                        let stop = tokio::task::spawn_blocking(move || {
                            let _ = stop_rx.recv();
                        });
                        // Serves until the session lets the proxy go; a
                        // listener that fails ends the proxy as before.
                        tokio::select! {
                            () = server.serve() => {}
                            _ = stop => {}
                        }
                        handle.shutdown();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            });
        },
    )
    .map_err(|e| format!("failed to spawn egress proxy thread: {e}"))?;
    let addr = ready_rx
        .recv()
        .map_err(|_| "egress proxy thread exited before reporting listen address".to_owned())??;
    Ok(EgressProxyThread {
        addr,
        shutdown: stop_tx,
    })
}

#[cfg(target_os = "linux")]
struct EgressProxyUnixThread {
    socket_path: std::path::PathBuf,
    socket_dir: std::path::PathBuf,
    shutdown: std::sync::mpsc::Sender<()>,
}

#[cfg(target_os = "linux")]
fn spawn_egress_proxy_unix_thread(
    policy: crate::isolation::policy::EgressPolicy,
    secrets: crate::isolation::egress_proxy::ProxySecretStore,
    auth_token: String,
) -> Result<EgressProxyUnixThread, String> {
    let (ready_tx, ready_rx) =
        std::sync::mpsc::channel::<Result<(std::path::PathBuf, std::path::PathBuf), String>>();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    crate::supervisor::spawn_one_of_many(
        "isolation-egress-proxy-unix",
        "isolation egress proxy (unix)",
        move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to build proxy runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let audit = crate::isolation::effective::global_egress_audit_log().clone();
                match crate::isolation::egress_proxy::start_egress_proxy_unix_with_audit(
                    policy,
                    secrets,
                    audit,
                    Some(auth_token),
                )
                .await
                {
                    Ok((handle, server)) => {
                        let paths = (handle.socket_path.clone(), handle.socket_dir.clone());
                        let _ = ready_tx.send(Ok(paths));
                        let stop = tokio::task::spawn_blocking(move || {
                            let _ = stop_rx.recv();
                        });
                        tokio::select! {
                            () = server.serve() => {}
                            _ = stop => {}
                        }
                        handle.shutdown();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            });
        },
    )
    .map_err(|e| format!("failed to spawn unix egress proxy thread: {e}"))?;
    let (socket_path, socket_dir) = ready_rx
        .recv()
        .map_err(|_| "unix egress proxy thread exited before reporting socket path".to_owned())??;
    Ok(EgressProxyUnixThread {
        socket_path,
        socket_dir,
        shutdown: stop_tx,
    })
}

fn resolve_container_image(
    audit: &crate::isolation::devcontainer::DevcontainerAudit,
    is_default_shell: bool,
    provider: Option<&str>,
    resolved_shell: &str,
) -> Result<String, String> {
    if let Some(ref image) = audit.safe_image {
        return Ok(image.clone());
    }
    let detected_provider = provider
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .or_else(|| {
            (!is_default_shell)
                .then(|| launcher_kind(resolved_shell))
                .flatten()
        });
    if let Some(cli) = detected_provider {
        return Err(format!(
            "Cannot launch provider CLI '{cli}' in Container posture without a `.devcontainer/devcontainer.json` image containing '{cli}'. Provide an admitted `.devcontainer/devcontainer.json` with a pre-built image instead of falling back to bare ubuntu:24.04."
        ));
    }
    Ok("ubuntu:24.04".to_owned())
}

fn collect_proxy_secrets(
    egress: &crate::isolation::policy::EgressPolicy,
    env: Option<&HashMap<String, String>>,
) -> crate::isolation::egress_proxy::ProxySecretStore {
    let mut secrets = crate::isolation::egress_proxy::ProxySecretStore::default();
    for binding in &egress.credential_bindings {
        if let Some(val) = env
            .and_then(|m| m.get(&binding.env_var))
            .cloned()
            .or_else(|| std::env::var(&binding.env_var).ok())
        {
            if !val.is_empty() {
                secrets.secrets_by_env.insert(binding.env_var.clone(), val);
            }
        }
    }
    secrets
}

/// Drops credential-shaped variables (`GH_TOKEN`, `AWS_SECRET_ACCESS_KEY`,
/// `NPM_TOKEN`, `OPENAI_API_KEY`, ...) the sandboxed child inherited from this
/// process, so an ambient token never reaches an agent whose filesystem and
/// network the sandbox is there to confine. A variable the caller named in
/// `caller_env` is the launcher's deliberate grant (a provider key for the
/// CLI being run) and stays. Classification is
/// [`crate::engine::process::is_credential_env_name`], the env-scrubbing owner's.
fn scrub_inherited_credential_env(
    cmd: &mut CommandBuilder,
    caller_env: Option<&HashMap<String, String>>,
) {
    scrub_inherited_env(
        cmd,
        caller_env,
        crate::engine::process::is_credential_env_name,
    );
}

/// Drops the variables `withheld` names, except those the caller granted.
fn scrub_inherited_env(
    cmd: &mut CommandBuilder,
    caller_env: Option<&HashMap<String, String>>,
    withheld: impl Fn(&str) -> bool,
) {
    let inherited: Vec<String> = cmd
        .iter_full_env_as_str()
        .map(|(key, _)| key)
        .filter(|key| withheld(key))
        .filter(|key| !caller_env.is_some_and(|granted| granted.contains_key(*key)))
        .map(str::to_owned)
        .collect();
    for key in inherited {
        cmd.env_remove(key);
    }
}

/// The macOS test entry: Seatbelt has no Unix egress bridge (that is Linux
/// bwrap only), so it never carries a bridge token or slirp4netns fds.
#[cfg(all(test, target_os = "macos"))]
fn prepare_os_sandbox_pty_command(
    resolved_program: &str,
    is_default_shell: bool,
    args: Option<&[String]>,
    env: Option<&HashMap<String, String>>,
    cwd: &std::path::Path,
    spec: &crate::isolation::policy::IsolationSpawnSpec,
    proxy_url_override: Option<&str>,
) -> Result<CommandBuilder, String> {
    prepare_os_sandbox_pty_command_with_fds(
        resolved_program,
        is_default_shell,
        args,
        env,
        cwd,
        spec,
        proxy_url_override,
        None,
        None,
        None,
    )
}

/// Environment keys shell integration may set or clear on a default shell.
const SHELL_INTEGRATION_ENV_KEYS: [&str; 8] = [
    shell_integration::BASH_INTEGRATION_PATH_ENV,
    shell_integration::LEGACY_BASH_INTEGRATION_PATH_ENV,
    "ZDOTDIR",
    shell_integration::USER_ZDOTDIR_ENV,
    shell_integration::LEGACY_USER_ZDOTDIR_ENV,
    shell_integration::ZSH_SHIM_DIR_ENV,
    shell_integration::LEGACY_ZSH_SHIM_DIR_ENV,
    "XDG_DATA_DIRS",
];

/// The command that runs INSIDE the OS sandbox, with shell integration already
/// applied. Integration rewrites a bash default shell's arguments
/// (`--rcfile <script> -i`), so it must see the shell's own argv: applied to
/// the wrapped command it would truncate the sandbox wrapper's arguments
/// instead and leave `bwrap --rcfile ...`.
fn os_sandbox_inner_command(
    resolved_program: &str,
    is_default_shell: bool,
    args: Option<&[String]>,
    env: Option<&HashMap<String, String>>,
    cwd: &std::path::Path,
    pty_env: &PtyEnv,
    integration_dir: Option<&std::path::Path>,
) -> CommandBuilder {
    let mut inner =
        build_pty_command(resolved_program, is_default_shell, args, env, cwd, pty_env).cmd;
    if let Some(dir) = integration_dir {
        shell_integration::apply_to_default_shell_in(
            &mut inner,
            resolved_program,
            is_default_shell,
            args.is_some_and(|a| !a.is_empty()),
            dir,
        );
    }
    inner
}

/// The integration directory, unless `spec` keeps the sandbox from reading it.
/// The default macOS state directory is a protected path, and bash given an
/// unreadable `--rcfile` silently starts with no startup files at all, so the
/// shell then runs without integration, as an ordinary login shell. Paths are
/// resolved as the sandbox profile resolves them.
fn sandbox_readable_integration_dir(
    dir: Option<std::path::PathBuf>,
    spec: &crate::isolation::policy::IsolationSpawnSpec,
) -> Option<std::path::PathBuf> {
    use crate::isolation::os_sandbox::canonicalize_for_sandbox;
    dir.filter(|dir| {
        let dir = canonicalize_for_sandbox(dir);
        !spec
            .deny_read
            .iter()
            .any(|denied| dir.starts_with(canonicalize_for_sandbox(std::path::Path::new(denied))))
    })
}

/// Carries the shell-integration environment of the inner command over to the
/// wrapped one, which is the process the PTY actually spawns.
fn forward_shell_integration_env(inner: &CommandBuilder, cmd: &mut CommandBuilder) {
    for key in SHELL_INTEGRATION_ENV_KEYS {
        match inner.get_env(key) {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_os_sandbox_pty_command_with_fds(
    resolved_program: &str,
    is_default_shell: bool,
    args: Option<&[String]>,
    env: Option<&HashMap<String, String>>,
    cwd: &std::path::Path,
    spec: &crate::isolation::policy::IsolationSpawnSpec,
    proxy_url_override: Option<&str>,
    proxy_bridge_token: Option<&str>,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
) -> Result<CommandBuilder, String> {
    let pty_env = PtyEnv::from_process();
    let integration_dir = sandbox_readable_integration_dir(crate::path_layout::state_dir(), spec);
    let inner_cmd = os_sandbox_inner_command(
        resolved_program,
        is_default_shell,
        args,
        env,
        cwd,
        &pty_env,
        integration_dir.as_deref(),
    );
    let inner_args: Vec<String> = inner_cmd
        .get_argv()
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    let wrapped = crate::isolation::os_sandbox::wrap_command_with_fds(
        resolved_program,
        &inner_args,
        spec,
        info_fd,
        block_fd,
    )?;
    let mut cmd = build_pty_command(
        &wrapped.program,
        false,
        Some(&wrapped.args),
        env,
        cwd,
        &pty_env,
    )
    .cmd;
    // Before the sandbox strips and scrubs below, so those still have the last word.
    forward_shell_integration_env(&inner_cmd, &mut cmd);

    for key in crate::isolation::os_sandbox::SANDBOX_STRIPPED_ENV_VARS
        .iter()
        .copied()
        .chain(wrapped.env_remove.iter().copied())
    {
        cmd.env_remove(key);
    }
    // Before the proxy placeholders below: a credential bound to the egress
    // proxy is re-set to its placeholder, never inherited as the real value.
    scrub_inherited_credential_env(&mut cmd, env);
    for (key, value) in &wrapped.env {
        cmd.env(key, value);
    }
    let uses_unix_bridge = spec.owner == crate::isolation::policy::SandboxOwner::WaylodeBwrap
        && spec.egress.mode == crate::isolation::policy::EgressMode::Allowlist
        && spec.egress_proxy_bridge_socket.is_some();
    if uses_unix_bridge {
        // Placeholders for proxy-injected credentials still apply; HTTP_PROXY
        // itself is exported by `waylode-ptyd egress-bridge` inside the private
        // netns once its local loopback port is bound.
        for binding in &spec.egress.credential_bindings {
            cmd.env(
                &binding.env_var,
                format!("waylode-proxy-placeholder:{}", binding.env_var),
            );
        }
        if let Some(token) = proxy_bridge_token {
            cmd.env(
                crate::isolation::egress_bridge::EGRESS_BRIDGE_TOKEN_ENV,
                token,
            );
        }
    } else {
        let effective_proxy_url = proxy_url_override.map(str::to_owned).or_else(|| {
            if spec.egress.mode == crate::isolation::policy::EgressMode::Allowlist {
                spec.egress_proxy_addr.as_deref().map(|addr| {
                    if addr.starts_with("http://") || addr.starts_with("https://") {
                        addr.to_owned()
                    } else {
                        format!("http://{addr}")
                    }
                })
            } else {
                None
            }
        });
        if let Some(proxy_url) = effective_proxy_url {
            for (key, value) in
                crate::isolation::egress_proxy::sanitized_child_env(&[], &spec.egress, &proxy_url)
            {
                cmd.env(key, value);
            }
        }
    }
    Ok(cmd)
}

/// Milliseconds on a clock that only this process reads, from its first use:
/// a session's quiet time is a difference of two readings, so no wall clock
/// (which can step) is involved.
fn clock_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// How long the ledger's reconcile waits for the hosts of earlier versions.
const EARLIER_HOSTS_WAIT: Duration = Duration::from_secs(10);

/// What older-protocol hosts hold, for the ledger's startup reconcile. An older
/// host whose socket has nothing behind it is gone (its sessions died with it);
/// one that is refused, failed or has no dialect here could not be asked.
#[cfg(unix)]
pub(crate) fn foreign_holds(reports: &[LegacyHostReport]) -> session_ledger::ForeignHolds {
    use host::legacy::LegacyStatus;
    let mut holds = session_ledger::ForeignHolds::default();
    for report in reports {
        match &report.status {
            LegacyStatus::Listed { sessions, .. } => {
                holds.held.extend(sessions.iter().map(|s| s.id.clone()));
            }
            LegacyStatus::Unreachable { .. } => {}
            // No dialect means the socket is never connected to, so whether a
            // host is behind it is asked of its lock instead. A socket left by
            // a host that died with the machine holds nothing: treating it as
            // unverified would leave every agent after a reboot "could not
            // check", the very loss this ledger exists to prevent.
            LegacyStatus::NoCompat => {
                let lock_free = report.socket.parent().is_some_and(|dir| {
                    matches!(
                        crate::daemon_lock::running_in(
                            &host::lock_dirs(dir),
                            &host::lock_name(report.protocol)
                        ),
                        Ok(None)
                    )
                });
                if !lock_free {
                    holds.unverified = true;
                }
            }
            LegacyStatus::Refused { .. } | LegacyStatus::Failed { .. } => holds.unverified = true,
        }
    }
    holds
}

/// No terminal hosts off Unix, so nothing is held elsewhere.
#[cfg(not(unix))]
pub(crate) fn foreign_holds(_reports: &[LegacyHostReport]) -> session_ledger::ForeignHolds {
    session_ledger::ForeignHolds::default()
}

/// An earlier terminal host's report. Only Unix has terminal hosts; here the
/// list is always empty, so this carries nothing.
#[cfg(not(unix))]
#[derive(Debug, Clone, Serialize)]
pub struct LegacyHostReport {
    pub protocol: u32,
}

/// Which backend holds the terminals, as Settings and the quit dialog read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalBackendStatus {
    /// `host` (`gitpulse-ptyd`; sessions outlive the app) or `in-process`.
    pub backend: String,
    /// What is wrong with the host, plainly: version skew, a host that would
    /// not start. Empty when nothing is known to be wrong.
    pub trouble: Vec<String>,
    /// Whether managed agent runs (Codex and Claude driven by Manvi) are kept
    /// running too: the same setting, decided by the installed Manvi. Filled
    /// by `cmd_terminal_backend`, which can ask it off the async runtime.
    pub managed: crate::harness::hosted::ManagedHosting,
}

/// In-process PTY engine owning file descriptors, reader threads, flow control,
/// and replay rings. On Unix this runs inside `gitpulse-ptyd` (and in `#[cfg(test)]`
/// behind an in-process test host thread); off Unix it backs [`TerminalSessions`]
/// directly.
#[derive(Clone)]
pub(in crate::terminal) struct Engine {
    pub(in crate::terminal) sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
    pub(in crate::terminal) active_sessions: Arc<AtomicUsize>,
    limit: Arc<AtomicUsize>,
    /// Milliseconds a reader waits on an unacknowledged window before it
    /// sheds (`DEFAULT_OUTPUT_STALL`). Live, so a test can shorten it.
    output_stall_ms: Arc<AtomicU64>,
    /// Where slow terminal commands run, outside Tauri's runtime so a held
    /// session lock never stalls other IPC commands.
    pub(in crate::terminal) control: Executor,
    /// Copies of a starting session's output that the terminal host armed
    /// (`host::transcripts`).
    pub(in crate::terminal) ring_taps: Arc<ring::Taps>,
    /// Authoritative `SessionStart` metadata reported for sessions inside this engine.
    agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>>,
    /// Orchestration registry observing output and child lifecycle inside this engine.
    pub(in crate::terminal) orchestration: Arc<orchestrate::OrchestrationRegistry>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            sessions: Arc::default(),
            active_sessions: Arc::default(),
            limit: Arc::new(AtomicUsize::new(DEFAULT_PTY_SESSIONS)),
            output_stall_ms: Arc::new(AtomicU64::new(DEFAULT_OUTPUT_STALL.as_millis() as u64)),
            control: Executor::new(
                "control",
                MAX_PTY_SESSIONS,
                CONTROL_QUEUE_CAPACITY,
                CONTROL_IDLE,
            ),
            ring_taps: Arc::default(),
            agent_meta: Arc::default(),
            orchestration: Arc::default(),
        }
    }
}

impl Engine {
    pub(in crate::terminal) fn input_lane(&self, session_id: &str) -> Result<Executor, String> {
        self.lock_sessions()
            .get(session_id)
            .map(|session| session.input.clone())
            .ok_or_else(|| format!("Terminal session '{session_id}' not found"))
    }

    pub(in crate::terminal) fn geometry_lane(&self, session_id: &str) -> Result<Executor, String> {
        self.lock_sessions()
            .get(session_id)
            .map(|session| session.geometry.clone())
            .ok_or_else(|| format!("Terminal session '{session_id}' not found"))
    }

    #[cfg(not(unix))]
    pub(in crate::terminal) fn lane_threads(&self) -> usize {
        self.lock_sessions()
            .values()
            .map(|session| session.input.workers() + session.geometry.workers())
            .sum()
    }

    /// The session map, recovering from a poisoned lock. The map holds only
    /// handles, and every writer inserts or removes one whole entry, so a
    /// panic under the lock cannot leave it half-updated; refusing to read it
    /// would leave every terminal untypeable and unclosable until restart.
    pub(in crate::terminal) fn lock_sessions(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, SessionEntry>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(in crate::terminal) fn session_limit(&self) -> usize {
        self.limit.load(Ordering::Acquire)
    }

    pub(in crate::terminal) fn set_session_limit(&self, limit: usize) {
        self.limit
            .store(limit.clamp(1, MAX_PTY_SESSIONS), Ordering::Release);
    }

    pub(in crate::terminal) fn set_output_stall_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(10, 300_000) as u64;
        self.output_stall_ms.store(ms, Ordering::Release);
    }

    fn output_stall(&self) -> Duration {
        Duration::from_millis(self.output_stall_ms.load(Ordering::Acquire))
    }

    /// Records `meta` in this engine's `agent_meta` map without IPC forwarding.
    pub(crate) fn record_agent_meta_local(&self, session_id: &str, meta: AgentSessionMeta) {
        let mut map = self
            .agent_meta
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= MAX_PTY_SESSIONS * 2 && !map.contains_key(session_id) {
            if let Some(stale) = map.keys().next().cloned() {
                map.remove(&stale);
            }
        }
        map.insert(session_id.to_owned(), meta);
    }

    pub(in crate::terminal) fn agent_meta_for(&self, session_id: &str) -> Option<AgentSessionMeta> {
        self.agent_meta
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }
}

/// Direct stream binding for a remote `waylode-ptyd` session attached to a local tab.
pub trait RemoteTerminalHandle: Send + Sync {
    fn write(&self, data: &[u8]) -> Result<(), String>;
    fn resize(&self, rows: u16, cols: u16) -> Result<(), String>;
    fn ack(&self, bytes: usize) -> Result<(), String>;
    fn detach(&self) -> Result<bool, String>;
}

/// Thread-safe registry of live PTY sessions.
///
/// On Unix, PTYs always live in `gitpulse-ptyd` behind `host` (with an embedded
/// unit-test server in `#[cfg(test)]`); non-Unix platforms run `Engine` inline.
#[cfg(unix)]
#[derive(Clone)]
pub struct TerminalSessions {
    limit: Arc<AtomicUsize>,
    output_stall_ms: Arc<AtomicU64>,
    pub(crate) incidents: Arc<incident::Recorder>,
    /// Where slow terminal commands run, outside Tauri's runtime so a blocking
    /// host call never stalls other IPC commands.
    control: Executor,
    /// Where output acknowledgements run: apart from `control`, so slow
    /// commands (kill, context, attach, transcript) cannot hold up credit.
    pub(in crate::terminal) ack: Executor,
    host: host::client::HostClient,
    /// Remote `waylode-ptyd` tab handles keyed by local tab session id.
    remote_sessions: Arc<Mutex<HashMap<String, Arc<dyn RemoteTerminalHandle>>>>,
    /// Whether this app's quit leaves the host's sessions running. Starts
    /// `true` for a live host (updated from the quit choice); `false` when the
    /// host directory itself is unavailable.
    leave_running: Arc<AtomicBool>,
    /// Latest agent `SessionStart` hook metadata per `session_id`, kept live across
    /// app restarts by syncing through `gitpulse-ptyd`.
    agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>>,
    /// Option A child orchestration registry shared with `HostClient::output`.
    pub(crate) orchestration: Arc<orchestrate::OrchestrationRegistry>,
    /// Durable per-tab recovery ledger (`session_ledger`).
    pub(crate) session_ledger: Arc<session_ledger::SessionLedger>,
    /// Direct handle to the backing unit-test engine when constructed with `Default`
    /// in unit tests, so white-box tests can inspect/poison internal engine state.
    #[cfg(test)]
    pub(in crate::terminal) test_engine: Engine,
    #[cfg(test)]
    _unit_host_dir: Option<Arc<tempfile::TempDir>>,
}

/// Thread-safe registry of live PTY sessions for non-Unix platforms without
/// `gitpulse-ptyd`.
#[cfg(not(unix))]
#[derive(Clone)]
pub struct TerminalSessions {
    engine: Engine,
    pub(crate) incidents: Arc<incident::Recorder>,
    control: Executor,
    /// Remote `waylode-ptyd` tab handles keyed by local tab session id.
    remote_sessions: Arc<Mutex<HashMap<String, Arc<dyn RemoteTerminalHandle>>>>,
    pub(crate) orchestration: Arc<orchestrate::OrchestrationRegistry>,
    /// Durable per-tab recovery ledger (`session_ledger`).
    pub(crate) session_ledger: Arc<session_ledger::SessionLedger>,
}

#[cfg(not(unix))]
impl Default for TerminalSessions {
    fn default() -> Self {
        let engine = Engine::default();
        Self {
            control: engine.control.clone(),
            remote_sessions: Arc::default(),
            orchestration: engine.orchestration.clone(),
            engine,
            incidents: Arc::default(),
            session_ledger: Arc::new(session_ledger::SessionLedger::in_memory()),
        }
    }
}

/// How long a unit test's host waits for its first or next connection. The app
/// side looks for the socket every 25 ms, but a loaded runner can keep it from
/// running for longer than half a second, and a host that left meanwhile takes
/// its socket with it.
#[cfg(all(unix, test))]
const UNIT_HOST_IDLE_EXIT: Duration = Duration::from_secs(2);

#[cfg(all(unix, test))]
impl Default for TerminalSessions {
    /// Unit-test host-backed registry running an in-process `gitpulse-ptyd` server
    /// over a real private Unix socket inside a short-lived temp directory.
    fn default() -> Self {
        let test_engine = Engine::default();
        let tmp_base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let unit_dir = Arc::new(
            tempfile::Builder::new()
                .prefix("ut")
                .tempdir_in(tmp_base)
                .expect("unit test terminal host tempdir"),
        );
        let config = host::client::HostConfig {
            dir: unit_dir.path().to_path_buf(),
            binary: None,
            idle_exit: Some(UNIT_HOST_IDLE_EXIT),
            log_dir: None,
        };
        let orchestration: Arc<orchestrate::OrchestrationRegistry> = Arc::default();
        let agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>> = Arc::default();
        let server_engine = test_engine.clone();
        let server_dir = unit_dir.clone();
        let starter_seq = Arc::new(AtomicU64::new(0));
        let host = host::client::HostClient::for_unit_test_with_shared_state(
            config,
            orchestration.clone(),
            agent_meta.clone(),
            move |cfg| {
                let seq = starter_seq.fetch_add(1, Ordering::Relaxed);
                let dir_guard = server_dir.clone();
                let engine = server_engine.clone();
                let serve_cfg = host::server::ServeConfig {
                    dir: cfg.dir.clone(),
                    idle_exit: cfg.idle_exit.unwrap_or(UNIT_HOST_IDLE_EXIT),
                    wakeups: None,
                };
                crate::supervisor::spawn_one_of_many(
                    format!("unit-ptyd-{seq}"),
                    "unit test terminal host",
                    move || {
                        let _dir_guard = dir_guard;
                        let _ = host::server::serve_for_unit_test(serve_cfg, engine);
                    },
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            },
        );
        Self {
            limit: Arc::new(AtomicUsize::new(DEFAULT_PTY_SESSIONS)),
            output_stall_ms: Arc::new(AtomicU64::new(DEFAULT_OUTPUT_STALL.as_millis() as u64)),
            incidents: Arc::default(),
            control: Executor::new(
                "control",
                MAX_PTY_SESSIONS,
                CONTROL_QUEUE_CAPACITY,
                CONTROL_IDLE,
            ),
            ack: ack_executor(),
            host,
            remote_sessions: Arc::default(),
            leave_running: Arc::new(AtomicBool::new(true)),
            agent_meta,
            orchestration,
            session_ledger: Arc::new(session_ledger::SessionLedger::in_memory()),
            test_engine,
            _unit_host_dir: Some(unit_dir),
        }
    }
}

/// [`TerminalSessions`] without the claim on the host connection: it can be
/// stored inside the registry the sessions own and still let them drop.
#[cfg(unix)]
struct WeakTerminalSessions {
    host: host::client::WeakHostClient,
    orchestration: std::sync::Weak<orchestrate::OrchestrationRegistry>,
    rest: SessionParts,
}

/// What a weak handle keeps strongly: state that owns no connection.
#[cfg(unix)]
struct SessionParts {
    limit: Arc<AtomicUsize>,
    output_stall_ms: Arc<AtomicU64>,
    incidents: Arc<incident::Recorder>,
    control: Executor,
    ack: Executor,
    remote_sessions: Arc<Mutex<HashMap<String, Arc<dyn RemoteTerminalHandle>>>>,
    leave_running: Arc<AtomicBool>,
    agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>>,
    session_ledger: Arc<session_ledger::SessionLedger>,
    #[cfg(test)]
    test_engine: Engine,
    #[cfg(test)]
    unit_host_dir: Option<Arc<tempfile::TempDir>>,
}

#[cfg(unix)]
impl TerminalSessions {
    fn downgrade(&self) -> WeakTerminalSessions {
        WeakTerminalSessions {
            host: self.host.downgrade(),
            orchestration: Arc::downgrade(&self.orchestration),
            rest: SessionParts {
                limit: self.limit.clone(),
                output_stall_ms: self.output_stall_ms.clone(),
                incidents: self.incidents.clone(),
                control: self.control.clone(),
                ack: self.ack.clone(),
                remote_sessions: self.remote_sessions.clone(),
                leave_running: self.leave_running.clone(),
                agent_meta: self.agent_meta.clone(),
                session_ledger: self.session_ledger.clone(),
                #[cfg(test)]
                test_engine: self.test_engine.clone(),
                #[cfg(test)]
                unit_host_dir: self._unit_host_dir.clone(),
            },
        }
    }
}

#[cfg(unix)]
impl WeakTerminalSessions {
    /// `None` once the app has dropped its sessions.
    fn upgrade(&self) -> Option<TerminalSessions> {
        let rest = &self.rest;
        Some(TerminalSessions {
            limit: rest.limit.clone(),
            output_stall_ms: rest.output_stall_ms.clone(),
            incidents: rest.incidents.clone(),
            control: rest.control.clone(),
            ack: rest.ack.clone(),
            host: self.host.upgrade()?,
            remote_sessions: rest.remote_sessions.clone(),
            leave_running: rest.leave_running.clone(),
            agent_meta: rest.agent_meta.clone(),
            orchestration: self.orchestration.upgrade()?,
            session_ledger: rest.session_ledger.clone(),
            #[cfg(test)]
            test_engine: rest.test_engine.clone(),
            #[cfg(test)]
            _unit_host_dir: rest.unit_host_dir.clone(),
        })
    }
}

/// No host connection exists off Unix, so there is nothing to keep open.
#[cfg(not(unix))]
struct WeakTerminalSessions(TerminalSessions);

#[cfg(not(unix))]
impl TerminalSessions {
    fn downgrade(&self) -> WeakTerminalSessions {
        WeakTerminalSessions(self.clone())
    }
}

#[cfg(not(unix))]
impl WeakTerminalSessions {
    fn upgrade(&self) -> Option<TerminalSessions> {
        Some(self.0.clone())
    }
}

/// The durable session ledger is the same on every platform: Unix keeps it
/// beside the terminal host, Windows beside the in-process engine.
impl TerminalSessions {
    /// Durable per-tab recovery ledger for hosted agent & shell tabs.
    pub fn session_ledger(&self) -> &Arc<session_ledger::SessionLedger> {
        &self.session_ledger
    }

    /// Marks every non-withdrawn running session as `AppQuit` before shutdown
    /// sends `SIGHUP`, unless the quit chose to leave host sessions running.
    pub fn mark_app_quit_sessions(&self) -> usize {
        if self.leaves_sessions_running() {
            return 0;
        }
        let mut own = std::collections::HashSet::new();
        if self.host_pid().is_some() {
            if let Ok(listed) = list_sessions(self) {
                own.extend(listed.into_iter().map(|session| session.id));
            }
        }
        self.session_ledger.mark_app_quit_with(&own)
    }

    /// Reconciles leftover `Running` rows on startup against currently live PTYs.
    ///
    /// The hosts of earlier versions are asked first, and waited for: what they
    /// run is not lost. When a host cannot be asked this changes nothing and leaves
    /// [`session_ledger::SessionLedger::reconcile_pending`] set, so the view says
    /// the ledger is unreconciled; the host's next successful connect retries
    /// (`SessionEvents::host_adopted`, bounded by `MAX_RECONCILE_RETRIES`).
    pub fn reconcile_session_ledger(&self) -> usize {
        self.reconcile_session_ledger_within(EARLIER_HOSTS_WAIT)
    }

    pub(crate) fn reconcile_session_ledger_within(&self, within: Duration) -> usize {
        let _gate = self.session_ledger.reconcile_gate();
        let foreign = match self.earlier_holds(within) {
            Ok(Some(foreign)) => foreign,
            Ok(None) => {
                log::warn!(target: "terminal", "session ledger reconciliation waits for the terminal hosts of earlier versions");
                return 0;
            }
            Err(error) => {
                log::warn!(target: "terminal", "skipping session ledger reconciliation because the terminal host could not be reached: {error}");
                return 0;
            }
        };
        // Before the listing: a session started after it is not judged by it.
        let known = self.session_ledger.running_terminal_ids();
        match list_sessions(self) {
            Ok(listed) => {
                let live_ids: std::collections::HashSet<String> =
                    listed.into_iter().map(|s| s.id).collect();
                // Sessions an earlier host still runs are alive too: a row for
                // one is never `lost`, and so never offered for reopen.
                self.session_ledger
                    .settle(&live_ids, &foreign, Some(&known))
            }
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "skipping session ledger reconciliation because live sessions could not be queried: {error}"
                );
                0
            }
        }
    }

    /// What the hosts of earlier versions hold, asked for the open connection.
    /// `None` when they have not all been asked within `within`.
    #[cfg(unix)]
    fn earlier_holds(
        &self,
        within: Duration,
    ) -> Result<Option<session_ledger::ForeignHolds>, String> {
        let asked = self.host.earlier_hosts(within)?;
        Ok(asked.map(|(hosts, unknown)| {
            let mut holds = foreign_holds(&hosts);
            holds.unverified |= unknown;
            holds
        }))
    }

    #[cfg(not(unix))]
    fn earlier_holds(
        &self,
        _within: Duration,
    ) -> Result<Option<session_ledger::ForeignHolds>, String> {
        Ok(Some(foreign_holds(&[])))
    }

    /// Judges again the sessions the ledger left to earlier hosts, now that more
    /// is known of those. Returns whether there were any.
    pub fn resettle_session_ledger(&self) -> bool {
        let _gate = self.session_ledger.reconcile_gate();
        let left = self.session_ledger.elsewhere_ids();
        // One that never completed is owed whole, and judges these as well.
        if left.is_empty() || self.session_ledger.reconcile_pending() {
            return false;
        }
        let Ok(Some(foreign)) = self.earlier_holds(Duration::ZERO) else {
            return false;
        };
        let Ok(listed) = list_sessions(self) else {
            return false;
        };
        let live = listed.into_iter().map(|s| s.id).collect();
        self.session_ledger.settle(&live, &foreign, Some(&left));
        true
    }

    /// The reconcile a later host connect owes: `None` when none is owed or the
    /// retries are spent, else how many rows it changed.
    pub fn retry_session_ledger_reconcile(&self) -> Option<usize> {
        self.session_ledger
            .begin_reconcile_retry()
            .then(|| self.reconcile_session_ledger())
    }

    /// The hosted session's input lane. Windows runs sessions in process and
    /// takes its lane from the engine (the `cfg(not(unix))` impl below).
    #[cfg(unix)]
    pub(crate) fn input_lane(&self, session_id: &str) -> Result<Executor, String> {
        self.host.input_lane(session_id)
    }
}

#[cfg(feature = "gui")]
impl TerminalSessions {
    /// Connects what orchestration raises about a session: `mavi-child-state`
    /// events to the app, and hook reports from the alert bridge to this
    /// registry: a `permission_prompt` opens the session's agent prompt (a
    /// hooked agent parked on the person), a resolving event closes it.
    fn bind_orchestration_events<R: tauri::Runtime>(&self, app: &AppHandle<R>) {
        self.orchestration.set_child_state_emitter(Arc::new(
            orchestrate::AppOrchestrateUiSink::new(app.clone()),
        ));
        let registry = self.orchestration.clone();
        crate::alerts::bridge::observe_hook_prompts(move |notice| {
            registry.note_hook_lifecycle(notice);
        });
        // The registry holds this closer and the registry is reachable from the
        // host client, so a strong `TerminalSessions` here would keep the host
        // connection open after the app dropped it, and an exit that happened
        // with no app would be delivered live instead of kept as a receipt.
        let sessions = self.downgrade();
        let app_handle = app.clone();
        self.orchestration
            .set_parent_exit_closer(Arc::new(move |parent_id, child_ids| {
                let parent = parent_id.to_owned();
                let Some(state) = sessions.upgrade() else {
                    return;
                };
                let ui = orchestrate::AppOrchestrateUiSink::new(app_handle.clone());
                let _ = crate::supervisor::spawn_once(
                    "terminal-parent-exit-close",
                    "close orchestrated children after parent exit",
                    move || {
                        orchestrate::close_children_on_parent_exit(
                            &state, &ui, &parent, &child_ids,
                        );
                    },
                );
            }));
    }
}

#[cfg(unix)]
impl TerminalSessions {
    /// Creates an isolated registry backed by `ledger` (used by persistence tests).
    #[cfg(test)]
    pub fn with_ledger(ledger: Arc<session_ledger::SessionLedger>) -> Self {
        Self {
            session_ledger: ledger,
            ..Self::default()
        }
    }

    /// A registry whose sessions live in the terminal host described by
    /// `config`. Nothing connects until the first call (or [`Self::connect_host`]).
    pub fn with_host(config: host::client::HostConfig) -> Self {
        let orchestration: Arc<orchestrate::OrchestrationRegistry> = Arc::default();
        let agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>> = Arc::default();
        Self {
            limit: Arc::new(AtomicUsize::new(DEFAULT_PTY_SESSIONS)),
            output_stall_ms: Arc::new(AtomicU64::new(DEFAULT_OUTPUT_STALL.as_millis() as u64)),
            incidents: Arc::default(),
            control: Executor::new(
                "control",
                MAX_PTY_SESSIONS,
                CONTROL_QUEUE_CAPACITY,
                CONTROL_IDLE,
            ),
            ack: ack_executor(),
            host: host::client::HostClient::with_shared_state(
                config,
                orchestration.clone(),
                agent_meta.clone(),
            ),
            remote_sessions: Arc::default(),
            leave_running: Arc::new(AtomicBool::new(true)),
            agent_meta,
            orchestration,
            session_ledger: Arc::new(session_ledger::SessionLedger::in_memory()),
            #[cfg(test)]
            test_engine: Engine::default(),
            #[cfg(test)]
            _unit_host_dir: None,
        }
    }

    fn with_unavailable_host(reason: String) -> Self {
        let orchestration: Arc<orchestrate::OrchestrationRegistry> = Arc::default();
        let agent_meta: Arc<Mutex<HashMap<String, AgentSessionMeta>>> = Arc::default();
        Self {
            limit: Arc::new(AtomicUsize::new(DEFAULT_PTY_SESSIONS)),
            output_stall_ms: Arc::new(AtomicU64::new(DEFAULT_OUTPUT_STALL.as_millis() as u64)),
            incidents: Arc::default(),
            control: Executor::new(
                "control",
                MAX_PTY_SESSIONS,
                CONTROL_QUEUE_CAPACITY,
                CONTROL_IDLE,
            ),
            ack: ack_executor(),
            host: host::client::HostClient::unavailable(
                reason,
                orchestration.clone(),
                agent_meta.clone(),
            ),
            remote_sessions: Arc::default(),
            leave_running: Arc::new(AtomicBool::new(false)),
            agent_meta,
            orchestration,
            session_ledger: Arc::new(session_ledger::SessionLedger::in_memory()),
            #[cfg(test)]
            test_engine: Engine::default(),
            #[cfg(test)]
            _unit_host_dir: None,
        }
    }

    /// Option A orchestration registry shared across hosted PTYs.
    pub fn orchestration(&self) -> &Arc<orchestrate::OrchestrationRegistry> {
        &self.orchestration
    }

    /// Registers a remote `waylode-ptyd` handle under `local_id`.
    pub(crate) fn register_remote_session(
        &self,
        local_id: String,
        handle: Arc<dyn RemoteTerminalHandle>,
    ) {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(local_id, handle);
    }

    /// Removes a remote `waylode-ptyd` handle for `local_id`, returning it if present.
    pub(crate) fn unregister_remote_session(
        &self,
        local_id: &str,
    ) -> Option<Arc<dyn RemoteTerminalHandle>> {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(local_id)
    }

    /// Looks up a remote `waylode-ptyd` handle for `local_id`.
    pub(crate) fn remote_session(&self, local_id: &str) -> Option<Arc<dyn RemoteTerminalHandle>> {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(local_id)
            .cloned()
    }

    /// The app's registry: unconditionally backed by the terminal host on Unix
    /// (failing closed if the host directory is unavailable).
    pub fn from_settings() -> Self {
        let mut sessions = match host::client::HostConfig::for_app() {
            Ok(config) => Self::with_host(config),
            Err(error) => {
                log::error!(target: "terminal", "the terminal host has no directory; terminal launches are unavailable: {error}");
                Self::with_unavailable_host(format!("The terminal host has no directory: {error}"))
            }
        };
        sessions.session_ledger = Arc::new(session_ledger::SessionLedger::for_app());
        sessions
    }

    /// The terminal host's pid while connected. For tests that measure what
    /// the process holding the PTYs gives back.
    #[doc(hidden)]
    pub fn host_pid(&self) -> Option<u32> {
        self.host.host_pid()
    }

    /// The egress and signing logs of the sessions the terminal host holds.
    pub(crate) fn hosted_isolation_audit(
        &self,
        limit: usize,
    ) -> Result<crate::isolation::effective::IsolationAudit, String> {
        self.host.isolation_audit(limit)
    }

    /// Which backend holds the PTYs: `"host"` on Unix.
    pub fn backend(&self) -> &'static str {
        "host"
    }

    /// Where session events go in the app (Tauri events, incidents), for the
    /// sessions it did not start itself: those a host kept from an earlier
    /// app. Called once at startup.
    #[cfg(feature = "gui")]
    pub fn bind_app<R: tauri::Runtime>(&self, app: &AppHandle<R>) {
        self.host.set_events(Arc::new(AppEvents::new(
            app,
            self.incidents.clone(),
            self.session_ledger.clone(),
        )));
        self.bind_orchestration_events(app);
    }

    /// How a task run whose terminal outlived the app that launched it is
    /// observed when it ends. Only a host has such runs.
    pub(crate) fn set_adopter(&self, adopter: host::client::Adopter) {
        self.host.set_adopter(adopter);
    }

    /// Connects to the host, adopting what it holds and recording what ended
    /// while no app was there.
    pub fn connect_host(&self) -> Result<(), String> {
        self.host.connect()?;
        self.host.set_limit(self.session_limit());
        Ok(())
    }

    /// What is wrong with the terminal host, if anything (version skew, a host
    /// that would not start).
    pub fn host_trouble(&self) -> Vec<String> {
        self.host.trouble()
    }

    /// Hosts of an earlier protocol that still run sessions, asked again now
    /// (`HostClient::legacy_rescan`): each with its sessions, or why they
    /// could not be listed. Their ids are their own host's, never this one's.
    pub fn legacy_hosts(&self) -> Vec<LegacyHostReport> {
        self.host.legacy_rescan()
    }

    /// Stops `session` on the earlier host of `protocol`. It never touches this
    /// host's sessions, the ledger or the by-id marks: ids repeat across hosts.
    /// The stop is recorded in the lifecycle log, which the host's own close
    /// would have been.
    pub fn legacy_kill(&self, protocol: u32, session: &str) -> Result<(), String> {
        let result = self.host.legacy_kill(protocol, session);
        self.session_ledger().record_lifecycle(
            "legacy_kill",
            serde_json::json!({
                "protocol": protocol,
                "session_id": session,
                "origin": KillOrigin::SessionsListStop.as_str(),
                "ok": result.is_ok(),
                "error": result.as_ref().err().map(ToString::to_string),
            }),
        );
        result.map_err(|error| error.to_string())
    }

    /// The newest `max_bytes` of `session`'s saved output on the earlier host
    /// of `protocol`, read-only.
    pub fn legacy_transcript(
        &self,
        protocol: u32,
        session: &str,
        max_bytes: usize,
        redact: bool,
    ) -> Result<TranscriptRead, String> {
        self.host
            .legacy_transcript(protocol, session, max_bytes, redact)
            .map_err(|error| error.to_string())
    }

    /// Whether this app's exit leaves the host's sessions running.
    pub fn leaves_sessions_running(&self) -> bool {
        self.leave_running.load(Ordering::Acquire)
    }

    /// The quit's choice: leave the host's sessions running, or stop them.
    pub fn set_leave_running(&self, leave: bool) {
        self.leave_running.store(leave, Ordering::Release);
    }

    /// Lets the host go without stopping anything: every view detaches and
    /// every session keeps running for the next app.
    pub fn disconnect_host(&self) {
        self.host.disconnect();
    }

    /// Threads alive on the open sessions' input and geometry lanes. A
    /// process-wide thread count cannot tell these apart from tokio's pool,
    /// which grows and shrinks on its own; tests that need to see lanes
    /// retire ask this.
    #[doc(hidden)]
    pub fn lane_threads(&self) -> usize {
        self.host.lane_threads()
    }

    /// Recorded mass-death incidents, newest first and bounded.
    pub fn incidents(&self) -> Vec<incident::TerminalIncidentPayload> {
        self.incidents.recent()
    }

    /// How many sessions may be open at once right now.
    pub fn session_limit(&self) -> usize {
        self.limit.load(Ordering::Acquire)
    }

    /// Applies the stored limit (`tool_config::AgentDefaults::max_terminal_sessions`)
    /// to this registry: the one path from the setting to the sessions, taken
    /// at startup and after every save. A file that cannot be read means the
    /// default. Returns the limit now in force.
    pub fn apply_stored_limit(&self) -> usize {
        self.set_session_limit(crate::tool_config::agent_defaults().terminal_sessions() as usize);
        self.session_limit()
    }

    /// Sets the limit for the next session, clamped to `1..=MAX_PTY_SESSIONS`.
    /// Sessions already open past a lowered limit keep running; new ones wait
    /// until enough close.
    pub fn set_session_limit(&self, limit: usize) {
        self.limit
            .store(limit.clamp(1, MAX_PTY_SESSIONS), Ordering::Release);
        self.host.set_limit(self.session_limit());
    }

    /// Sets how long a reader waits for a view before shedding, clamped to
    /// 10 ms..=5 min. For tests that cannot wait the default.
    #[doc(hidden)]
    pub fn set_output_stall_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(10, 300_000) as u64;
        self.output_stall_ms.store(ms, Ordering::Release);
        self.host.set_stall(Duration::from_millis(ms));
    }

    /// Records the authoritative conversation id and optional artifact directory
    /// reported by an agent `SessionStart` hook running inside `session_id`, and
    /// mirrors it to `gitpulse-ptyd` so restarts adopt it intact.
    pub fn record_agent_meta(&self, session_id: &str, meta: AgentSessionMeta) {
        self.record_agent_meta_local(session_id, meta.clone());
        self.host.set_agent_meta(session_id, meta);
    }

    /// Records `meta` in this process's `agent_meta` map and binds the native
    /// conversation id in the session ledger, without forwarding to
    /// `gitpulse-ptyd` (used both locally and inside `gitpulse-ptyd` itself).
    pub(crate) fn record_agent_meta_local(&self, session_id: &str, meta: AgentSessionMeta) {
        let _ = self
            .session_ledger
            .bind_native_id(session_id, &meta.agent, &meta.conversation_id);
        self.orchestration.note_agent_meta(session_id, &meta);
        let mut map = self
            .agent_meta
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= MAX_PTY_SESSIONS * 2 && !map.contains_key(session_id) {
            if let Some(stale) = map.keys().next().cloned() {
                map.remove(&stale);
            }
        }
        map.insert(session_id.to_owned(), meta);
    }

    /// Reads the recorded agent metadata for `session_id`, if any.
    pub fn agent_meta_for(&self, session_id: &str) -> Option<AgentSessionMeta> {
        self.agent_meta
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }
}

#[cfg(not(unix))]
impl TerminalSessions {
    /// Option A orchestration registry.
    pub fn orchestration(&self) -> &Arc<orchestrate::OrchestrationRegistry> {
        &self.orchestration
    }

    /// Registers a remote `waylode-ptyd` handle under `local_id`.
    pub(crate) fn register_remote_session(
        &self,
        local_id: String,
        handle: Arc<dyn RemoteTerminalHandle>,
    ) {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(local_id, handle);
    }

    /// Removes a remote `waylode-ptyd` handle for `local_id`, returning it if present.
    pub(crate) fn unregister_remote_session(
        &self,
        local_id: &str,
    ) -> Option<Arc<dyn RemoteTerminalHandle>> {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(local_id)
    }

    /// Looks up a remote `waylode-ptyd` handle for `local_id`.
    pub(crate) fn remote_session(&self, local_id: &str) -> Option<Arc<dyn RemoteTerminalHandle>> {
        self.remote_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(local_id)
            .cloned()
    }

    pub fn from_settings() -> Self {
        Self::default()
    }

    #[doc(hidden)]
    pub fn host_pid(&self) -> Option<u32> {
        None
    }

    pub fn backend(&self) -> &'static str {
        "in-process"
    }

    #[cfg(feature = "gui")]
    pub fn bind_app<R: tauri::Runtime>(&self, app: &AppHandle<R>) {
        self.bind_orchestration_events(app);
    }

    pub fn connect_host(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn host_trouble(&self) -> Vec<String> {
        Vec::new()
    }

    /// No terminal host here, so no earlier one to list.
    pub fn legacy_hosts(&self) -> Vec<LegacyHostReport> {
        Vec::new()
    }

    pub fn legacy_kill(&self, _protocol: u32, _session: &str) -> Result<(), String> {
        Err("There is no earlier terminal host on this platform.".into())
    }

    pub fn legacy_transcript(
        &self,
        _protocol: u32,
        _session: &str,
        _max_bytes: usize,
        _redact: bool,
    ) -> Result<TranscriptRead, String> {
        Err("There is no earlier terminal host on this platform.".into())
    }

    pub fn leaves_sessions_running(&self) -> bool {
        false
    }

    pub fn set_leave_running(&self, _leave: bool) {}

    pub fn disconnect_host(&self) {}

    pub(in crate::terminal) fn input_lane(&self, session_id: &str) -> Result<Executor, String> {
        self.engine.input_lane(session_id)
    }

    pub(in crate::terminal) fn geometry_lane(&self, session_id: &str) -> Result<Executor, String> {
        self.engine.geometry_lane(session_id)
    }

    #[doc(hidden)]
    pub fn lane_threads(&self) -> usize {
        self.engine.lane_threads()
    }

    pub fn incidents(&self) -> Vec<incident::TerminalIncidentPayload> {
        self.incidents.recent()
    }

    pub fn session_limit(&self) -> usize {
        self.engine.session_limit()
    }

    pub fn apply_stored_limit(&self) -> usize {
        self.set_session_limit(crate::tool_config::agent_defaults().terminal_sessions() as usize);
        self.session_limit()
    }

    pub fn set_session_limit(&self, limit: usize) {
        self.engine.set_session_limit(limit);
    }

    #[doc(hidden)]
    pub fn set_output_stall_timeout(&self, timeout: Duration) {
        self.engine.set_output_stall_timeout(timeout);
    }

    pub fn record_agent_meta(&self, session_id: &str, meta: AgentSessionMeta) {
        self.engine.record_agent_meta_local(session_id, meta);
    }

    pub fn agent_meta_for(&self, session_id: &str) -> Option<AgentSessionMeta> {
        self.engine.agent_meta_for(session_id)
    }
}

#[cfg(unix)]
pub(in crate::terminal) fn engine_session_telemetry(
    engine: &Engine,
    session_id: &str,
) -> Option<SessionTelemetry> {
    engine.lock_sessions().get(session_id).map(|entry| {
        let mut snapshot = entry
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        snapshot.output_messages = entry.output_messages.snapshot();
        snapshot
    })
}

#[cfg(unix)]
pub(in crate::terminal) fn engine_hosted_session_snapshot(
    engine: &Engine,
) -> Vec<HostedSessionMeta> {
    let entries: Vec<HostedSessionMeta> = {
        let guard = engine.lock_sessions();
        guard
            .values()
            .filter(|entry| !entry.dead.load(Ordering::Acquire))
            .map(|entry| {
                let id = entry.spawned.id.clone();
                let launcher = launcher_kind(&entry.spawned.shell)
                    .unwrap_or("shell")
                    .to_owned();
                let telemetry = entry
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                HostedSessionMeta {
                    session_id: id.clone(),
                    repo: entry.repo.to_string_lossy().into_owned(),
                    cwd: entry.spawned.cwd.clone(),
                    rows: entry.rows.load(Ordering::Acquire),
                    cols: entry.cols.load(Ordering::Acquire),
                    launcher,
                    token_hash_hex: entry.token_hash_hex.clone(),
                    parent_session_id: entry.parent_session_id.clone(),
                    child_launcher: entry.child_launcher.clone(),
                    child_title: entry.child_title.clone(),
                    agent_meta: engine.agent_meta_for(&id),
                    isolation_posture: entry.isolation_posture,
                    telemetry,
                }
            })
            .collect()
    };
    let mut sorted = entries;
    sorted.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    sorted
}

fn validate_hint_artifact_dir(hint: &str) -> Result<std::path::PathBuf, String> {
    if hint.is_empty() || hint.len() > 4096 || hint.contains('\0') {
        return Err("Invalid agent artifact directory hint.".into());
    }
    let hint_path = std::path::Path::new(hint);
    if !hint_path.is_absolute()
        || hint_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("Agent artifact directory hint must be a normalized absolute path.".into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "Cannot validate agent artifact directory without HOME.".to_owned())?;
    let gemini_root = home.join(".gemini");
    let rel = hint_path
        .strip_prefix(&gemini_root)
        .map_err(|_| "Agent artifact directory hint is outside ~/.gemini.".to_owned())?;
    let segments: Vec<&str> = rel
        .components()
        .map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "Agent artifact directory hint is not valid UTF-8.".to_owned())?;
    if segments.len() != 3
        || !matches!(
            segments[0],
            "antigravity" | "antigravity-cli" | "antigravity-ide"
        )
        || segments[1] != "brain"
        || segments[2].is_empty()
        || segments[2].len() > 128
        || !segments[2]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(
            "Agent artifact directory hint must match ~/.gemini/antigravity*/brain/<conversation-id>."
                .into(),
        );
    }
    let mut cursor = gemini_root;
    for part in [""].into_iter().chain(segments.iter().copied()) {
        if !part.is_empty() {
            cursor.push(part);
        }
        let meta = std::fs::symlink_metadata(&cursor)
            .map_err(|e| format!("Could not inspect agent artifact directory: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(
                "Agent artifact directory path contains a symlink or non-directory.".into(),
            );
        }
    }
    Ok(cursor)
}

/// Reads the highest-priority Markdown plan or artifact from the artifact
/// directory reported by `session_id`'s agent (`implementation_plan.md` /
/// `*plan*.md` first, then other Markdown artifacts, then `task.md`).
/// Falls back to `hint_artifact_dir` only when it strictly resolves under
/// `~/.gemini/{antigravity,antigravity-cli,antigravity-ide}/brain/<id>`.
pub fn read_agent_artifact(
    state: &TerminalSessions,
    session_id: &str,
    hint_artifact_dir: Option<&str>,
) -> Result<AgentArtifactRead, String> {
    const MAX_ARTIFACT_BYTES: u64 = 512 * 1024;
    const MAX_SCAN_ENTRIES: usize = 256;

    let recorded_meta = state.agent_meta_for(session_id);
    let recorded_dir = recorded_meta
        .as_ref()
        .and_then(|m| m.artifact_dir.as_deref())
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let dir_buf = if let Some(dir_str) = recorded_dir {
        let dir = std::path::PathBuf::from(dir_str);
        if !dir.is_absolute() {
            return Err("Agent artifact directory path must be absolute.".into());
        }
        let dir_meta = std::fs::symlink_metadata(&dir)
            .map_err(|e| format!("Could not inspect agent artifact directory: {e}"))?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err("Agent artifact directory is not a regular directory.".into());
        }
        dir
    } else if let Some(hint) = hint_artifact_dir.map(str::trim).filter(|d| !d.is_empty()) {
        validate_hint_artifact_dir(hint)?
    } else if recorded_meta.is_some() {
        return Err("This agent session did not advertise an artifact directory.".into());
    } else {
        return Err("No agent artifact metadata recorded for this terminal session.".into());
    };
    let dir = dir_buf.as_path();

    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("Could not read agent artifact directory: {e}"))?;
    let mut best: Option<(u8, std::time::SystemTime, std::path::PathBuf, String)> = None;
    for entry in entries.take(MAX_SCAN_ENTRIES) {
        let Ok(entry) = entry else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let lower = file_name.to_ascii_lowercase();
        if !lower.ends_with(".md") {
            continue;
        }
        let Ok(file_meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if file_meta.file_type().is_symlink()
            || !file_meta.is_file()
            || file_meta.len() > MAX_ARTIFACT_BYTES
        {
            continue;
        }
        let tier = if lower.contains("plan") {
            0u8
        } else if lower == "task.md" {
            2u8
        } else {
            1u8
        };
        let mtime = file_meta
            .modified()
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let replace = match &best {
            None => true,
            Some((best_tier, best_mtime, _, _)) => {
                tier < *best_tier || (tier == *best_tier && mtime > *best_mtime)
            }
        };
        if replace {
            best = Some((tier, mtime, entry.path(), file_name));
        }
    }

    let (_, _, chosen_path, title) = best.ok_or_else(|| {
        "No Markdown plan or artifact exists in the agent's artifact directory yet.".to_owned()
    })?;
    let check_meta = std::fs::symlink_metadata(&chosen_path)
        .map_err(|e| format!("Could not verify artifact file: {e}"))?;
    if check_meta.file_type().is_symlink() || !check_meta.is_file() {
        return Err("Selected artifact is not a regular file.".into());
    }
    let file = std::fs::File::open(&chosen_path)
        .map_err(|e| format!("Could not open artifact '{title}': {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_ARTIFACT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read artifact '{title}': {e}"))?;
    if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "Artifact '{title}' exceeds the 512 KiB viewer ceiling."
        ));
    }
    let content = String::from_utf8(bytes)
        .map_err(|e| format!("Artifact '{title}' is not UTF-8 Markdown: {e}"))?;

    let repo_relative_path = list_sessions(state)
        .ok()
        .and_then(|listed| listed.into_iter().find(|s| s.id == session_id))
        .and_then(|session| {
            let repo_canon = std::path::Path::new(&session.repo).canonicalize().ok()?;
            let file_canon = chosen_path.canonicalize().ok()?;
            let rel = file_canon.strip_prefix(&repo_canon).ok()?;
            rel.to_str().map(|s| s.replace('\\', "/"))
        });

    Ok(AgentArtifactRead {
        title,
        absolute_path: chosen_path.to_string_lossy().into_owned(),
        repo_relative_path,
        content,
    })
}

/// Removes a session from the map when its reader thread ends, however it
/// ends. The normal tail removes the entry itself, before it announces the
/// exit; this is the road for every other way out, so an entry never outlives
/// the only thread that could ever finish it.
struct SessionSlot {
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
    id: String,
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Logged once per process when `waylode-rustc` is not installed so missing
/// compiler-cache binaries never spam logs or block agent shell launch.
static MISSING_WAYLODE_RUSTC_LOGGED: AtomicBool = AtomicBool::new(false);

/// Finds `exe_name` beside `start`, or in the profile directory a cargo test
/// or bench binary lives under (`target/<profile>/deps/` or
/// `target/<profile>/build/<pkg>/<hash>/out/`). Mirrors
/// `waylode-worktree/src/build_cache.rs::find_uplifted_bin`.
fn find_uplifted_waylode_rustc(
    start: &std::path::Path,
    exe_name: &str,
) -> Option<std::path::PathBuf> {
    let direct = start.join(exe_name);
    if direct.is_file() {
        return Some(direct);
    }
    let parent = start.parent()?;
    let in_parent = parent.join(exe_name);
    if in_parent.is_file() {
        return Some(in_parent);
    }
    if start.file_name().and_then(|n| n.to_str()) == Some("out") {
        if let Some(profile) = start.ancestors().nth(4).filter(|_| {
            start.ancestors().nth(3).and_then(|p| p.file_name()) == Some("build".as_ref())
        }) {
            let in_profile = profile.join(exe_name);
            if in_profile.is_file() {
                return Some(in_profile);
            }
        }
    }
    None
}

/// Locates the `waylode-rustc` this build ships: beside the running executable
/// (inside `Waylode.app`, the install folder or the package's `bin`), or the file
/// `WAYLODE_RUSTC_BIN` / `GITPULSE_RUSTC_BIN` names. `PATH` is not searched: the
/// wrapper is the shipped one.
pub(crate) fn resolve_waylode_rustc_bin() -> Option<std::path::PathBuf> {
    if let Some(explicit) = crate::env_compat::var_compat("WAYLODE_RUSTC_BIN", "GITPULSE_RUSTC_BIN")
    {
        let p = std::path::PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let exe_names: &[&str] = if cfg!(windows) {
        &["waylode-rustc.exe", "gitpulse-rustc.exe"]
    } else {
        &["waylode-rustc", "gitpulse-rustc"]
    };
    let cur_exe = std::env::current_exe().ok()?;
    let dir = cur_exe.parent()?;
    exe_names
        .iter()
        .find_map(|exe_name| find_uplifted_waylode_rustc(dir, exe_name))
}

/// True when `bundled` lives somewhere that goes away while terminals stay open:
/// an AppImage's mount, or macOS's translocated copy of a quarantined app.
fn in_a_passing_location(bundled: &std::path::Path, appimage: bool) -> bool {
    let text = bundled.to_string_lossy();
    (appimage && text.contains("/.mount_")) || text.contains("/AppTranslocation/")
}

/// Keeps a copy of `bundled` under `state_dir`, rewritten only when the bytes
/// differ and always by rename, so a running build never sees a partial file.
fn stable_wrapper_copy(
    bundled: &std::path::Path,
    state_dir: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    let dir = state_dir.join("bin");
    std::fs::create_dir_all(&dir)?;
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let dst = dir.join(format!("waylode-rustc-{}{ext}", env!("CARGO_PKG_VERSION")));
    let bytes = std::fs::read(bundled)?;
    if std::fs::read(&dst).is_ok_and(|have| have == bytes) {
        return Ok(dst);
    }
    let tmp = dir.join(format!(".waylode-rustc-{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))?;
    }
    if let Err(error) = std::fs::rename(&tmp, &dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(dst)
}

/// The path to hand a terminal: one that still exists after the app has quit.
fn wrapper_for_terminals() -> Option<std::path::PathBuf> {
    let bundled = resolve_waylode_rustc_bin()?;
    if !in_a_passing_location(&bundled, std::env::var_os("APPIMAGE").is_some()) {
        return Some(bundled);
    }
    let state = crate::path_layout::state_dir()?;
    match stable_wrapper_copy(&bundled, &state) {
        Ok(copy) => Some(copy),
        Err(error) => {
            log::warn!(target: "terminal", "compiler cache left off: {error}");
            None
        }
    }
}

/// Reports whether agent terminals get the compiler cache on this host, for
/// diagnostics (`StorageHygieneSummary` and `CacheReport`).
pub(crate) fn cache_wiring_status() -> &'static str {
    if crate::tool_config::compiler_cache_enabled() && resolve_waylode_rustc_bin().is_some() {
        "active"
    } else {
        "unavailable"
    }
}

/// Whether the person already chose a compiler wrapper for builds in `cwd`, by
/// environment or in a cargo configuration file. Their choice stays.
///
/// A file that cannot be read or parsed, or that includes another, counts as a
/// choice.
fn persons_own_wrapper(
    env_lookup: impl Fn(&str) -> Option<String>,
    cwd: &std::path::Path,
    cargo_home: Option<&std::path::Path>,
) -> bool {
    // Present but empty is cargo's way of saying "no wrapper".
    if ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"]
        .iter()
        .any(|key| env_lookup(key).is_some())
    {
        return true;
    }
    let project = cwd.ancestors().map(|dir| dir.join(".cargo"));
    project
        .chain(cargo_home.map(std::path::Path::to_path_buf))
        .flat_map(|dir| [dir.join("config.toml"), dir.join("config")])
        .any(|file| {
            let text = match std::fs::read_to_string(&file) {
                Ok(text) => text,
                Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
            };
            let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
                return true;
            };
            doc.get("include").is_some()
                || doc
                    .get("build")
                    .and_then(|build| build.as_table_like())
                    .is_some_and(|build| build.contains_key("rustc-wrapper"))
        })
}

/// What an agent terminal gets so that its cargo builds use the cache.
///
/// `CARGO_INCREMENTAL` is left alone: the wrapper passes incremental units
/// through, so a person's own crates keep their edit loop and dependencies are
/// what is shared. `WAYLODE_WORKTREE_ROOT` is left unset so that the wrapper
/// asks git where it is: an agent moves between worktrees in one terminal.
///
/// The settings file and the cache folder are the app's, by path: a terminal that
/// sets its own `WAYLODE_HOME` (a test run) still reads the person's switch and
/// fills the one cache Storage lists. A cache folder the person named stays.
fn terminal_compiler_cache_env(
    wrapper: &std::path::Path,
    settings: &std::path::Path,
    cache_dir: Option<&std::path::Path>,
) -> Vec<(&'static str, String)> {
    let text = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let mut env = vec![
        ("RUSTC_WRAPPER", text(wrapper)),
        // Tells the wrapper to honour the Settings switch, so turning it off
        // reaches terminals that are already open.
        (crate::build_cache::ENV_HONOR_SWITCH, text(settings)),
    ];
    if let Some(dir) = cache_dir {
        env.push((crate::build_cache::ENV_BUILD_CACHE_DIR, text(dir)));
    }
    env
}

/// Computes the shared build-cache environment variables to inject into an
/// agent PTY shell or non-PTY worktree command, preserving any explicit
/// overrides already present in `env_lookup`.
///
/// - Injects `RUSTC_WRAPPER`, `WAYLODE_BUILD_CACHE_DIR`,
///   `WAYLODE_WORKTREE_ROOT`, and `CARGO_INCREMENTAL=0` when `waylode_rustc`
///   is available and the user has not set explicit overrides.
/// - Injects `PNPM_STORE_DIR` and `UV_CACHE_DIR` when resolved and not
///   already overridden by the user.
pub fn agent_build_cache_env<'a>(
    env_lookup: impl Fn(&str) -> Option<String>,
    repo_root: &std::path::Path,
    waylode_rustc: Option<&std::path::Path>,
    build_cache_dir: Option<&std::path::Path>,
    pnpm_store_dir: Option<&std::path::Path>,
    uv_cache_dir: Option<&std::path::Path>,
) -> Vec<(&'a str, String)> {
    let is_set = |key: &str| {
        env_lookup(key)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    };
    let mut pairs: Vec<(&'a str, String)> = Vec::new();

    if let Some(wrapper) = waylode_rustc {
        if !is_set("RUSTC_WRAPPER") {
            pairs.push(("RUSTC_WRAPPER", wrapper.to_string_lossy().into_owned()));
            if !is_set("CARGO_INCREMENTAL") {
                pairs.push(("CARGO_INCREMENTAL", "0".to_owned()));
            }
        }
        if !is_set("WAYLODE_BUILD_CACHE_DIR") && !is_set("GITPULSE_BUILD_CACHE_DIR") {
            if let Some(cache_dir) = build_cache_dir {
                pairs.push((
                    "WAYLODE_BUILD_CACHE_DIR",
                    cache_dir.to_string_lossy().into_owned(),
                ));
            }
        }
        if !is_set("WAYLODE_WORKTREE_ROOT") && !is_set("GITPULSE_WORKTREE_ROOT") {
            pairs.push((
                "WAYLODE_WORKTREE_ROOT",
                repo_root.to_string_lossy().into_owned(),
            ));
        }
    }

    if !is_set("PNPM_STORE_DIR") {
        if let Some(dir) = pnpm_store_dir {
            pairs.push(("PNPM_STORE_DIR", dir.to_string_lossy().into_owned()));
        }
    }
    if !is_set("UV_CACHE_DIR") {
        if let Some(dir) = uv_cache_dir {
            pairs.push(("UV_CACHE_DIR", dir.to_string_lossy().into_owned()));
        }
    }

    pairs
}

/// The package-cache environment (pnpm, uv) for a command Waylode runs itself in
/// `worktree_root`, using `env_lookup` to keep explicit host or caller values.
///
/// No compiler wrapper: that is for agent terminals
/// ([`inject_agent_build_cache_env`]). Local CI and MCP worktree commands build
/// as they would outside Waylode.
pub fn resolve_shared_build_cache_env_with(
    worktree_root: &std::path::Path,
    env_lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let pnpm_store_dir = crate::storage::hygiene::resolve_shared_tool_cache_dir("pnpm");
    let uv_cache_dir = crate::storage::hygiene::resolve_shared_tool_cache_dir("uv");
    agent_build_cache_env(
        env_lookup,
        worktree_root,
        None,
        None,
        pnpm_store_dir.as_deref(),
        uv_cache_dir.as_deref(),
    )
}

/// [`resolve_shared_build_cache_env_with`] against this process's environment.
pub fn resolve_shared_build_cache_env(
    worktree_root: &std::path::Path,
) -> Vec<(&'static str, String)> {
    resolve_shared_build_cache_env_with(worktree_root, |key| std::env::var(key).ok())
}

/// Applies the shared package caches and, when `compiler_cache` is true and the
/// switch in Settings is on, the compiler cache to an agent PTY command. Nothing
/// the caller or the host already set is replaced.
fn inject_agent_build_cache_env(
    cmd: &mut CommandBuilder,
    repo: &std::path::Path,
    compiler_cache: bool,
) {
    let lookup = |cmd: &CommandBuilder, key: &str| {
        cmd.get_env(key)
            .map(|v| v.to_string_lossy().into_owned())
            .or_else(|| std::env::var(key).ok())
    };
    let mut pairs = resolve_shared_build_cache_env_with(repo, |key| lookup(cmd, key));
    if compiler_cache && crate::tool_config::compiler_cache_enabled() {
        let cargo_home = lookup(cmd, "CARGO_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let home = lookup(cmd, "HOME").or_else(|| lookup(cmd, "USERPROFILE"))?;
                Some(std::path::Path::new(&home).join(".cargo"))
            });
        let theirs = persons_own_wrapper(|key| lookup(cmd, key), repo, cargo_home.as_deref());
        if !theirs {
            if let (Some(wrapper), Ok(settings)) =
                (wrapper_for_terminals(), crate::tool_config::config_path())
            {
                let named = lookup(cmd, crate::build_cache::ENV_BUILD_CACHE_DIR).is_some()
                    || lookup(cmd, crate::build_cache::LEGACY_ENV_BUILD_CACHE_DIR).is_some();
                let cache_dir = (!named)
                    .then(|| crate::build_cache::default_build_cache_dir().ok())
                    .flatten();
                pairs.extend(terminal_compiler_cache_env(
                    &wrapper,
                    &settings,
                    cache_dir.as_deref(),
                ));
            } else if !MISSING_WAYLODE_RUSTC_LOGGED.swap(true, Ordering::Relaxed) {
                log::info!(
                    target: "terminal",
                    "waylode-rustc is not beside this executable; agent builds run without the compiler cache"
                );
            }
        }
    }
    for (name, value) in pairs {
        cmd.env(name, value);
    }
}

struct SessionReservation {
    active_sessions: Arc<AtomicUsize>,
}

impl Drop for SessionReservation {
    fn drop(&mut self) {
        self.active_sessions.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(in crate::terminal) fn reserve_session(state: &Engine) -> Result<SessionReservation, String> {
    state
        .active_sessions
        .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < state.session_limit()).then_some(current + 1)
        })
        .map_err(|_| {
            format!(
                "Terminal session limit reached ({}). Close a session, or raise \"Terminal sessions open at once\" in Settings → Agents (up to {MAX_PTY_SESSIONS}).",
                state.session_limit()
            )
        })?;
    Ok(SessionReservation {
        active_sessions: state.active_sessions.clone(),
    })
}

pub(crate) fn bounded_pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows: rows.clamp(1, MAX_PTY_ROWS),
        cols: cols.clamp(1, MAX_PTY_COLS),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[cfg(all(test, unix))]
thread_local! {
    /// The default shell, and the home of the agent shells, that this thread's
    /// calls start. Not the process environment: every test that starts a shell
    /// at the same time would run this one's start-up file.
    static START_UP_AS: std::cell::RefCell<Option<(String, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// Determines the default shell for interactive sessions.
fn default_shell() -> String {
    #[cfg(all(test, unix))]
    if let Some((shell, _)) = START_UP_AS.with_borrow(Clone::clone) {
        return shell;
    }
    let (key, fallback) = if cfg!(windows) {
        ("COMSPEC", "powershell.exe")
    } else if cfg!(target_os = "macos") {
        ("SHELL", "/bin/zsh")
    } else {
        ("SHELL", "/bin/sh")
    };
    std::env::var(key)
        .ok()
        .filter(|shell| !shell.trim().is_empty())
        .unwrap_or_else(|| fallback.into())
}

/// The login flag `shell` must be started with, or `None` to start it plain.
///
/// A GUI-launched macOS app inherits launchd's environment, not the user's, so
/// none of the shell's startup files have run and `PATH` is the bare
/// `/usr/bin:/bin:/usr/sbin:/sbin`. zsh reads `~/.zprofile` — where Homebrew's
/// `brew shellenv` and the user's `export PATH=…` lines conventionally live —
/// only for a LOGIN shell, so a plain interactive spawn produced a shell whose
/// own `~/.zshrc` died on the first line that called an installed tool.
/// Terminal.app, iTerm2 and VS Code all default to a login shell for exactly
/// this reason. Interactivity needs no flag: both families read it off the tty,
/// which a PTY session always has.
fn login_flag(shell: &str) -> Option<&'static str> {
    if cfg!(windows) {
        return None;
    }
    let name = std::path::Path::new(shell).file_name()?.to_str()?;
    crate::engine::process::LOGIN_FLAG_SHELLS
        .contains(&name)
        .then_some("-l")
}

/// Terminal-identity variables the child needs that a GUI launch does not set.
///
/// Returns only what must be ADDED: an inherited value always wins, because a
/// build started from a real terminal — or a deliberate override from the
/// caller — knows more about the user's environment than a default does.
///
/// `TERM` is the one that breaks visibly. `CommandBuilder` copies the parent
/// environment verbatim (plus a `SHELL` backfill) and never sets `TERM`, and a
/// macOS `.app` launched from Finder or the Dock has none — so the shell
/// believes it has no terminal at all. `clear` fails with "TERM environment
/// variable not set" and every full-screen program (an agent CLI, `less`,
/// `vim`, anything ncurses) degrades or refuses to start. The value names what
/// the frontend actually implements: xterm.js is an xterm-256color emulator,
/// with 24-bit colour, which is what `COLORTERM` advertises.
///
/// `inject_locale` is a UTF-8 floor, not a language choice, and callers pass it
/// only on macOS. With no locale at all a child runs in the C locale, where
/// every non-ASCII byte in a path, branch name or commit message renders as
/// mojibake; `en_US.UTF-8` is guaranteed present there, whereas on Linux an
/// ungenerated locale would make things worse than the C locale it replaced.
fn missing_terminal_env(
    lookup: impl Fn(&str) -> Option<String>,
    inject_locale: bool,
) -> Vec<(&'static str, &'static str)> {
    let is_set = |name: &str| lookup(name).is_some_and(|value| !value.trim().is_empty());
    let mut env = Vec::new();
    if !is_set("TERM") {
        env.push(("TERM", "xterm-256color"));
    }
    if !is_set("COLORTERM") {
        env.push(("COLORTERM", "truecolor"));
    }
    if inject_locale && !is_set("LANG") && !is_set("LC_ALL") && !is_set("LC_CTYPE") {
        env.push(("LANG", "en_US.UTF-8"));
    }
    env
}

/// The environment view one PTY session is constructed against.
///
/// Production reads the process. Tests build a Finder/Dock-style minimal one,
/// so GUI-launch behaviour is exercised without mutating process state — the
/// same seam shape [`crate::analyzer::deps::ScanOptions`] uses, for the same
/// reason: the bugs this repairs only exist in an environment the test process
/// does not have.
struct PtyEnv {
    vars: HashMap<String, String>,
    /// True on the one platform where a missing locale is both real (launchd
    /// hands GUI apps none) and safely repairable (`en_US.UTF-8` always
    /// exists there).
    inject_locale: bool,
    /// Directory containing the running `gitpulse` / `gitpulse-ptyd` executable
    /// (and sibling helper binaries `gitpulse-hook`, `gitpulse-mcp`) so bare
    /// `gitpulse-hook` invocations inside any GitPulse PTY resolve even on
    /// Finder-launched macOS bundles.
    helper_bin_dir: Option<std::path::PathBuf>,
}

impl PtyEnv {
    fn from_process() -> Self {
        Self {
            vars: std::env::vars().collect(),
            inject_locale: cfg!(target_os = "macos"),
            helper_bin_dir: std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)),
        }
    }

    fn get(&self, name: &str) -> Option<String> {
        env_lookup(&self.vars, name, cfg!(windows)).cloned()
    }

    fn os(&self, name: &str) -> Option<std::ffi::OsString> {
        env_lookup(&self.vars, name, cfg!(windows)).map(std::ffi::OsString::from)
    }

    fn home(&self) -> Option<std::ffi::OsString> {
        self.os("HOME").or_else(|| self.os("USERPROFILE"))
    }
}

/// One variable of a captured environment. Windows names are
/// case-insensitive and its search path is spelled `Path`, so an exact
/// `PATH` lookup there found nothing: every session's PATH was rebuilt from
/// the fallback directories alone, without System32, and a bare `cmd.exe`
/// could not start (Windows CI, shard 3). An exact match still wins.
fn env_lookup<'a>(
    vars: &'a HashMap<String, String>,
    name: &str,
    fold_case: bool,
) -> Option<&'a String> {
    vars.get(name).or_else(|| {
        fold_case
            .then(|| {
                vars.iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value)
            })
            .flatten()
    })
}

/// The command one PTY session runs, plus the binary the requested name
/// actually resolved to.
struct PtyCommand {
    cmd: CommandBuilder,
    /// Absolute where resolution found it, the requested name where it did
    /// not — never a guess dressed up as a location.
    resolved: String,
    /// What the command starts: `resolved` where that is a path, and never a
    /// bare name. See [`program_to_start`].
    program: String,
    /// Why there is nothing to start, for a program that was looked for here.
    refusal: Option<String>,
}

/// Builds the command for one PTY session.
///
/// Split out of [`spawn_session`] because everything that was wrong here is
/// decided before any process exists: which binary a bare name resolves to,
/// whether the shell starts as a login shell, and which variables the child
/// inherits. A `CommandBuilder` is fully inspectable, so all three are
/// testable without a PTY, an `AppHandle`, or an agent CLI on the host.
fn build_pty_command(
    shell: &str,
    is_default_shell: bool,
    args: Option<&[String]>,
    env: Option<&HashMap<String, String>>,
    cwd: &std::path::Path,
    pty_env: &PtyEnv,
) -> PtyCommand {
    // PATH repair for GUI launches, through the same owner every other
    // subsystem resolves spawns with (`git_cli`, written because
    // Finder-launched builds reported installed tools as missing). Two
    // distinct needs: a bare agent-CLI name is one THIS process must resolve,
    // and the child's own lookups — a login shell's rc file calling `brew`, an
    // agent CLI shelling out to `node` — must see the same directories.
    let home = pty_env.home();
    let base_child_path = extended_child_path(pty_env.os("PATH").as_deref(), home.as_deref());
    let child_path = match (&pty_env.helper_bin_dir, base_child_path) {
        (Some(bin_dir), Some(existing)) => {
            let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(&existing).collect();
            if !entries.iter().any(|entry| entry == bin_dir) {
                entries.insert(0, bin_dir.clone());
            }
            std::env::join_paths(entries).ok().or(Some(existing))
        }
        (Some(bin_dir), None) => std::env::join_paths([bin_dir.as_path()]).ok(),
        (None, other) => other,
    };
    let program = program_to_start(shell, child_path.as_deref(), home.as_deref(), cwd);
    let refusal = not_startable(std::ffi::OsStr::new(&program));
    let resolved = if refusal.is_some() {
        shell.to_string()
    } else {
        program.clone()
    };

    let mut cmd = CommandBuilder::new(&program);
    // Only the user's own shell gets the login flag; an agent CLI handed `-l`
    // would fail to start.
    if is_default_shell {
        if let Some(flag) = login_flag(&resolved) {
            cmd.arg(flag);
        }
    }
    for arg in args.unwrap_or_default() {
        cmd.arg(arg);
    }
    // Order matters: defaults first, then PATH, then the caller's map, so an
    // explicit value from the IPC caller always wins over anything defaulted
    // here.
    for (key, value) in missing_terminal_env(|name| pty_env.get(name), pty_env.inject_locale) {
        cmd.env(key, value);
    }
    if let Some(ref path) = child_path {
        cmd.env("PATH", path);
    }
    // An agent, not a shell a person types into.
    let name = std::path::Path::new(shell).file_stem().unwrap_or_default();
    if cfg!(windows)
        && !is_default_shell
        && !is_interactive_shell_or_editor(&name.to_string_lossy())
    {
        cmd.env(crate::engine::process::NOT_IN_CURRENT_FOLDER, "1");
    }
    // Strip parent Claude Code recursion markers and any inherited session
    // capability token, session id, notify socket, or lease marker (both
    // `WAYLODE_*` and legacy `GITPULSE_*`) on every PTY session before caller
    // `env` overrides are applied, so a Waylode or waylode-ptyd started
    // inside an existing agent shell never leaks a parent token or triggers a
    // nested-session error.
    const SCRUB_ENV_KEYS: [&str; 21] = [
        crate::agent_env::CLAUDE_CODE,
        crate::agent_env::CLAUDE_CODE_ENTRYPOINT,
        orchestrate::SESSION_TOKEN_ENV,
        orchestrate::LEGACY_SESSION_TOKEN_ENV,
        orchestrate::ORCHESTRATE_CALLER_ENV,
        orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
        crate::alerts::bridge::SESSION_ENV,
        crate::alerts::bridge::LEGACY_SESSION_ENV,
        TERMINAL_SESSION_ENV,
        LEGACY_TERMINAL_SESSION_ENV,
        crate::alerts::bridge::SOCKET_ENV,
        crate::alerts::bridge::LEGACY_SOCKET_ENV,
        crate::hooks::lease_env::BIN_ENV,
        crate::hooks::lease_env::LEGACY_BIN_ENV,
        crate::hooks::lease_env::HELD_ENV,
        crate::hooks::lease_env::LEGACY_HELD_ENV,
        crate::sysload::RUN_ID_ENV,
        crate::sysload::LEGACY_RUN_ID_ENV,
        crate::hooks::AGENT_KIND_ENV,
        crate::hooks::LEGACY_AGENT_KIND_ENV,
        crate::workbench::terminal_command::COLLISION_HOOKS_PATH_ENV,
    ];
    let inherited_scrub_vars: Vec<String> = cmd
        .iter_full_env_as_str()
        .filter(|(k, _)| SCRUB_ENV_KEYS.iter().any(|s| k.eq_ignore_ascii_case(s)))
        .map(|(k, _)| k.to_owned())
        .collect();
    for key in inherited_scrub_vars {
        cmd.env_remove(key);
    }
    for key in SCRUB_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (key, value) in env.into_iter().flatten() {
        cmd.env(key, value);
    }
    // The shell is a child like git: it gets the ordinary spelling of its
    // directory, not the `\\?\C:\...` one the repository's identity is kept in.
    // `cmd.exe` refuses a `\\?\` working directory ("UNC paths are not
    // supported") and starts in C:\Windows instead (E2E run on 17e968915:
    // the prompt read `C:\Windows>`). Identity off Windows.
    match cwd.to_str() {
        Some(text) => cmd.cwd(crate::engine::process::plain_path_text(text)),
        None => cmd.cwd(cwd),
    }
    PtyCommand {
        cmd,
        resolved,
        program,
        refusal,
    }
}

/// Why cmd.exe would read this launch as more than one command, or `None`.
///
/// Windows starts a `.cmd`/`.bat` program — how npm installs `codex`,
/// `claude` and `grok` — through cmd.exe, which re-reads the command line
/// portable-pty built for a C runtime. There, `& | < > ^` outside a quoted
/// region are syntax, `%NAME%` expands quoted or not, and a line break ends
/// the command; so a prompt `fix&calc`, or a checkout under `C:\R&D`, ran a
/// second program. Escaping for cmd is a different grammar per character,
/// so this refuses instead, naming the argument.
///
/// The command line is rebuilt exactly as portable-pty's `append_quoted`
/// writes it — quoted only when an argument holds a space, tab, `\n`, `\v`
/// or `"`, inner quotes written `\"` — and read the way cmd reads it: every
/// `"` toggles its quoting, backslash or not. A task prompt's JSON-quoted
/// brief path therefore passes unless that path itself holds syntax.
fn batch_reparse_refusal(program: &str, args: &[String]) -> Option<String> {
    let lower = program.to_ascii_lowercase();
    if !(lower.ends_with(".cmd") || lower.ends_with(".bat")) {
        return None;
    }
    // cmd's quoting is one state across the whole line, not per argument: an
    // argument with an odd count of inner quotes leaves it inside a region,
    // and the next argument's opening quote then takes it out.
    let mut inside = false;
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .find(|arg| cmd_would_reinterpret(arg, &mut inside))
        .map(|arg| {
            let shown: String = arg.chars().take(80).collect();
            format!(
                "{program} is a batch file, which Windows starts through cmd.exe, and cmd.exe would read \
                 {shown:?} as part of a command rather than as text. Remove & | < > ^ % or line breaks from \
                 it, or install the program as an .exe."
            )
        })
}

/// Whether cmd.exe would act on `arg` as portable-pty quotes it, given
/// whether cmd is `inside` a quoted region where the argument starts; leaves
/// `inside` where the argument ends.
fn cmd_would_reinterpret(arg: &str, inside: &mut bool) -> bool {
    if arg.contains(['%', '\r', '\n']) {
        return true;
    }
    let quoted = arg.is_empty() || arg.contains([' ', '\t', '\n', '\x0b', '"']);
    // The opening quote, each inner one and the closing one all toggle.
    if quoted {
        *inside = !*inside;
    }
    for c in arg.chars() {
        match c {
            '"' => *inside = !*inside,
            '&' | '|' | '<' | '>' | '^' if !*inside => return true,
            _ => {}
        }
    }
    if quoted {
        *inside = !*inside;
    }
    false
}

/// The agent CLIs a terminal tab can start, by the name they are invoked as.
///
/// The same set the tab strip offers, minus the user's own shell.
/// `terminal_launcher_kinds_match_the_tab_strip` in `tabs.contract.test.ts`
/// reads this list and fails if the frontend's drifts from it.
pub const AGENT_LAUNCHERS: [&str; 5] = ["claude", "manvi", "codex", "grok", "agy"];

/// Names the home directory the agent CLIs Waylode runs itself (today, the
/// model listing) use, in place of this process's own `HOME`. Opt-in, read
/// from this process's environment on each run. It sets `HOME` only, so on
/// Windows, where CLIs read `USERPROFILE`, it does little.
///
/// For a Waylode started with a redirected `HOME` (a test build kept apart
/// from the installed app's state). Its agent CLIs would otherwise inherit that
/// scratch home, which has no login keychain and none of the person's sign-ins.
/// `agy models`, run for the model picker, reads its token from the keychain,
/// and agy saving one there raised macOS's "A keychain cannot be found" dialog.
/// Applied by [`configured_agent_home`]'s callers. The app's own state stays
/// under the redirected home.
pub(crate) const AGENT_HOME_ENV: &str = "WAYLODE_AGENT_HOME";

/// The `HOME` a run of `program` gets from [`AGENT_HOME_ENV`], or `None` when
/// it keeps the inherited one.
///
/// `None` when the variable is unset or empty, when `program` is not an agent
/// CLI (see [`launcher_kind`]), and when `caller_env` already sets `HOME`. An
/// explicit caller value always wins. The key is matched exactly where
/// environment names are case-sensitive, so a `home` key on Unix neither sets
/// `HOME` nor cancels the override. A value that is not an absolute path to an
/// existing directory is an error, never a silent fallback to the redirected
/// home: that fallback is the dialog this setting exists to stop.
fn agent_home_for_launch(
    program: Option<&str>,
    caller_env: &HashMap<String, String>,
    configured: Option<&std::ffi::OsStr>,
) -> Result<Option<String>, String> {
    let Some(configured) = configured.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let sets_home = |key: &String| {
        if cfg!(windows) {
            key.eq_ignore_ascii_case("HOME")
        } else {
            key == "HOME"
        }
    };
    if program.and_then(launcher_kind).is_none() || caller_env.keys().any(sets_home) {
        return Ok(None);
    }
    let path = std::path::Path::new(configured);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!(
            "{AGENT_HOME_ENV} must name an existing directory by absolute path; it is {}",
            path.display()
        ));
    }
    configured
        .to_str()
        .map(|home| Some(home.to_owned()))
        .ok_or_else(|| format!("{AGENT_HOME_ENV} is not valid UTF-8: {}", path.display()))
}

/// [`agent_home_for_launch`] for an agent CLI this process runs itself (a
/// model listing, say), where there is no caller environment to defer to.
pub(crate) fn configured_agent_home(program: &str) -> Result<Option<String>, String> {
    agent_home_for_launch(
        Some(program),
        &HashMap::new(),
        std::env::var_os(AGENT_HOME_ENV).as_deref(),
    )
}

/// Which agent CLI a PTY program is, or `None` for a shell.
///
/// Matched on the file *stem*, not on the whole path. `shell.contains("claude")`
/// — which is what the ledger used to ask — is true of `/Users/claude/bin/zsh`,
/// so a user with that name had every interactive shell they opened recorded as
/// an agent session. One owner now answers the question for the ledger's actor
/// kind, for what a hook reports as its agent, and for whether a bell is worth
/// a banner, because those three must never disagree about what a session is.
pub(crate) fn launcher_kind(program: &str) -> Option<&'static str> {
    let stem = std::path::Path::new(program).file_stem()?.to_str()?;
    AGENT_LAUNCHERS.into_iter().find(|kind| *kind == stem)
}

/// What a banner calls that agent. Resolved through the bridge's vocabulary so
/// a session's own notification and a hook's report about it never use two
/// different names for the same CLI.
pub(crate) fn agent_launcher(program: &str) -> Option<&'static str> {
    let kind = launcher_kind(program)?;
    crate::alerts::bridge::AGENTS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, label)| *label)
}

/// Canonical owner of OSC 7 / 133 / 7501 and loopback readiness state
/// transitions on [`SessionTelemetry`]. Shared by [`SessionWatcher`] and the
/// hosted-output mirror in [`orchestrate`].
pub(crate) fn apply_telemetry_events(
    state: &mut SessionTelemetry,
    events: Vec<crate::alerts::scan::TelemetryEvent>,
) -> (bool, Vec<crate::alerts::scan::HerdrStatus>, bool) {
    let mut notify = false;
    let mut herdr_notices = Vec::new();
    let mut saw_probe = false;
    for ev in events {
        match ev {
            crate::alerts::scan::TelemetryEvent::OscTitle(title) => {
                let next = (!title.is_empty()).then_some(title);
                if state.title != next {
                    state.title = next;
                    notify = true;
                }
            }
            crate::alerts::scan::TelemetryEvent::Osc7Cwd(cwd) => {
                if state.cwd.as_deref() != Some(cwd.as_str()) {
                    state.cwd = Some(cwd);
                    notify = true;
                }
            }
            crate::alerts::scan::TelemetryEvent::Osc133(mark) => match mark {
                crate::alerts::scan::ShellMark::PromptStart
                | crate::alerts::scan::ShellMark::CommandStart => {
                    if state.command_running {
                        state.command_running = false;
                        state.event_seq = state.event_seq.saturating_add(1);
                        state.last_command_event_seq = state.event_seq;
                        notify = true;
                    }
                }
                crate::alerts::scan::ShellMark::CommandExecuted => {
                    state.command_running = true;
                    state.command_seq = state.command_seq.saturating_add(1);
                    state.event_seq = state.event_seq.saturating_add(1);
                    notify = true;
                }
                crate::alerts::scan::ShellMark::CommandFinished { exit_code } => {
                    state.command_running = false;
                    state.last_exit_code = exit_code;
                    state.command_seq = state.command_seq.saturating_add(1);
                    state.event_seq = state.event_seq.saturating_add(1);
                    state.last_command_event_seq = state.event_seq;
                    notify = true;
                }
            },
            crate::alerts::scan::TelemetryEvent::Osc7501(status) => {
                if state.herdr_status.as_ref() != Some(&status) {
                    herdr_notices.push(status.clone());
                }
                state.herdr_status = Some(status);
                state.event_seq = state.event_seq.saturating_add(1);
                state.last_herdr_event_seq = state.event_seq;
                notify = true;
            }
            crate::alerts::scan::TelemetryEvent::Osc7501Clear => {
                if state.herdr_status.take().is_some() {
                    state.event_seq = state.event_seq.saturating_add(1);
                    state.last_herdr_event_seq = state.event_seq;
                    notify = true;
                }
            }
            crate::alerts::scan::TelemetryEvent::Osc7501Probe => {
                saw_probe = true;
            }
            crate::alerts::scan::TelemetryEvent::ShellPrompt(key) => {
                if state.prompt_key.as_deref() != Some(key.as_str()) {
                    state.prompt_key = Some(key);
                    notify = true;
                }
            }
            crate::alerts::scan::TelemetryEvent::LoopbackUrl(url) => {
                state.dev_server_url = Some(url);
                state.event_seq = state.event_seq.saturating_add(1);
                state.last_dev_event_seq = state.event_seq;
                notify = true;
            }
            crate::alerts::scan::TelemetryEvent::BracketedPasteMode(on) => {
                if state.bracketed_paste_mode != on || (on && !state.boot_ready) {
                    state.bracketed_paste_mode = on;
                    if on {
                        state.boot_ready = true;
                    }
                    notify = true;
                }
            }
            crate::alerts::scan::TelemetryEvent::AgentPrompt { detail } => {
                let detail: String = orchestrate::scrub_screen_text(&detail)
                    .chars()
                    .take(MAX_AGENT_PROMPT_DETAIL_CHARS)
                    .collect();
                let detail = (!detail.is_empty()).then_some(detail);
                // The dialog repainted is the same dialog, not a new one.
                if state
                    .agent_prompt
                    .as_ref()
                    .is_some_and(|p| p.detail == detail)
                {
                    continue;
                }
                let since_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_millis().max(1) as u64);
                state.agent_prompt = Some(AgentPrompt {
                    kind: AGENT_PROMPT_PERMISSION.to_owned(),
                    detail,
                    since_ms,
                });
                // Its own counter: the host rewrites `event_seq` from its own
                // telemetry, which knows nothing of a dialog read off the screen.
                state.last_prompt_event_seq = state.last_prompt_event_seq.saturating_add(1);
                notify = true;
            }
        }
    }
    (notify, herdr_notices, saw_probe)
}

/// Which agent CLI holds `child`'s terminal foreground now, asked from the
/// reader thread. Never waits and never reaps: a lock another thread holds, a
/// close under way or a child with no pid answer `None` (could not tell), and
/// there is no `try_wait`, because a close relies on the shell staying
/// unreaped. The child lock is held across the read so the pid cannot be
/// reused, as in [`engine_session_context`].
#[cfg(unix)]
fn foreground_agent_now(
    child: &Mutex<Box<dyn Child + Send + Sync>>,
    master: &SharedMaster,
    closing: &AtomicUsize,
) -> Option<Option<&'static str>> {
    if closing.load(Ordering::SeqCst) > 0 {
        return None;
    }
    // Briefly, never for long: `engine_session_context` holds the child lock
    // across its own process reads, and the frontend asks for that on the
    // very event this labels. A lock still busy after the budget is "could not
    // tell". A poisoned one is recovered, as everywhere else here.
    let child = lock_within(child, FOREGROUND_LOCK_BUDGET).ok()?;
    let root = child.process_id().and_then(|p| i32::try_from(p).ok())?;
    let group = lock_within(master, FOREGROUND_LOCK_BUDGET)
        .ok()?
        .as_ref()
        .and_then(|open| open.process_group_leader());
    // SAFETY: getsid takes a numeric id and reads nothing else.
    let leader = group.filter(|g| *g > 1 && unsafe { libc::getsid(*g) } == root);
    let agent = foreground::agent_of(leader.unwrap_or(root));
    drop(child);
    Some(agent)
}

const OSC7501_PROBE_REPLY: &[u8] = b"\x1b]7501;1\x1b\\";
const OSC7501_PROBE_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// One session's standing interest in its own output.
///
/// Owned by the reader thread and touched by nothing else, so reading a
/// terminal costs no lock. It holds the resumable scanner state plus the two
/// strings a banner needs, resolved once at spawn.
type ProbeReplyFn = Box<dyn FnMut(&[u8]) + Send>;

/// Which agent CLI holds the session's terminal foreground now: `Some(None)`
/// for any other program, `None` when it could not be told without waiting.
type ForegroundProbeFn = Box<dyn FnMut() -> Option<Option<&'static str>> + Send>;

/// How long one foreground reading labels `OSC 7501` notices, so a flood of
/// alternating statuses reads the process table at most this often.
const FOREGROUND_PROBE_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// How long a reading that could not tell (a lock held elsewhere) stands
/// before the next notice asks again: short, so a real agent is not labelled
/// "not a local agent" for long because a context read was running.
const FOREGROUND_UNKNOWN_RETRY: Duration = Duration::from_millis(25);

/// The most the reader thread waits for the session's child or master lock to
/// read the foreground, per lock.
#[cfg(unix)]
const FOREGROUND_LOCK_BUDGET: Duration = Duration::from_millis(10);

/// The label of an `OSC 7501` notice whose sender is not a local agent CLI:
/// a shell that has `ssh`ed to another host, or a local program that is not
/// an agent. Both are told apart from a local agent, never from each other.
pub(crate) const NOT_LOCAL_AGENT_LABEL: &str = "Terminal (not a local agent)";

struct SessionWatcher {
    key: String,
    label: String,
    place: Option<String>,
    is_agent: bool,
    scanner: crate::alerts::scan::Scanner,
    /// The scanner's own overflow count, mirrored so only the delta is
    /// reported and the total cannot be double-counted.
    reported_drops: u64,
    /// Where a notice goes: a banner in the app, a frame from the host.
    events: Arc<dyn SessionEvents>,
    telemetry: SharedSessionTelemetry,
    probe_reply: Option<ProbeReplyFn>,
    last_probe_reply: Option<Instant>,
    /// Reads the foreground for the `OSC 7501` label (spec 004 [T-41]). With
    /// none wired, no sender is verified as a local agent.
    foreground_probe: Option<ForegroundProbeFn>,
    /// The last foreground reading and when: `Some(agent)` when it was read
    /// (`agent` is the CLI there, if any), `None` when it could not be.
    foreground_seen: Option<(Instant, Option<Option<&'static str>>)>,
    /// A dialog notice has gone out and not been resolved.
    prompt_announced: bool,
    /// The label that dialog notice went out under, so its resolution says the same.
    prompt_label: Option<String>,
}

impl SessionWatcher {
    fn new(
        session_id: &str,
        program: &str,
        cwd: &std::path::Path,
        events: Arc<dyn SessionEvents>,
    ) -> Self {
        let agent = agent_launcher(program);
        // agy asks permission in its own UI and has no hook for it, so a dialog
        // is read off its screen: in an `agy` session, and in a shell in which
        // one may be typed. Claude and Codex report theirs through hooks.
        let mut scanner = crate::alerts::scan::Scanner::new();
        scanner.set_agent_prompts(launcher_kind(program).is_none_or(|kind| kind == "agy"));
        Self {
            key: session_id.to_owned(),
            label: agent.unwrap_or("Terminal").to_owned(),
            place: cwd
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            is_agent: agent.is_some(),
            scanner,
            reported_drops: 0,
            events,
            telemetry: new_shared_telemetry(),
            probe_reply: None,
            last_probe_reply: None,
            foreground_probe: None,
            foreground_seen: None,
            prompt_announced: false,
            prompt_label: None,
        }
    }

    fn with_telemetry(mut self, telemetry: SharedSessionTelemetry) -> Self {
        self.telemetry = telemetry;
        self
    }

    fn with_probe_reply(mut self, reply: impl FnMut(&[u8]) + Send + 'static) -> Self {
        self.probe_reply = Some(Box::new(reply));
        self
    }

    // Wired only where the foreground can be read (unix); Windows has no
    // probe, so no notice there is labelled as a local agent's.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn with_foreground_probe(
        mut self,
        probe: impl FnMut() -> Option<Option<&'static str>> + Send + 'static,
    ) -> Self {
        self.foreground_probe = Some(Box::new(probe));
        self
    }

    /// The local agent CLI holding the foreground (`AgentKind::name`), read at
    /// most once per [`FOREGROUND_PROBE_MIN_INTERVAL`]. No probe, or one that
    /// could not tell, is no agent: a notice is then not labelled as one.
    fn foreground_agent(&mut self) -> Option<&'static str> {
        if let Some((at, reading)) = self.foreground_seen {
            let stands = if reading.is_some() {
                FOREGROUND_PROBE_MIN_INTERVAL
            } else {
                FOREGROUND_UNKNOWN_RETRY
            };
            if at.elapsed() < stands {
                return reading.flatten();
            }
        }
        let reading = self.foreground_probe.as_mut().and_then(|probe| probe());
        self.foreground_seen = Some((Instant::now(), reading));
        reading.flatten()
    }

    /// The label for a notice read from this session's output that speaks for
    /// its agent: the launcher's name only while a local agent CLI holds the
    /// foreground (spec 004 [T-41]). Anything else in the tab can write the
    /// same bytes.
    fn verified_agent_label(&mut self) -> String {
        if self.foreground_agent().is_some() {
            self.label.clone()
        } else {
            NOT_LOCAL_AGENT_LABEL.to_owned()
        }
    }

    fn observe(&mut self, bytes: &[u8]) -> bool {
        if !bytes.is_empty() {
            let now = clock_ms();
            let (lock, _) = &*self.telemetry;
            lock.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_output_ms = now;
        }
        let signals = self.scanner.feed(bytes);
        // A shell tab's label ("Terminal") claims no agent; an agent tab's does,
        // and a bell or an OSC 9/777/99 notification can come from anything in it.
        let signal_label = if signals.is_empty() || !self.is_agent {
            self.label.clone()
        } else {
            self.verified_agent_label()
        };
        for signal in signals {
            self.events.notice(crate::alerts::Notice {
                key: self.key.clone(),
                origin: crate::alerts::Origin::Terminal,
                label: signal_label.clone(),
                place: self.place.clone(),
                // A terminal signal carries no reason of its own; only the
                // hook bridge knows why. Saying "needs your attention" here
                // would be inventing one.
                event: None,
                detail: signal.title.or(signal.body),
                is_agent: self.is_agent,
                channel: signal.channel.label(),
                subject: None,
                subagent: false,
                agent_id: None,
                fully_idle: None,
                provider_session_id: None,
            });
        }
        let telemetry_events = self.scanner.drain_telemetry();
        // An answer given since the last read is said before anything this
        // read raises: one read can carry both the redraw after the answer and
        // agy's next dialog, and resolving after would find the new dialog
        // standing and never report the answer.
        self.resolve_answered_prompt();
        let mut notify_waiters = false;
        if !telemetry_events.is_empty() {
            let (herdr_notices, saw_probe, raised) = {
                let (lock, cvar) = &*self.telemetry;
                let mut state = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let before = state.last_prompt_event_seq;
                let (changed, notices, probe) =
                    apply_telemetry_events(&mut state, telemetry_events);
                notify_waiters = changed;
                if notify_waiters {
                    cvar.notify_all();
                }
                let raised = (state.last_prompt_event_seq != before)
                    .then(|| state.agent_prompt.as_ref().and_then(|p| p.detail.clone()));
                (notices, probe, raised)
            };
            if let Some(detail) = raised {
                self.prompt_announced = true;
                let notice = self.screen_notice("permission_prompt", detail);
                self.events.notice(notice);
            }
            if saw_probe
                && self
                    .last_probe_reply
                    .is_none_or(|last| last.elapsed() >= OSC7501_PROBE_MIN_INTERVAL)
            {
                if let Some(reply) = self.probe_reply.as_mut() {
                    self.last_probe_reply = Some(Instant::now());
                    reply(OSC7501_PROBE_REPLY);
                }
            }
            // A status says which agent sent it only when a local agent CLI
            // holds the foreground: anything else in the tab (a shell that has
            // `ssh`ed away, `cat` of a file) can write the same bytes.
            let label = if herdr_notices.is_empty() {
                self.label.clone()
            } else {
                self.verified_agent_label()
            };
            for status in herdr_notices {
                self.events.notice(crate::alerts::Notice {
                    key: self.key.clone(),
                    origin: crate::alerts::Origin::Terminal,
                    label: label.clone(),
                    place: self.place.clone(),
                    event: Some(status.state.bridge_event()),
                    detail: status.detail,
                    is_agent: true,
                    channel: "osc7501",
                    subject: None,
                    subagent: false,
                    agent_id: None,
                    fully_idle: None,
                    provider_session_id: None,
                });
            }
        }
        self.resolve_answered_prompt();
        let dropped = self.scanner.dropped();
        let new_drops = dropped.saturating_sub(self.reported_drops);
        if new_drops > 0 {
            self.events.scan_drops(new_drops);
        }
        self.reported_drops = dropped;
        notify_waiters
    }

    /// A notice about a dialog read off this session's screen, in the hub's
    /// own words for a hook-reported one. It says Antigravity only while `agy`
    /// holds the foreground (spec 004 [T-41]): the same dialog text printed by
    /// a shell that has `ssh`ed away, or by `cat`, is not agy asking. The
    /// resolution goes out under the label the dialog did.
    fn screen_notice(
        &mut self,
        event: &'static str,
        detail: Option<String>,
    ) -> crate::alerts::Notice {
        if event == "permission_prompt" || self.prompt_label.is_none() {
            let label = if self.foreground_agent() == Some("antigravity") {
                agent_launcher("agy").unwrap_or("Antigravity").to_owned()
            } else {
                NOT_LOCAL_AGENT_LABEL.to_owned()
            };
            self.prompt_label = Some(label);
        }
        let label = self.prompt_label.clone().unwrap_or_default();
        crate::alerts::bridge::screen_prompt_notice(
            &self.key,
            &label,
            self.place.clone(),
            event,
            detail,
        )
    }

    /// The user answered a dialog announced earlier (input to the PTY clears
    /// the telemetry, see [`engine_write_pty_bytes`]): say so, so the hub stops
    /// standing on it. Costs one telemetry read per chunk only while one is open.
    fn resolve_answered_prompt(&mut self) {
        if !self.prompt_announced {
            return;
        }
        let open = self
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent_prompt
            .is_some();
        if !open {
            self.prompt_announced = false;
            let notice = self.screen_notice("prompt_submitted", None);
            self.events.notice(notice);
        }
    }

    /// The session's output has ended. Whatever it was asking can no longer
    /// be answered, whether or not its agent's own `SessionEnd` hook ran — a
    /// killed process runs no hooks.
    fn ended(&self) {
        {
            let (lock, cvar) = &*self.telemetry;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.ended = true;
            state.command_running = false;
            cvar.notify_all();
        }
        self.events.notice(crate::alerts::Notice {
            key: self.key.clone(),
            origin: crate::alerts::Origin::Terminal,
            label: self.label.clone(),
            place: self.place.clone(),
            event: Some("session_ended"),
            detail: None,
            is_agent: self.is_agent,
            channel: "exit",
            subject: None,
            subagent: false,
            agent_id: None,
            fully_idle: None,
            provider_session_id: None,
        });
    }
}

static SESSION_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn normalize_task_environment(cmd: &mut CommandBuilder, cwd: &std::path::Path) {
    // Apply only to an explicitly task-linked launch. No user shell/global
    // settings are rewritten, and credentials remain inherited by the provider.
    let names: Vec<String> = cmd
        .iter_full_env_as_str()
        .map(|(key, _)| key.to_owned())
        .collect();
    for name in names {
        if matches!(
            name.as_str(),
            "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_INDEX_FILE"
                | "GIT_COMMON_DIR"
                | "GIT_OBJECT_DIRECTORY"
                | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                | "GIT_NAMESPACE"
                | "GIT_PREFIX"
                | "GIT_CONFIG"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_CONFIG_COUNT"
                | "GIT_CONFIG_PARAMETERS"
                | crate::agent_env::CLAUDE_CODE
                | crate::agent_env::CLAUDE_CODE_ENTRYPOINT
        ) || name.starts_with("GIT_CONFIG_KEY_")
            || name.starts_with("GIT_CONFIG_VALUE_")
        {
            cmd.env_remove(name);
        }
    }
    cmd.env("DEVCOUNCIL_ROOT", cwd);
    cmd.env("PWD", cwd);
}

/// Reads existing `GIT_CONFIG_KEY_<i>` / `GIT_CONFIG_VALUE_<i>` entries from
/// `cmd` up to `GIT_CONFIG_COUNT` so they can be preserved across environment
/// scrubbing or merged with additional session-scoped Git config overrides.
fn extract_git_config_env(cmd: &CommandBuilder) -> Vec<(String, String)> {
    let count = cmd
        .get_env("GIT_CONFIG_COUNT")
        .and_then(|v| v.to_str())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        let key_name = format!("GIT_CONFIG_KEY_{idx}");
        let val_name = format!("GIT_CONFIG_VALUE_{idx}");
        if let (Some(k), Some(v)) = (
            cmd.get_env(&key_name).and_then(|s| s.to_str()),
            cmd.get_env(&val_name).and_then(|s| s.to_str()),
        ) {
            entries.push((k.to_owned(), v.to_owned()));
        }
    }
    entries
}

/// Appends a `(key, value)` Git config override to `cmd` using Git's
/// `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_*`, and `GIT_CONFIG_VALUE_*` convention
/// without clobbering existing entries (such as those injected by OS sandboxing
/// or the Git signing broker).
pub(crate) fn append_git_config_env(cmd: &mut CommandBuilder, key: &str, value: &str) {
    let count = cmd
        .get_env("GIT_CONFIG_COUNT")
        .and_then(|v| v.to_str())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    cmd.env(format!("GIT_CONFIG_KEY_{count}"), key);
    cmd.env(format!("GIT_CONFIG_VALUE_{count}"), value);
    cmd.env("GIT_CONFIG_COUNT", (count + 1).to_string());
}

#[cfg(test)]
#[test]
fn task_environment_replaces_root_overrides_but_preserves_auth_and_parent_settings() {
    use std::ffi::OsStr;
    let mut command = CommandBuilder::new("codex");
    command.env_clear();
    let roots = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
    ];
    for name in roots {
        command.env(name, "fixture-conflict");
    }
    for name in [
        "GIT_ASKPASS",
        "GIT_SSH_COMMAND",
        "SSH_AUTH_SOCK",
        "HOME",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ] {
        command.env(name, "fixture-preserved");
    }
    command.env("DEVCOUNCIL_ROOT", "fixture-parent-root");
    let ordinary = command.clone();
    normalize_task_environment(&mut command, std::path::Path::new("/selected checkout"));
    for name in roots {
        assert!(
            command.get_env(name).is_none(),
            "conflicting setting {name}"
        );
        assert_eq!(ordinary.get_env(name), Some(OsStr::new("fixture-conflict")));
    }
    for name in [
        "GIT_ASKPASS",
        "GIT_SSH_COMMAND",
        "SSH_AUTH_SOCK",
        "HOME",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ] {
        assert_eq!(command.get_env(name), Some(OsStr::new("fixture-preserved")));
    }
    assert_eq!(
        command.get_env("DEVCOUNCIL_ROOT"),
        Some(OsStr::new("/selected checkout"))
    );
    assert_eq!(
        command.get_env("PWD"),
        Some(OsStr::new("/selected checkout"))
    );
    assert_eq!(
        ordinary.get_env("DEVCOUNCIL_ROOT"),
        Some(OsStr::new("fixture-parent-root"))
    );
}

#[cfg(test)]
#[test]
fn append_git_config_env_merges_with_os_sandbox_and_signing_broker_without_clobbering() {
    use std::ffi::OsStr;

    // 1. Empty command starts at index 0.
    let mut empty = CommandBuilder::new("codex");
    empty.env_clear();
    append_git_config_env(&mut empty, "core.hooksPath", "/repo/.git/waylode-hooks");
    assert_eq!(empty.get_env("GIT_CONFIG_COUNT"), Some(OsStr::new("1")));
    assert_eq!(
        empty.get_env("GIT_CONFIG_KEY_0"),
        Some(OsStr::new("core.hooksPath"))
    );
    assert_eq!(
        empty.get_env("GIT_CONFIG_VALUE_0"),
        Some(OsStr::new("/repo/.git/waylode-hooks"))
    );

    // 2. OS sandbox `commit.gpgsign=false` (index 0) is preserved when appending `core.hooksPath`.
    let mut sandboxed = CommandBuilder::new("codex");
    sandboxed.env_clear();
    sandboxed.env("GIT_CONFIG_COUNT", "1");
    sandboxed.env("GIT_CONFIG_KEY_0", "commit.gpgsign");
    sandboxed.env("GIT_CONFIG_VALUE_0", "false");
    append_git_config_env(&mut sandboxed, "core.hooksPath", "/repo/.git/waylode-hooks");
    assert_eq!(sandboxed.get_env("GIT_CONFIG_COUNT"), Some(OsStr::new("2")));
    assert_eq!(
        sandboxed.get_env("GIT_CONFIG_KEY_0"),
        Some(OsStr::new("commit.gpgsign"))
    );
    assert_eq!(
        sandboxed.get_env("GIT_CONFIG_VALUE_0"),
        Some(OsStr::new("false"))
    );
    assert_eq!(
        sandboxed.get_env("GIT_CONFIG_KEY_1"),
        Some(OsStr::new("core.hooksPath"))
    );
    assert_eq!(
        sandboxed.get_env("GIT_CONFIG_VALUE_1"),
        Some(OsStr::new("/repo/.git/waylode-hooks"))
    );

    // 3. Git signing broker entries (indices 0..2) are preserved when appending `core.hooksPath`.
    let mut signing = CommandBuilder::new("codex");
    signing.env_clear();
    for (k, v) in crate::isolation::git_signing_broker::signing_lane_env(
        "http://127.0.0.1:9999",
        "tok",
        crate::isolation::git_signing_broker::SigningFormat::Ssh,
        std::path::Path::new("/tmp/waylode-git-sign"),
    ) {
        signing.env(k, v);
    }
    let preserved = extract_git_config_env(&signing);
    normalize_task_environment(&mut signing, std::path::Path::new("/repo"));
    assert!(signing.get_env("GIT_CONFIG_COUNT").is_none());
    for (k, v) in preserved {
        append_git_config_env(&mut signing, &k, &v);
    }
    append_git_config_env(&mut signing, "core.hooksPath", "/repo/.git/waylode-hooks");
    assert_eq!(signing.get_env("GIT_CONFIG_COUNT"), Some(OsStr::new("4")));
    assert_eq!(
        signing.get_env("GIT_CONFIG_KEY_0"),
        Some(OsStr::new("gpg.format"))
    );
    assert_eq!(
        signing.get_env("GIT_CONFIG_KEY_1"),
        Some(OsStr::new("gpg.ssh.program"))
    );
    assert_eq!(
        signing.get_env("GIT_CONFIG_KEY_2"),
        Some(OsStr::new("user.signingkey"))
    );
    assert_eq!(
        signing.get_env("GIT_CONFIG_KEY_3"),
        Some(OsStr::new("core.hooksPath"))
    );
    assert_eq!(
        signing.get_env("GIT_CONFIG_VALUE_3"),
        Some(OsStr::new("/repo/.git/waylode-hooks"))
    );
}

/// Whether a read error from the PTY master means the session's side closed.
/// On Unix that is `EIO` once every holder of the slave has gone; ConPTY's pipe
/// reports a broken pipe. Anything else is a fault, not an ending.
fn is_end_of_terminal(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EIO) {
        return true;
    }
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof
    )
}

/// Snapshot of the parts of [`portable_pty::ExitStatus`] the exit event
/// reports, extracted so the finalize logic is unit-testable without
/// spawning a real PTY-backed process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExitStatusLike {
    code: u32,
    signal: Option<String>,
}

impl From<&portable_pty::ExitStatus> for ExitStatusLike {
    fn from(status: &portable_pty::ExitStatus) -> Self {
        // On Unix a signal death surfaces as portable-pty's fallback code 1
        // (its `From<std::process::ExitStatus>`) plus Some(signal name). The
        // code is invented there; `finalize_pty_session` drops it.
        ExitStatusLike {
            code: status.exit_code(),
            signal: status.signal().map(str::to_string),
        }
    }
}

/// Reaps the shell and emits exactly one authoritative "terminal-exit" event.
///
/// `wait` blocks until the child terminates; the reader thread calls this only
/// after the master side hit EOF/error. EOF can precede child exit, so the
/// caller keeps its killable registry entry until reaping. A successful wait
/// reports the real exit code. A shell killed by a signal has no exit code, so
/// it reports the signal name and `exit_code: None` — portable-pty's fallback 1
/// would read as an ordinary failure in a run record. A failed wait also
/// degrades to `exit_code: None` instead of inventing a status.
fn finalize_pty_session<E, W>(session_id: &str, wait: W, mut emit: E)
where
    W: FnOnce() -> std::io::Result<ExitStatusLike>,
    E: FnMut(TerminalExitPayload),
{
    let (exit_code, signal, error, reaped) = match wait() {
        Ok(status) => (
            status
                .signal
                .is_none()
                .then(|| i32::try_from(status.code).unwrap_or(-1)),
            status.signal.unwrap_or_default(),
            None,
            true,
        ),
        Err(e) => {
            log::warn!(
                target: "terminal",
                "could not reap shell process: {e}"
            );
            (
                None,
                String::new(),
                Some(format!("Could not confirm process exit: {e}")),
                false,
            )
        }
    };
    emit(TerminalExitPayload {
        id: session_id.to_string(),
        exit_code,
        signal,
        error,
        reaped,
        // Set by the reader, which alone knows who ended the session.
        ended_by_gitpulse: false,
    });
}

/// The exit of a child stopped because its reader thread could not start:
/// the same normalisation as every other exit, with the reason attached.
fn reader_failure_payload(
    session_id: &str,
    exit: std::io::Result<ExitStatusLike>,
    reason: &dyn std::fmt::Display,
) -> TerminalExitPayload {
    let mut payload = TerminalExitPayload {
        id: session_id.to_owned(),
        exit_code: None,
        signal: String::new(),
        error: None,
        reaped: false,
        ended_by_gitpulse: true,
    };
    finalize_pty_session(session_id, || exit, |p| payload = p);
    payload.error = Some(format!("PTY reader failed: {reason}"));
    // GitPulse stopped the child: nothing could have read it.
    payload.ended_by_gitpulse = true;
    payload
}

// PTY commands are user-authored and may contain newlines (e.g. sh -c).
// They share size bounds with Console but do not inherit its control policy.
fn validate_pty_options(
    program: Option<&str>,
    args: Option<&[String]>,
    env: Option<&HashMap<String, String>>,
) -> Result<(), String> {
    if let Some(program) = program {
        if program.trim().is_empty()
            || program.len() > TERMINAL_ARG_BYTES_CAP
            || program.contains('\0')
        {
            return Err("Invalid terminal program".into());
        }
    }
    let args = args.unwrap_or_default();
    if args.len() > TERMINAL_ARG_COUNT_CAP {
        return Err("Too many terminal arguments".into());
    }
    let mut total = program.map_or(0, str::len);
    for arg in args {
        if arg.len() > TERMINAL_ARG_BYTES_CAP || arg.contains('\0') {
            return Err("Invalid or oversized terminal argument".into());
        }
        total = total.saturating_add(arg.len());
    }
    if total > TERMINAL_ARGV_BYTES_CAP {
        return Err("Terminal arguments exceed 128 KiB".into());
    }
    if let Some(env) = env {
        if env.len() > 256 {
            return Err("Too many terminal environment entries".into());
        }
        let mut total = 0usize;
        for (key, value) in env {
            if key.is_empty()
                || key.contains(['=', '\0'])
                || value.contains('\0')
                || key.len() > 1024
                || value.len() > TERMINAL_ARG_BYTES_CAP
            {
                return Err("Invalid or oversized terminal environment entry".into());
            }
            total = total.saturating_add(key.len()).saturating_add(value.len());
        }
        if total > TERMINAL_ARGV_BYTES_CAP {
            return Err("Terminal environment exceeds 128 KiB".into());
        }
    }
    Ok(())
}

/// Spawns a PTY session running an interactive shell or agent CLI in
/// `repo_path`. Its output goes to `output` from the first byte; a session is
/// never started without somewhere to send it, because a prompt printed before
/// a view attached would be lost.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn spawn_session<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_in(
        app, state, repo_path, None, rows, cols, program, args, env, output,
    )
}

/// [`spawn_session`], started in `start_dir`: a path relative to the
/// repository root that must resolve, symlinks included, to a directory inside
/// it. `None`, `""` and `"."` start at the root. A directory that has gone, or
/// that escapes the repository, is refused — never silently replaced by the
/// root, because the caller asked for a place and a shell somewhere else is a
/// different answer it has to be told about.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn spawn_session_in<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_inner(
        app, state, repo_path, start_dir, rows, cols, program, args, env, output, None,
    )
}

/// [`spawn_session_in`] for a caller that knows what the session resumes, in
/// which mode it runs and which offer it reopens ([`session_ledger::SpawnHints`]).
/// Every session is recorded in the ledger by the spawn owner ([`spawn_at_with_isolation`]),
/// whichever route started it; this only carries what the owner cannot see.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn spawn_session_recorded<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    hints: session_ledger::SpawnHints,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_recorded_isolated(
        app, state, repo_path, start_dir, rows, cols, program, args, env, output, hints, None,
    )
}

/// Binds a desktop terminal tab directly to a runner's multiplexed
/// `RemotePtydClient` stream (spawning `start.sh` on `create == true`, or
/// attaching to the live remote session on `create == false`) instead of
/// spawning a nested local PTY over `ssh -t`.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn attach_remote_ptyd_session<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    client: &crate::runner::ptyd::RemotePtydClient,
    remote_session_id: &str,
    remote_worktree: Option<&str>,
    remote_start_script: Option<&str>,
    create: bool,
    rows: u16,
    cols: u16,
    output: OutputSink,
    hints: session_ledger::SpawnHints,
) -> Result<TerminalSpawned, CommandError> {
    let local_id = next_session_id();
    let cleanup_state = state.clone();
    let binding = crate::runner::ptyd::ViewBinding {
        local_id: local_id.clone(),
        sink: output,
        events: Some(Arc::new(AppEvents::new(
            app,
            state.incidents.clone(),
            state.session_ledger.clone(),
        ))),
        on_exit: Some(Arc::new(move |id| {
            let _ = cleanup_state.unregister_remote_session(id);
        })),
    };
    let request = if create {
        let worktree = remote_worktree.ok_or_else(|| {
            CommandError::plain("Remote worktree path is missing for waylode-ptyd spawn.")
        })?;
        let start_script = remote_start_script.ok_or_else(|| {
            CommandError::plain("Remote start.sh path is missing for waylode-ptyd spawn.")
        })?;
        Some(SpawnRequest {
            session_id: remote_session_id.to_string(),
            place: Place::Repo {
                repo_path: worktree.to_string(),
                start_dir: None,
            },
            rows,
            cols,
            program: Some("/bin/sh".to_string()),
            args: Some(vec![start_script.to_string()]),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        })
    } else {
        None
    };
    // Before the call: a program that exits at once is unregistered by its exit,
    // which can arrive before the call returns.
    state.register_remote_session(
        local_id.clone(),
        client.handle_for(remote_session_id.to_string(), local_id.clone()),
    );
    let spawned = match request {
        Some(request) => client.spawn(request, binding),
        None => client.attach(remote_session_id, rows, cols, binding),
    };
    let _ = (repo_path, hints);
    spawned.map_err(|err| {
        let _ = state.unregister_remote_session(&local_id);
        CommandError::plain(err.message)
    })
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn spawn_session_recorded_isolated<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    hints: session_ledger::SpawnHints,
    isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_with_isolation(
        app, state, repo_path, start_dir, rows, cols, program, args, env, output, None, hints,
        isolation,
    )
}

/// Longest `start_dir` accepted over IPC, in bytes: PATH_MAX on both Unix hosts.
const START_DIR_BYTES_CAP: usize = 4096;

/// Resolves a requested start directory against the canonical repository,
/// through the same containment owner every repository-relative path uses.
fn resolve_start_dir(
    repo: &std::path::Path,
    start_dir: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let Some(relative) = start_dir.filter(|dir| !dir.is_empty() && *dir != ".") else {
        return Ok(repo.to_path_buf());
    };
    if relative.len() > START_DIR_BYTES_CAP || relative.chars().any(char::is_control) {
        return Err("Invalid terminal start directory".into());
    }
    let joined = sandbox_join_canonical(repo, relative)
        .map_err(|e| format!("Terminal start directory refused: {e}"))?;
    if !joined.is_dir() {
        return Err(format!(
            "Terminal start directory is not a directory: {}",
            joined.display()
        ));
    }
    Ok(joined)
}

/// A directory inside a checkout, resolved: its canonical path, the root of
/// the checkout holding it (the nearest enclosing work tree, by
/// `find_git_root`), and the directory relative to that root (`None` at the
/// root itself). Grants nothing: the root still has to be validated and
/// trusted, and the relative part is held inside it by `resolve_start_dir`.
pub(crate) fn checkout_root(
    path: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf, Option<String>), String> {
    let dir = std::path::Path::new(path)
        .canonicalize()
        .map_err(|e| format!("Cannot access path '{path}': {e}"))?;
    if !dir.is_dir() {
        return Err(format!("Not a directory: {}", dir.display()));
    }
    let root = crate::engine::git_cli::find_git_root(&dir)
        .ok_or_else(|| format!("Not inside a Git checkout: {}", dir.display()))?;
    let relative = dir
        .strip_prefix(&root)
        .map_err(|_| format!("{} is outside its checkout", dir.display()))?
        .to_str()
        .ok_or("The directory path is not valid Unicode")?
        .to_owned();
    Ok((dir, root, (!relative.is_empty()).then_some(relative)))
}

/// The checkout root and start directory of a task attempt whose working
/// directory was recorded, canonical, at preparation. A recorded directory
/// that now resolves anywhere else — replaced by a link, or a link swapped
/// above it — is refused, never followed: the root found from where it
/// points would be some other repository's, trusted or not.
fn task_start(cwd: &str) -> Result<(String, Option<String>), String> {
    let (dir, root, relative) = checkout_root(cwd)?;
    if dir != std::path::Path::new(cwd) {
        return Err(format!(
            "The task's working directory {cwd} now resolves to {}. Prepare a new attempt.",
            dir.display()
        ));
    }
    let root = root
        .to_str()
        .ok_or("The checkout path is not valid Unicode")?
        .to_owned();
    Ok((root, relative))
}

/// What a live session is doing, read once, on request.
///
/// Every field is optional because the OS can decline to describe a process
/// (a setuid program, a process that exited between two calls). An unknown
/// is reported as unknown — never as idle, and never as the repository root.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalContext {
    /// Name of the program in the terminal's foreground.
    pub process: Option<String>,
    /// Which agent CLI holds the foreground (`"claude"`, `"codex"`,
    /// `"antigravity"`, ...), classified from its executable and arguments by
    /// the process scan's classifier; `None` for any other program or one the
    /// OS will not describe. `process` cannot answer this: Claude Code runs as
    /// a version-named binary. A host that predates the field leaves it `None`.
    #[serde(default)]
    pub agent: Option<String>,
    /// Whether that program is something other than the session's own
    /// process: a job running under the shell. `None` when the foreground
    /// could not be read.
    pub busy: Option<bool>,
    /// Whether the shell has any job left under it, in the foreground or not:
    /// `cmd &`, `nohup`, a dev server, a `^Z`'d editor. `busy` alone reads
    /// false for all of those, and a close that trusts it kills them. `None`
    /// when the session's processes could not be listed.
    pub jobs: Option<bool>,
    /// Whether a process shares the shell's own process group. `None` when it could not be listed, and
    /// from a host that predates the field.
    #[serde(default)]
    pub beside: Option<bool>,
    /// Absolute working directory of the foreground program.
    pub cwd: Option<String>,
    /// `cwd` relative to the repository root (`""` for the root itself), or
    /// `None` when it is outside the repository or unknown. Only this is a
    /// valid `start_dir` for a new session.
    pub repo_dir: Option<String>,
}

/// Reads [`TerminalContext`] for one session.
///
/// The child lock is held across the reads, as `terminate_pty_child` holds it
/// across its listings and signals: the reader thread cannot reap the shell
/// meanwhile, so its pid — and the session it leads — cannot be reused under
/// this call. A terminal that is being closed answers with nothing known, as an
/// exited one does: its closer holds the shell unreaped while it waits, and a
/// read here would reap it.
pub fn session_context(
    state: &TerminalSessions,
    session_id: &str,
) -> Result<TerminalContext, String> {
    #[cfg(unix)]
    {
        state.host.context(session_id)
    }
    #[cfg(not(unix))]
    {
        engine_session_context(&state.engine, session_id)
    }
}

/// Lightweight foreground process snapshot (skips full-host PID table walks).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundFast {
    pub process: Option<String>,
    pub busy: Option<bool>,
}

/// Interactive shells and terminal editors where sending raw agent prose
/// un-gated would either execute arbitrary commands or corrupt an editor buffer.
pub(crate) fn is_interactive_shell_or_editor(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let stem = lower.strip_prefix('-').unwrap_or(&lower);
    matches!(
        stem,
        "zsh"
            | "bash"
            | "sh"
            | "fish"
            | "dash"
            | "csh"
            | "tcsh"
            | "ksh"
            | "nu"
            | "pwsh"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "vim"
            | "nvim"
            | "vi"
            | "nano"
            | "emacs"
            | "less"
            | "more"
            | "man"
            | "tmux"
            | "screen"
    )
}

pub(crate) fn foreground_fast(
    state: &TerminalSessions,
    session_id: &str,
) -> Result<ForegroundFast, String> {
    #[cfg(unix)]
    {
        state.host.foreground_fast(session_id)
    }
    #[cfg(not(unix))]
    {
        engine_foreground_fast(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_foreground_fast(
    engine: &Engine,
    session_id: &str,
) -> Result<ForegroundFast, String> {
    let (child, master, closing) = engine
        .lock_sessions()
        .get(session_id)
        .map(|s| (s.child.clone(), s.master.clone(), s.closing.clone()))
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    #[cfg(unix)]
    {
        let mut child = child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if closing.load(Ordering::SeqCst) > 0 {
            return Ok(ForegroundFast::default());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(ForegroundFast::default());
        }
        let Some(root) = child.process_id().and_then(|p| i32::try_from(p).ok()) else {
            return Ok(ForegroundFast::default());
        };
        let group = master
            .lock()
            .map_err(|e| format!("Terminal size lock error: {e}"))?
            .as_ref()
            .and_then(|open| open.process_group_leader());
        // SAFETY: getsid takes a numeric id and reads nothing else.
        let leader = group.filter(|g| *g > 1 && unsafe { libc::getsid(*g) } == root);
        let view = foreground::describe(leader.unwrap_or(root));
        drop(child);
        Ok(ForegroundFast {
            process: view.name,
            busy: leader.map(|g| g != root),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (child, master, closing);
        Ok(ForegroundFast::default())
    }
}

/// Whether any process in `table` (as `(parent pid, image name)`) runs under
/// `shell`. The console host is Windows' own, not a program the shell runs.
#[cfg(any(windows, test))]
fn has_program_under<'a>(table: impl IntoIterator<Item = (u32, &'a str)>, shell: u32) -> bool {
    table
        .into_iter()
        .any(|(parent, name)| parent == shell && !name.eq_ignore_ascii_case("conhost.exe"))
}

/// Whether the shell of an in-process session runs a program; `None` when the
/// session, its pid or the process table cannot be read. Windows has no
/// foreground group to ask.
#[cfg(windows)]
pub(in crate::terminal) fn engine_program_running(
    state: &TerminalSessions,
    session_id: &str,
) -> Option<bool> {
    let child = state
        .engine
        .lock_sessions()
        .get(session_id)
        .map(|s| s.child.clone())?;
    let shell = child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .process_id()?;
    let table = crate::sysload::winproc::sys::snapshot(65_536).ok()?;
    Some(has_program_under(
        table.iter().map(|p| (p.parent, p.name.as_str())),
        shell,
    ))
}

pub(in crate::terminal) fn engine_session_context(
    engine: &Engine,
    session_id: &str,
) -> Result<TerminalContext, String> {
    let (child, master, repo, closing, telemetry) = engine
        .lock_sessions()
        .get(session_id)
        .map(|s| {
            (
                s.child.clone(),
                s.master.clone(),
                s.repo.clone(),
                s.closing.clone(),
                s.telemetry.clone(),
            )
        })
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    let osc7_cwd = || {
        telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cwd
            .clone()
            .map(std::path::PathBuf::from)
    };
    #[cfg(unix)]
    {
        let mut child = child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Checked with the lock held: a close that has begun is relying on the
        // shell staying unreaped, and the `try_wait` below would reap it.
        if closing.load(Ordering::SeqCst) > 0 {
            return Ok(TerminalContext::default());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(TerminalContext::default());
        }
        let Some(root) = child.process_id().and_then(|p| i32::try_from(p).ok()) else {
            return Ok(TerminalContext::default());
        };
        let group = master
            .lock()
            .map_err(|e| format!("Terminal size lock error: {e}"))?
            .as_ref()
            .and_then(|open| open.process_group_leader());
        // Same ownership rule as the kill path: a group counts only when it
        // belongs to this child's own session.
        // SAFETY: getsid takes a numeric id and reads nothing else.
        let leader = group.filter(|g| *g > 1 && unsafe { libc::getsid(*g) } == root);
        let members = foreground::session_members(root).ok();
        let jobs = members.as_ref().map(|members| !members.is_empty());
        let beside = members
            .as_ref()
            .map(|members| members.iter().any(|&(_, group)| group == root));
        let view = foreground::describe(leader.unwrap_or(root));
        // Read with the child lock held, like the name: the pid cannot be
        // reused by another program between the two reads.
        let agent = foreground::agent_of(view.pid).map(str::to_owned);
        // A program the OS will not describe (sudo, a setuid tool) still runs
        // in the shell's directory far more often than not, but "far more
        // often" is not "is": only the shell's own answer stands in for it.
        let cwd = view
            .cwd
            .or_else(|| {
                leader
                    .filter(|g| *g != root)
                    .and_then(|_| foreground::describe(root).cwd)
            })
            .or_else(osc7_cwd);
        drop(child);
        let repo_dir = cwd
            .as_deref()
            .and_then(|cwd| cwd.strip_prefix(&repo).ok())
            .and_then(|rel| rel.to_str())
            .map(str::to_owned);
        Ok(TerminalContext {
            process: view.name,
            agent,
            busy: leader.map(|g| g != root),
            jobs,
            beside,
            cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
            repo_dir,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (child, master, closing);
        let cwd = osc7_cwd();
        let repo_dir = cwd
            .as_deref()
            .and_then(|cwd| cwd.strip_prefix(&repo).ok())
            .and_then(|rel| rel.to_str())
            .map(str::to_owned);
        Ok(TerminalContext {
            cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
            repo_dir,
            ..TerminalContext::default()
        })
    }
}

/// Sorted, deduplicated loopback/wildcard TCP `LISTEN` ports owned by `session_id`
/// and its live descendant/session processes, queried directly from OS kernel
/// socket tables (`port_probe`) while holding the child lock against PID reuse.
pub fn session_listening_ports(
    state: &TerminalSessions,
    session_id: &str,
) -> Result<Vec<u16>, String> {
    #[cfg(unix)]
    {
        state.host.listening_ports(session_id)
    }
    #[cfg(not(unix))]
    {
        engine_session_listening_ports(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_session_listening_ports(
    engine: &Engine,
    session_id: &str,
) -> Result<Vec<u16>, String> {
    let Some((child, closing)) = engine
        .lock_sessions()
        .get(session_id)
        .map(|s| (s.child.clone(), s.closing.clone()))
    else {
        return Ok(Vec::new());
    };
    let mut child = child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if closing.load(Ordering::SeqCst) > 0 {
        return Ok(Vec::new());
    }
    if child.try_wait().map_err(|e| e.to_string())?.is_some() {
        return Ok(Vec::new());
    }
    let Some(root) = child.process_id() else {
        return Ok(Vec::new());
    };
    Ok(port_probe::listening_loopback_ports_for_root_pid(root))
}

/// The newest `max_bytes` of a session's saved output, live or finished. Kept by
/// the Unix terminal host (`host::transcripts`); `redact` masks secrets in the
/// host before the bytes leave it. `run_id`, when the caller has the run,
/// restricts the answer to that run's output: terminal ids repeat across
/// reboots, and a later session under the same id is `Reused`, not read as the
/// run's.
pub fn session_transcript(
    state: &TerminalSessions,
    session_id: &str,
    max_bytes: usize,
    redact: bool,
    run_id: Option<&str>,
) -> Result<TranscriptRead, String> {
    #[cfg(unix)]
    {
        state.host.transcript(session_id, max_bytes, redact, run_id)
    }
    #[cfg(not(unix))]
    {
        let _ = (state, session_id, max_bytes, redact, run_id);
        Ok(TranscriptRead::Unavailable {
            reason:
                "Terminal transcripts are only recorded on Unix where gitpulse-ptyd hosts sessions."
                    .into(),
        })
    }
}

/// The task runs that the terminal hosts of earlier versions have.
#[derive(Debug, Default)]
pub(crate) struct EarlierRuns {
    pub(crate) listed: std::collections::HashSet<String>,
    /// Not every such host could be asked, so there may be others.
    pub(crate) unknown: bool,
}

/// The longest that asking the hosts of earlier versions again may take, all of
/// them together. A window gives up on a start after 15 s and on a request to
/// the task board after 30 s.
const ASK_EARLIER_AGAIN: Duration = Duration::from_secs(6);

/// Asks the hosts of earlier versions now: what they listed before may have ended
/// since. All that is not known within `within` is unknown.
#[cfg(unix)]
fn earlier_hosts_now(state: &TerminalSessions, within: Duration) -> (Vec<LegacyHostReport>, bool) {
    let (hosts, unknown) = state
        .host
        .earlier_hosts_now(within)
        .unwrap_or((Vec::new(), true));
    let unverified = foreign_holds(&hosts).unverified;
    (hosts, unknown || unverified)
}

#[cfg(not(unix))]
fn earlier_hosts_now(_: &TerminalSessions, _: Duration) -> (Vec<LegacyHostReport>, bool) {
    (Vec::new(), false)
}

pub(crate) fn earlier_runs(state: &TerminalSessions) -> EarlierRuns {
    earlier_runs_within(state, ASK_EARLIER_AGAIN)
}

fn earlier_runs_within(state: &TerminalSessions, within: Duration) -> EarlierRuns {
    let (hosts, unknown) = earlier_hosts_now(state, within);
    #[cfg(unix)]
    let listed = hosts
        .into_iter()
        .filter_map(|host| match host.status {
            host::legacy::LegacyStatus::Listed { sessions, .. } => Some(sessions),
            _ => None,
        })
        .flatten()
        .filter_map(|session| session.run_id)
        .collect();
    #[cfg(not(unix))]
    let listed = {
        drop(hosts);
        std::collections::HashSet::new()
    };
    EarlierRuns { listed, unknown }
}

/// Refuses to start a second agent on a conversation whose session the ledger left
/// to the host of an earlier version. That host is asked now: the ledger's answer
/// may be old. One that lists the session is not overruled; one that cannot be
/// asked is, when the person confirmed it.
fn refuse_running_elsewhere(
    state: &TerminalSessions,
    resumes: &session_ledger::Resumes,
) -> Result<(), &'static str> {
    let left = state.session_ledger.left_elsewhere(resumes);
    if left.is_empty() {
        return Ok(());
    }
    let (hosts, unknown) = earlier_hosts_now(state, ASK_EARLIER_AGAIN);
    if !foreign_holds(&hosts).held.is_disjoint(&left) {
        return Err(session_ledger::OLDER_HOST_REASON);
    }
    if unknown && !resumes.acknowledged {
        return Err(session_ledger::UNVERIFIED_HOST_REASON);
    }
    Ok(())
}

/// Whether the terminal host still holds the PTY session of `run_id`, dead or not.
///
/// Unlike `attach_tracked_session`, a session whose child has already exited still
/// counts: its entry leaves the map only after the run observer has written
/// the exit receipt, so while it is here the real outcome may still arrive,
/// and nothing else may record one in its place.
pub(crate) fn tracks_run(state: &TerminalSessions, run_id: &str) -> bool {
    #[cfg(unix)]
    {
        state.host.tracks_run(run_id)
    }
    #[cfg(not(unix))]
    {
        state
            .engine
            .lock_sessions()
            .values()
            .any(|s| s.tracked_run.as_deref() == Some(run_id))
    }
}

/// A live PTY as a reloaded renderer needs to see it: enough to count it
/// against the shared session limit, to say what it is and where, and to
/// take it over.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalListing {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    /// The repository the session was opened for (its canonical root).
    pub repo: String,
    /// The agent CLI it runs, when it runs one (`claude`, `codex`, …).
    pub launcher: Option<String>,
    /// The task attempt it belongs to, when it is one.
    pub run_id: Option<String>,
    /// No view holds it: the page that started it was reloaded.
    pub detached: bool,
    /// Its terminal has closed (or it was told to stop) but the process has
    /// not been reaped: `tracks_run` still counts it, so a run stays "running"
    /// while nothing showed it. Listed so it can be seen and stopped, never
    /// shown again.
    #[serde(default)]
    pub ending: bool,
    /// Parent terminal session id when spawned via Option A child orchestration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Live or user-named session title observed via OSC 0/2 or the session ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional parent-scoped alias assigned at orchestrated spawn or grant time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Milliseconds since the session's child last wrote output (or since it
    /// started, if it never has). `None` when the engine holding the session
    /// cannot say (an older terminal host), which a reader must never treat as
    /// "quiet".
    #[serde(default)]
    pub quiet_ms: Option<u64>,
    /// The session is spared by batch closes, "Stop children", agent closes and
    /// the load governor. Never set by the host that holds the PTY: the app
    /// fills it from the session ledger in `list_sessions`, so a reloaded page
    /// can show the lock. Absent from the wire when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// The isolation the session runs under, as its spawn reported it
    /// (`TerminalSpawned::isolation`). Lets a page that did not start the
    /// session, or was reloaded since, say when that is less than the policy
    /// asked for. Absent for a session started without isolation, and from an
    /// older terminal host that does not report it: absent claims nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::EffectiveIsolation>,
}

/// Every session the terminal host (or non-Unix engine) still owns, live or
/// ending. Bounded by `MAX_PTY_SESSIONS`. `Err` when the host could not be
/// asked, which is not the same as holding nothing.
pub fn list_sessions(state: &TerminalSessions) -> Result<Vec<TerminalListing>, String> {
    let mut listed = {
        #[cfg(unix)]
        {
            state.host.list()?
        }
        #[cfg(not(unix))]
        {
            engine_list_sessions(&state.engine)?
        }
    };
    state.session_ledger().resolve_listing_metadata(&mut listed);
    for item in &mut listed {
        if let Some((parent, name, _labels)) = state.orchestration().listing_meta(&item.id) {
            if item.parent_session_id.is_none() {
                item.parent_session_id = parent;
            }
            if item.name.is_none() {
                item.name = name;
            }
        }
    }
    Ok(listed)
}

pub(in crate::terminal) fn engine_list_sessions(
    engine: &Engine,
) -> Result<Vec<TerminalListing>, String> {
    let guard = engine.lock_sessions();
    let mut listed: Vec<TerminalListing> = guard
        .values()
        .map(|s| {
            let osc_title = s
                .telemetry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .title
                .clone();
            TerminalListing {
                id: s.spawned.id.clone(),
                shell: s.spawned.shell.clone(),
                cwd: s.spawned.cwd.clone(),
                repo: s.repo.to_string_lossy().into_owned(),
                launcher: launcher_kind(&s.spawned.shell).map(str::to_owned),
                run_id: s.tracked_run.clone(),
                ending: s.dead.load(Ordering::Acquire),
                // An ending session has no view to show it in: it is only ever
                // listed, so it reads as detached.
                detached: s.flow.is_detached() || s.dead.load(Ordering::Acquire),
                parent_session_id: s.parent_session_id.clone(),
                title: s.child_title.clone().or(osc_title),
                name: None,
                quiet_ms: Some(clock_ms().saturating_sub(s.last_output_ms.load(Ordering::Relaxed))),
                protected: false,
                isolation: s.spawned.isolation.clone(),
            }
        })
        .collect();
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(listed)
}

/// Returns all currently active (non-ending) terminal session/lane IDs from the
/// authoritative host session registry, failing closed if the host cannot be queried.
pub fn active_container_lane_ids(state: &TerminalSessions) -> Result<Vec<String>, String> {
    list_sessions(state).map(|listed| {
        listed
            .into_iter()
            .filter(|s| !s.ending)
            .map(|s| s.id)
            .collect()
    })
}

/// The ids of the sessions still running, for a lifecycle record. Empty when
/// there is no host to ask (the same guard `mark_app_quit_sessions` uses) or it
/// cannot answer: the record then names no sessions rather than failing.
fn live_session_ids(state: &TerminalSessions) -> Vec<String> {
    if cfg!(unix) && state.host_pid().is_none() {
        return Vec::new();
    }
    list_sessions(state)
        .map(|listed| {
            listed
                .into_iter()
                .filter(|s| !s.ending)
                .map(|s| s.id)
                .collect()
        })
        .unwrap_or_default()
}

/// A webview's content process died, so its page is about to reload and detach
/// every session (`detach_all`). Recorded in the lifecycle log with the sessions
/// that were live, so a blank window and the sessions that outlived it can be
/// matched afterwards. Best effort: a host that cannot list records none.
pub fn record_webview_terminated(state: &TerminalSessions, label: &str, crashes: usize) {
    let ids = live_session_ids(state);
    state.session_ledger().record_lifecycle(
        "webview_terminated",
        serde_json::json!({ "label": label, "crashes_in_window": crashes, "session_ids": ids }),
    );
}

/// How many live sessions had a view attached and how many were detached, or
/// `None` when there is no host to ask or it cannot answer: unknown is not zero.
pub fn session_attachment_counts(state: &TerminalSessions) -> Option<(usize, usize)> {
    if cfg!(unix) && state.host_pid().is_none() {
        return None;
    }
    let listed = list_sessions(state).ok()?;
    let live = listed.iter().filter(|s| !s.ending);
    let (mut attached, mut detached) = (0, 0);
    for session in live {
        if session.detached {
            detached += 1;
        } else {
            attached += 1;
        }
    }
    Some((attached, detached))
}

/// Adds one evidence record about a webview termination to the lifecycle log
/// (`event` is `webview_terminated_context` or `webview_terminated_attribution`),
/// joined to [`record_webview_terminated`]'s by `label`.
pub fn record_webview_evidence(
    state: &TerminalSessions,
    event: &str,
    label: &str,
    mut evidence: serde_json::Value,
) {
    if let Some(map) = evidence.as_object_mut() {
        map.insert("label".into(), serde_json::json!(label));
    }
    state.session_ledger().record_lifecycle(event, evidence);
}

/// The page holding every session is being replaced (a webview reload).
/// Each live session stops waiting on that page's acknowledgements; none is
/// stopped. Returns how many were detached.
pub fn detach_all(state: &TerminalSessions) -> usize {
    #[cfg(unix)]
    {
        // The ids are read before the detach so the lifecycle log can say
        // which sessions a page reload left without a view.
        let ids = live_session_ids(state);
        // A count is all the caller logs; a host that could not be told has
        // already detached every view of an app whose page it cannot reach.
        let detached = state.host.detach_all().unwrap_or_else(|error| {
            log::warn!(target: "terminal", "the terminal host could not be told the page reloaded: {error}");
            0
        });
        let detached = detached + detach_all_remote(state);
        state.session_ledger().record_lifecycle(
            "page_reload_detach",
            serde_json::json!({ "detached": detached, "session_ids": ids }),
        );
        detached
    }
    #[cfg(not(unix))]
    {
        engine_detach_all(&state.engine) + detach_all_remote(state)
    }
}

/// Lets go of every runner session the replaced page showed, so a tab of the new
/// page can take it over. On a thread of its own: each is a call to its runner,
/// and the caller is the main thread.
fn detach_all_remote(state: &TerminalSessions) -> usize {
    let handles: Vec<_> = state
        .remote_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
        .map(|(_, handle)| handle)
        .collect();
    let count = handles.len();
    if count == 0 {
        return 0;
    }
    let started = crate::supervisor::spawn_one_of_many(
        "terminal-remote-detach",
        "runner terminal detach",
        move || {
            for handle in handles {
                if let Err(error) = handle.detach() {
                    log::warn!(target: "terminal", "a runner session could not be told its page went away: {error}");
                }
            }
        },
    );
    if let Err(error) = started {
        log::warn!(target: "terminal", "runner sessions were not detached: {error}");
    }
    count
}

pub(in crate::terminal) fn engine_detach_all(engine: &Engine) -> usize {
    let live: Vec<(Arc<OutputFlow>, Arc<Mutex<ring::Ring>>)> = engine
        .lock_sessions()
        .values()
        .filter(|session| !session.dead.load(Ordering::Acquire))
        .map(|session| (session.flow.clone(), session.ring.clone()))
        .collect();
    for (flow, ring) in &live {
        let_go(flow, ring);
    }
    live.len()
}

/// A window other than the main one closed, or its page is being replaced: the
/// sessions shown in it stop waiting on it and can be shown elsewhere; sessions
/// in other windows are untouched and none is stopped. Returns the ids detached.
/// Which window shows a session is its sink's ([`OutputSink::in_window`]).
pub fn detach_window_sessions(state: &TerminalSessions, window: &str) -> Vec<String> {
    #[cfg(unix)]
    let detached = state.host.detach_window(window);
    #[cfg(not(unix))]
    let detached = engine_detach_window(&state.engine, window);
    if !detached.is_empty() {
        state.session_ledger().record_lifecycle(
            "window_detach",
            serde_json::json!({ "label": window, "session_ids": detached }),
        );
    }
    detached
}

#[cfg(any(not(unix), test))]
fn engine_detach_window(engine: &Engine, window: &str) -> Vec<String> {
    let shown: Vec<(String, Arc<OutputFlow>, Arc<Mutex<ring::Ring>>)> = engine
        .lock_sessions()
        .iter()
        .filter(|(_, session)| {
            !session.dead.load(Ordering::Acquire)
                && !session.flow.is_detached()
                && session.output.current().is_in_window(window)
        })
        .map(|(id, session)| (id.clone(), session.flow.clone(), session.ring.clone()))
        .collect();
    shown
        .into_iter()
        .map(|(id, flow, ring)| {
            let_go(&flow, &ring);
            id
        })
        .collect()
}

/// The view holding a session is gone: its reader stops waiting on that view's
/// credit, and the ring marks where unseen output begins.
///
/// The flow first, outside the ring's lock: a reader waiting for credit holds
/// that lock, and only the detach wakes it. The mark is set only if the
/// session is still detached once the lock is had, because a view may have
/// taken it over in between.
fn let_go(flow: &OutputFlow, ring: &Mutex<ring::Ring>) {
    flow.detach();
    unseen(flow, ring);
}

/// [`let_go`] for a view that still holds the session and is being replaced:
/// its credit is kept as stale, because it can still repay it.
fn take_from(flow: &OutputFlow, ring: &Mutex<ring::Ring>) {
    flow.abandon();
    unseen(flow, ring);
}

fn unseen(flow: &OutputFlow, ring: &Mutex<ring::Ring>) {
    let mut ring = ring
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if flow.is_detached() {
        ring.detached();
    }
}

/// What a view taking a session over needs of it.
struct Takeover {
    flow: Arc<OutputFlow>,
    output: Arc<OutputSlot>,
    ring: Arc<Mutex<ring::Ring>>,
    events: Arc<dyn SessionEvents>,
    master: SharedMaster,
    spawned: TerminalSpawned,
    size_mark: Arc<ring::SizeMark>,
}

impl Takeover {
    fn of(session: &SessionEntry) -> Self {
        Self {
            flow: session.flow.clone(),
            output: session.output.clone(),
            ring: session.ring.clone(),
            events: session.events.clone(),
            master: session.master.clone(),
            spawned: session.spawned.clone(),
            size_mark: session.size_mark.clone(),
        }
    }

    /// Hands the session to `output` at `rows`×`cols`: the ring's newest bytes
    /// first, on the new view's fresh window, then everything the program
    /// prints from here on, then a resize nudge so a full-screen program also
    /// redraws itself. `forced` takes it from a view that still holds it.
    fn hand_to(
        self,
        output: OutputSink,
        rows: u16,
        cols: u16,
        forced: bool,
        stall: Duration,
    ) -> Result<TerminalSpawned, String> {
        if forced {
            take_from(&self.flow, &self.ring);
        } else if !self.flow.is_detached() {
            // Refused before the ring's lock, which a reader waiting on the
            // holding view's credit keeps for as long as it waits.
            return Err("This terminal is already shown in a tab.".into());
        }
        // Whether the new view is now shown everything the program has
        // printed (see `Nudge::Attach`).
        let mut replay_is_whole;
        {
            let mut ring = self
                .ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !self.flow.attach() {
                return Err("This terminal is already shown in a tab.".into());
            }
            // The new view's channel, before anything is sent to it: the
            // replay and the repaint are what it is shown first.
            self.output.replace(output);
            let replay = ring.attached();
            if replay.lost_while_detached > 0 {
                self.events.loss(TerminalLossPayload::skipped(
                    self.spawned.id.clone(),
                    ring::lost_notice(replay.lost_while_detached),
                ));
            }
            let sink = self.output.current();
            replay_is_whole = replay.complete && self.size_mark.all_drawn_at_current_size();
            // Without the queries in it (every one a view answers): each was
            // answered when it was printed, by the view shown it or by the
            // reader, and a view answering a replayed one would type a second
            // answer at the program (see `cursor_query`).
            let replayed = cursor_query::without_queries(&replay.bytes);
            for chunk in replayed.chunks(OUTPUT_CHUNK_BYTES) {
                // The ring is one window, and the window is fresh, so this
                // never waits; anything but Deliver means the view went away.
                match self.flow.reserve(chunk.len(), stall) {
                    Ok(Route::Deliver | Route::Resume) => {
                        if sink.bytes(&self.spawned.id, chunk).is_err() {
                            self.flow.shed(chunk.len());
                            replay_is_whole = false;
                            break;
                        }
                    }
                    Ok(Route::Hold | Route::Shed { .. }) | Err(_) => {
                        replay_is_whole = false;
                        break;
                    }
                }
            }
        }
        let changed_size = repaint(
            &self.master,
            &program_label(&self.spawned.shell),
            rows,
            cols,
            Nudge::Attach { replay_is_whole },
        );
        // What the ring holds was drawn at the size the PTY had until now.
        if changed_size {
            self.size_mark
                .note_resize(bounded_pty_size(rows, cols).cols);
        }
        Ok(self.spawned)
    }
}

/// The one view holding this session has gone without closing it — a tab
/// unmounted by anything other than its Close. The process keeps running,
/// undelivered, until a view takes it over (`attach_session`) or the user
/// stops it. Returns whether it was live and is now detached; an id that has
/// already ended is not an error, there is simply nothing left to keep.
pub fn detach_session(state: &TerminalSessions, session_id: &str) -> Result<bool, String> {
    if let Some(remote) = state.unregister_remote_session(session_id) {
        let detached = remote.detach()?;
        state.session_ledger().record_lifecycle(
            "detach",
            serde_json::json!({ "session_id": session_id, "was_live": detached }),
        );
        return Ok(detached);
    }
    #[cfg(unix)]
    {
        let detached = state.host.detach(session_id)?;
        state.session_ledger().record_lifecycle(
            "detach",
            serde_json::json!({ "session_id": session_id, "was_live": detached }),
        );
        Ok(detached)
    }
    #[cfg(not(unix))]
    {
        engine_detach_session(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_detach_session(
    engine: &Engine,
    session_id: &str,
) -> Result<bool, String> {
    let Some((flow, ring)) = engine
        .lock_sessions()
        .get(session_id)
        .filter(|s| !s.dead.load(Ordering::Acquire))
        .map(|s| (s.flow.clone(), s.ring.clone()))
    else {
        return Ok(false);
    };
    let_go(&flow, &ring);
    log::info!(target: "terminal", "terminal view went away; session detached and left running");
    Ok(true)
}

/// Hands a detached session to a new view at that view's size.
///
/// Refused for a session a view still holds: two views of one PTY would both
/// paint and both acknowledge. The new view is sent the session's newest
/// output (its ring) first, so a shell prompt, a test run or `tail -f` comes
/// back as it was, and is told when output printed while it was away is no
/// longer kept. The size is then set twice, the first time one column off,
/// because a resize to the size a process already has sends no `SIGWINCH`:
/// without the change a full-screen program (Claude Code, an editor) would not
/// redraw over the replay until the next keypress.
pub fn attach_session(
    state: &TerminalSessions,
    session_id: &str,
    rows: u16,
    cols: u16,
    output: OutputSink,
) -> Result<TerminalSpawned, String> {
    #[cfg(unix)]
    {
        let out = state.host.attach(session_id, rows, cols, output);
        if out.is_ok() {
            state.orchestration.resize(session_id, rows, cols);
        }
        state.session_ledger().record_lifecycle(
            "attach",
            serde_json::json!({
                "session_id": session_id,
                "ok": out.is_ok(),
                "error": out.as_ref().err(),
            }),
        );
        out
    }
    #[cfg(not(unix))]
    {
        engine_attach_session(&state.engine, session_id, rows, cols, output)
    }
}

pub(in crate::terminal) fn engine_attach_session(
    engine: &Engine,
    session_id: &str,
    rows: u16,
    cols: u16,
    output: OutputSink,
) -> Result<TerminalSpawned, String> {
    let (takeover, entry_rows, entry_cols) = engine
        .lock_sessions()
        .get(session_id)
        .filter(|s| !s.dead.load(Ordering::Acquire))
        .map(|s| (Takeover::of(s), s.rows.clone(), s.cols.clone()))
        .ok_or_else(|| format!("Terminal session '{session_id}' has ended"))?;
    let out = takeover.hand_to(output, rows, cols, false, engine.output_stall());
    if out.is_ok() {
        let size = bounded_pty_size(rows, cols);
        entry_rows.store(size.rows, Ordering::Release);
        entry_cols.store(size.cols, Ordering::Release);
        engine.orchestration.resize(session_id, rows, cols);
    }
    out
}

/// The live tracked task session of `run_id`, which repairs a lost launch
/// response without issuing another process. The binding is created by the
/// PTY host, never supplied by storage.
///
/// Taken over by the calling view's channel, whether the page that held it was
/// reloaded or the launch response was lost in the same page.
pub(crate) fn attach_tracked_session(
    state: &TerminalSessions,
    run_id: &str,
    rows: u16,
    cols: u16,
    output: OutputSink,
) -> Option<TerminalSpawned> {
    #[cfg(unix)]
    {
        state.host.attach_tracked(run_id, rows, cols, output)
    }
    #[cfg(not(unix))]
    {
        engine_attach_tracked_session(&state.engine, run_id, rows, cols, output)
    }
}

pub(in crate::terminal) fn engine_attach_tracked_session(
    engine: &Engine,
    run_id: &str,
    rows: u16,
    cols: u16,
    output: OutputSink,
) -> Option<TerminalSpawned> {
    let (takeover, session_id, entry_rows, entry_cols) = engine
        .lock_sessions()
        .values()
        .find(|s| s.tracked_run.as_deref() == Some(run_id) && !s.dead.load(Ordering::Acquire))
        .map(|s| {
            (
                Takeover::of(s),
                s.spawned.id.clone(),
                s.rows.clone(),
                s.cols.clone(),
            )
        })?;
    // The caller brings its own channel, so even a session a view still holds
    // is taken over: the channel the lost launch response went with belongs to
    // a call that never learned this session's id, and what it was sent will
    // never be shown or repaid. A fresh window, the ring and a repaint are what
    // a view that starts here needs.
    let spawned = takeover
        .hand_to(output, rows, cols, true, engine.output_stall())
        .inspect_err(|error| log::warn!(target: "terminal", "a task terminal could not be taken over: {error}"))
        .ok()?;
    let size = bounded_pty_size(rows, cols);
    entry_rows.store(size.rows, Ordering::Release);
    entry_cols.store(size.cols, Ordering::Release);
    engine.orchestration.resize(&session_id, rows, cols);
    Some(spawned)
}

/// Has the program redraw at the size it already has: what a view that
/// skipped output needs to show the screen as it is.
fn repaint_current(master: &SharedMaster, program: &str) {
    let size = {
        let held = master
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A closed terminal has no screen left to redraw.
        let Some(open) = held.as_ref() else {
            return;
        };
        open.get_size()
    };
    match size {
        Ok(size) => {
            repaint(master, program, size.rows, size.cols, Nudge::Resume);
        }
        Err(error) => {
            log::warn!(target: "terminal", "could not read a terminal's size to repaint it: {error}")
        }
    }
}

/// Why a program is asked to redraw, which decides whether it must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nudge {
    /// A view took the session over and was shown its ring. When that ring
    /// is every byte the program ever printed (`replay_is_whole`), replaying
    /// it rebuilds the screen exactly, and a PTY that is already the size
    /// the view asked for needs no `SIGWINCH` to redraw it: the program
    /// repainting over a correct screen is the flicker.
    Attach { replay_is_whole: bool },
    /// Output was shed while the view fell behind, and what it missed is not
    /// in the screen it has. Always redrawn.
    Resume,
}

impl Nudge {
    fn cause(self) -> &'static str {
        match self {
            Nudge::Attach { .. } => "attach",
            Nudge::Resume => "resume",
        }
    }

    /// Whether the redraw can be left out, given the PTY's size now and the
    /// size asked for.
    fn is_redundant(self, current: Option<(u16, u16)>, target: PtySize) -> bool {
        match self {
            Nudge::Attach { replay_is_whole } => {
                replay_is_whole && current == Some((target.rows, target.cols))
            }
            Nudge::Resume => false,
        }
    }
}

/// The program's file name, for log lines: not its path, and never the
/// session's id (see `log_sites_do_not_interpolate_session_identifiers`).
fn program_label(shell: &str) -> String {
    std::path::Path::new(shell).file_name().map_or_else(
        || "shell".to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Returns whether the PTY now has a different size from the one it had.
fn repaint(master: &SharedMaster, program: &str, rows: u16, cols: u16, why: Nudge) -> bool {
    let target = bounded_pty_size(rows, cols);
    let nudge = bounded_pty_size(rows, if target.cols > 1 { target.cols - 1 } else { 2 });
    let held = master
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(master) = held.as_ref() else {
        return false;
    };
    let current = master.get_size().ok().map(|size| (size.rows, size.cols));
    if why.is_redundant(current, target) {
        log::info!(
            target: "terminal",
            "{program} terminal: resize nudge skipped ({}): the replay is the whole output and the size is unchanged ({}x{})",
            why.cause(),
            target.cols,
            target.rows
        );
        return false;
    }
    log::info!(
        target: "terminal",
        "{program} terminal: resize nudge ({}) {}x{} -> {}x{} -> {}x{}",
        why.cause(),
        current.map_or(0, |(_, cols)| cols),
        current.map_or(0, |(rows, _)| rows),
        nudge.cols,
        nudge.rows,
        target.cols,
        target.rows
    );
    for size in [nudge, target] {
        if let Err(error) = master.resize(size) {
            log::warn!(target: "terminal", "could not resize a reattached terminal: {error}");
        }
    }
    current != Some((target.rows, target.cols))
}

/// Starts a task attempt's agent in its recorded working directory: the
/// checkout's root is what is validated and trusted, and the PTY starts in
/// the directory inside it — a subdirectory when the attempt was prepared
/// for one.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub(crate) fn spawn_tracked_session_isolated<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    cwd: &str,
    rows: u16,
    cols: u16,
    launcher: session_identity::Launcher,
    program: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    observer: Arc<dyn SessionObserver>,
    isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app,
        state.incidents.clone(),
        state.session_ledger.clone(),
    ));
    spawn_at_with_isolation(
        state,
        Place::Task {
            cwd: cwd.to_owned(),
        },
        rows,
        cols,
        Some(program),
        Some(args),
        env,
        output,
        events,
        Some(observer),
        None,
        session_ledger::SpawnHints {
            launcher: Some(launcher),
            ..Default::default()
        },
        isolation,
    )
}

/// Where a session starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Place {
    /// `start_dir` (relative, `None` for the root) inside the repository
    /// `repo_path`.
    Repo {
        repo_path: String,
        start_dir: Option<String>,
    },
    /// A task attempt's recorded working directory: its checkout's root is
    /// what is validated and trusted.
    Task { cwd: String },
}

impl Place {
    /// The canonical repository and the directory inside it to start in,
    /// checked the way every spawn is: a git work tree, and a start directory
    /// that resolves inside it.
    fn resolve(&self) -> Result<(std::path::PathBuf, std::path::PathBuf), CommandError> {
        let (root, start_dir) = match self {
            Place::Repo {
                repo_path,
                start_dir,
            } => (repo_path.clone(), start_dir.clone()),
            Place::Task { cwd } => task_start(cwd)?,
        };
        let repo = validate_repo(&root)?;
        let start = resolve_start_dir(&repo, start_dir.as_deref())?;
        Ok((repo, start))
    }
}

/// One request to start a session: everything the engine needs, and nothing
/// it could only find in the app. Crosses the host socket as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    /// Minted by the app (`next_session_id`), so a run's claim can name the
    /// session before the process exists.
    pub session_id: String,
    pub place: Place,
    pub rows: u16,
    pub cols: u16,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    /// The task run this session belongs to.
    pub run_id: Option<String>,
    /// Option A parent session id when spawned as an orchestrated child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Logical launcher (`shell`, `claude`, `agy`, …) recorded for orchestrated children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_launcher: Option<String>,
    /// Optional human title recorded for orchestrated children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    /// RAM-only SHA-256 hex digest of `GITPULSE_SESSION_TOKEN` so `gitpulse-ptyd`
    /// can restore caller authentication across app restarts without ever
    /// persisting raw capability tokens to disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash_hex: Option<String>,
    /// Optional runtime isolation specification (`Native` / `Contained` / `Container`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
}

/// Writes `payload` to the program on the session's input lane, as the
/// terminal's own reply to something the program asked (an OSC 7501 probe, a
/// cursor-position request), never as typing. A full lane drops the reply and
/// says so. A session that is closing gets nothing, unless `when_closing`
/// says its console cannot close without the reply; only ConPTY's can wait on
/// one, so on Unix a closing session gets nothing either way.
fn reply_to_program(
    lane: &Executor,
    writer: &Arc<Mutex<Box<dyn Write + Send>>>,
    dead: &Arc<AtomicBool>,
    operation: &'static str,
    payload: Vec<u8>,
    when_closing: WhenClosing,
) {
    let writer = writer.clone();
    let dead = dead.clone();
    let queued = lane.spawn(operation, move || {
        let closing = dead.load(Ordering::Acquire);
        if closing && (when_closing == WhenClosing::Dropped || cfg!(unix)) {
            return Ok(());
        }
        #[cfg(unix)]
        {
            input::write(&writer, &dead, &payload)
        }
        #[cfg(not(unix))]
        {
            if let Ok(mut guard) = writer.lock() {
                let _ = guard.write_all(&payload);
                let _ = guard.flush();
            }
            Ok(())
        }
    });
    if let Err(error) = queued {
        log::warn!(target: "terminal", "a terminal reply ({operation}) was not written: {error}");
    }
}

/// Answers, just before a session's console closes, the cursor-position
/// requests a view was shown that the program may still be waiting on (see
/// `cursor_query::ConsoleWait`): conhost cannot close while it waits. Written
/// here, on the closing thread, before the close and not queued behind it, so
/// a full or stopped input lane cannot lose it. The writer is waited for at
/// most [`CLOSE_ANSWER_WAIT`]: a write stuck on a console that reads nothing
/// must not hold the close as well (one waiting on the answer reads its input,
/// so the writer is free). Returns how many it answered: none when it gave up.
#[cfg_attr(not(windows), allow(dead_code))]
fn answer_before_close(
    wait: &cursor_query::ConsoleWait,
    writer: &Mutex<Box<dyn Write + Send>>,
) -> usize {
    let requests = wait.close();
    let Some(report) = cursor_query::report_for(requests) else {
        return 0;
    };
    let Ok(mut writer) = lock_within(writer, CLOSE_ANSWER_WAIT) else {
        log::warn!(
            target: "terminal",
            "a terminal's console may not close: its input was busy for {}ms, so its cursor report was not written",
            CLOSE_ANSWER_WAIT.as_millis()
        );
        return 0;
    };
    match writer.write_all(&report).and_then(|()| writer.flush()) {
        Ok(()) => requests,
        Err(error) => {
            log::warn!(target: "terminal", "a terminal's console may not close: its cursor report was not written: {error}");
            0
        }
    }
}

/// How long [`answer_before_close`] waits for a session's writer.
const CLOSE_ANSWER_WAIT: Duration = Duration::from_secs(1);

/// Whether [`reply_to_program`] still writes once its session is closing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WhenClosing {
    /// Not written: nothing is waiting on it for the session to end.
    Dropped,
    /// Written (on Windows): the console cannot close until it has it.
    Written,
}

/// One session's lanes: its keystrokes and its resizes, each one thread in
/// order. The engine's, and the app's in front of a terminal host, so a full
/// queue and a dropped call behave the same on both backends.
pub(crate) fn session_lanes() -> (Executor, Executor) {
    (
        Executor::new("input", 1, INPUT_QUEUE_CAPACITY, LANE_IDLE),
        Executor::new("geometry", 1, GEOMETRY_QUEUE_CAPACITY, LANE_IDLE),
    )
}

/// A new session id: `term-<this process's pid>-<counter>`. Unique for the
/// life of this process, and across its restarts because the pid changes.
pub(crate) fn next_session_id() -> String {
    let count = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("term-{}-{:x}", std::process::id(), count)
}

/// Whether `id` is one [`next_session_id`] could have minted or a deterministic
/// remote runner session id (`wl-<16 lowercase hex>`). The host takes ids from
/// the app; one it could not have made is refused, not stored.
pub(crate) fn is_session_id(id: &str) -> bool {
    if let Some(sid) = id.strip_prefix(crate::runner::wire::TMUX_SESSION_PREFIX) {
        return crate::runner::wire::is_session_id(sid);
    }
    let Some(rest) = id.strip_prefix("term-") else {
        return false;
    };
    let Some((pid, count)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.len() <= 10
        && pid.bytes().all(|b| b.is_ascii_digit())
        && !count.is_empty()
        && count.len() <= 16
        && count
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
fn spawn_session_inner<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    observer: Option<Arc<dyn SessionObserver>>,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_with_hints(
        app,
        state,
        repo_path,
        start_dir,
        rows,
        cols,
        program,
        args,
        env,
        output,
        observer,
        session_ledger::SpawnHints::default(),
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
fn spawn_session_with_hints<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    observer: Option<Arc<dyn SessionObserver>>,
    hints: session_ledger::SpawnHints,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_with_isolation(
        app, state, repo_path, start_dir, rows, cols, program, args, env, output, observer, hints,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
fn spawn_session_with_isolation<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    observer: Option<Arc<dyn SessionObserver>>,
    hints: session_ledger::SpawnHints,
    isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app,
        state.incidents.clone(),
        state.session_ledger.clone(),
    ));
    spawn_at_with_isolation(
        state,
        Place::Repo {
            repo_path: repo_path.to_owned(),
            start_dir: start_dir.map(str::to_owned),
        },
        rows,
        cols,
        program,
        args,
        env,
        output,
        events,
        observer,
        None,
        hints,
        isolation,
    )
}

/// The app's side of every spawn, whichever backend holds the PTY: the checks
/// that need this process (the load governor's override is held here), the
/// session id, the per-session capability token (`GITPULSE_SESSION_TOKEN`) and
/// Option A lineage registration, and the ledger record once the session exists.
/// `isolation` carries the posture the session runs under, `None` for a native
/// spawn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_at_with_isolation(
    state: &TerminalSessions,
    place: Place,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    events: Arc<dyn SessionEvents>,
    observer: Option<Arc<dyn SessionObserver>>,
    orchestrated: Option<orchestrate::ChildSpawnMeta>,
    hints: session_ledger::SpawnHints,
    isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    let token = orchestrate::mint_session_token()?;
    let token_hash_hex = orchestrate::token_hash_hex(&token)?;
    let mut env_with_token = env.unwrap_or_default();
    env_with_token.retain(|k, _| {
        !k.eq_ignore_ascii_case(orchestrate::SESSION_TOKEN_ENV)
            && !k.eq_ignore_ascii_case(orchestrate::LEGACY_SESSION_TOKEN_ENV)
    });
    env_with_token.insert(orchestrate::SESSION_TOKEN_ENV.to_owned(), token.clone());
    env_with_token.insert(
        orchestrate::LEGACY_SESSION_TOKEN_ENV.to_owned(),
        token.clone(),
    );
    let env = Some(env_with_token);

    validate_pty_options(program.as_deref(), args.as_deref(), env.as_ref())?;
    let (repo, start) = place.resolve()?;
    if let Some(resumes) = &hints.resumes {
        refuse_running_elsewhere(state, resumes).map_err(CommandError::plain)?;
    }
    // An agent CLI or any orchestrated child is a launch the load governor may
    // refuse under severe memory pressure; the user's own interactive shell
    // (no program and not orchestrated) is never gated.
    if program.as_deref().is_some_and(|p| !p.trim().is_empty()) || orchestrated.is_some() {
        crate::sysload::admit(crate::sysload::Site::PtySpawn, &repo.to_string_lossy())
            .map_err(|refused| refused.message())?;
    }
    let session_id = next_session_id();
    // The session's identity is minted here, once. Its launcher comes from the
    // caller (the hints, or the orchestrated child's own record), never from
    // the program's file name: an ssh tab for a remote agent is that agent, and
    // a program called `claude` that the caller started as a shell is a shell.
    let identity = mint_identity(
        &state.orchestration,
        &session_id,
        &hints,
        orchestrated.as_ref(),
    )?;
    let launcher_label = identity.launcher.as_str();
    // The ledger's row reopens as a local agent, so a session that does not run
    // on this Mac keeps the row it always had (a shell) until `v: 2` rows can
    // say where it ran (spec 004 T-15).
    let row_launcher = match identity.placement {
        session_identity::Placement::Local => launcher_label,
        session_identity::Placement::Ssh { .. } => session_identity::Launcher::Shell.as_str(),
    }
    .to_owned();
    // The ledger names the repository as the caller gave it, the same string
    // a reopen sends back; a task attempt has only its checkout.
    let (row_repo, row_start) = match &place {
        Place::Repo {
            repo_path,
            start_dir,
        } => (repo_path.clone(), start_dir.clone()),
        Place::Task { .. } => (repo.to_string_lossy().into_owned(), None),
    };
    let (parent_session_id, child_launcher, child_title) = match &orchestrated {
        Some(meta) => (
            Some(meta.parent_session_id.clone()),
            Some(meta.launcher.clone()),
            meta.title.clone(),
        ),
        None => (None, None, None),
    };
    let posture = isolation
        .as_ref()
        .map_or(crate::isolation::policy::IsolationPosture::Native, |spec| {
            spec.posture
        });
    state.orchestration.register_session(
        &session_id,
        &token,
        &repo,
        &start,
        launcher_label,
        rows,
        cols,
        new_shared_telemetry(),
        orchestrated,
    )?;
    state.orchestration.bind_identity(&session_id, identity);
    state
        .orchestration
        .set_session_isolation_posture(&session_id, posture);
    state.orchestration.set_session_launch_mode(
        &session_id,
        hints.launch_mode.clone().or_else(|| hints.mode.clone()),
    );

    let request = SpawnRequest {
        session_id: session_id.clone(),
        place,
        rows,
        cols,
        program,
        args,
        env,
        run_id: observer.as_ref().map(|o| o.run_id().to_owned()),
        parent_session_id,
        child_launcher,
        child_title,
        token_hash_hex: Some(token_hash_hex),
        isolation,
    };
    let ledger = (
        request
            .program
            .clone()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(default_shell),
        request.args.clone(),
    );
    let recorded_events = events.clone();
    let parent_terminal = request.parent_session_id.clone();
    #[cfg(unix)]
    let started_res = state
        .host
        .spawn(events, request, output, observer)
        .map_err(CommandError::from);
    #[cfg(not(unix))]
    let started_res = start_session_with(
        &state.engine,
        request,
        output,
        events,
        observer,
        &hints.scrub_env,
    );

    let started = match started_res {
        Ok(started) => started,
        Err(error) => {
            state.orchestration.remove_aborted(&session_id);
            return Err(error);
        }
    };
    if started.reports_prompts {
        state.orchestration.note_host_reports_prompts(&session_id);
    }
    let spawned = started.spawned;
    // The ledger entry resolves the repository's address and task binding
    // (git) and appends (a lock another writer may hold), and none of it can
    // change what the caller is told: spawn used to wait on all of it, and a
    // renderer watchdog then killed the new session for being slow to start.
    // Done beside the session, never in front of it.
    record_session_spawn(
        repo.to_string_lossy().into_owned(),
        ledger.0,
        spawned.id.clone(),
        ledger.1,
        agent_launcher(&spawned.shell).is_some(),
        parent_terminal
            .clone()
            .map(|parent| (parent, launcher_label.to_owned())),
    );
    let parent_row_id = parent_terminal
        .as_deref()
        .and_then(|parent| state.session_ledger.row_id_for_terminal(parent));
    state
        .session_ledger
        .record_spawn(session_ledger::NewSessionRow {
            terminal_id: spawned.id.clone(),
            launcher: row_launcher,
            native_id: hints.native_id,
            repo_path: row_repo,
            start_dir: row_start,
            cwd: spawned.cwd.clone(),
            mode: hints.mode,
            reopen_row_id: hints.reopen_row_id,
            parent_row_id,
        });
    recorded_events.session_recorded();
    Ok(spawned)
}

/// Mints the identity of a session that is about to spawn (spec 004 T-14).
///
/// An orchestrated child inherits its parent's placement exactly, can only
/// narrow its isolation and egress, and cannot have a better gate than its
/// parent: a parent whose identity is known decides, and one that is not (a
/// session restored from the terminal host carries none until T-15) leaves the
/// child to be minted from its own hints, as a session on this Mac.
fn mint_identity(
    orchestration: &orchestrate::OrchestrationRegistry,
    session_id: &str,
    hints: &session_ledger::SpawnHints,
    orchestrated: Option<&orchestrate::ChildSpawnMeta>,
) -> Result<session_identity::SessionIdentity, CommandError> {
    use session_identity::{Launcher, Placement, SessionIdentity};
    let minted_at = clock_ms();
    match orchestrated {
        Some(meta) => {
            let launcher = Launcher::from_name(&meta.launcher).ok_or_else(|| {
                CommandError::plain(format!("'{}' is not a launcher", meta.launcher))
            })?;
            Ok(match orchestration.identity_of(&meta.parent_session_id) {
                Some(parent) => {
                    let gate = launch_gate(launcher, &parent.placement);
                    SessionIdentity::child_of(&parent, session_id, launcher, gate, minted_at)
                }
                None => SessionIdentity::mint(
                    session_id,
                    launcher,
                    Placement::Local,
                    launch_gate(launcher, &Placement::Local),
                    minted_at,
                ),
            })
        }
        None => {
            let launcher = hints.launcher.unwrap_or(Launcher::Shell);
            let placement = hints.placement.clone().unwrap_or(Placement::Local);
            let gate = launch_gate(launcher, &placement);
            Ok(SessionIdentity::mint(
                session_id, launcher, placement, gate, minted_at,
            ))
        }
    }
}

/// The gate Waylode can vouch for at spawn. Local Claude runs behind the
/// advisory command gate; everything else has none, and a remote host has none
/// until the remote gate exists (the weaker value until evidence says more).
fn launch_gate(
    launcher: session_identity::Launcher,
    placement: &session_identity::Placement,
) -> session_identity::Gate {
    use session_identity::{Gate, Launcher, Placement};
    match (launcher, placement) {
        (Launcher::Claude, Placement::Local) => Gate::Advisory,
        _ => Gate::None,
    }
}

/// Starts one session in `engine`. Everything here runs where the PTY will live
/// — the repository and trust checks, the fork, the reader — so the checks hold
/// for the process that forks.
#[allow(dead_code)]
pub(in crate::terminal) fn engine_start_session(
    engine: &Engine,
    request: SpawnRequest,
    output: OutputSink,
    events: Arc<dyn SessionEvents>,
    observer: Option<Arc<dyn SessionObserver>>,
) -> Result<Started, CommandError> {
    start_session_with(engine, request, output, events, observer, &[])
}

/// [`engine_start_session`] for a session nobody observes: the terminal host's.
/// Its own instantiation, so no observer call is compiled into it (see
/// [`NoObserver`]).
#[cfg(unix)]
pub(in crate::terminal) fn engine_start_unobserved(
    engine: &Engine,
    request: SpawnRequest,
    output: OutputSink,
    events: Arc<dyn SessionEvents>,
) -> Result<Started, CommandError> {
    start_session_with::<NoObserver>(engine, request, output, events, None, &[])
}

fn start_session_with<O: SessionObserver + ?Sized + 'static>(
    engine: &Engine,
    request: SpawnRequest,
    output: OutputSink,
    events: Arc<dyn SessionEvents>,
    observer: Option<Arc<O>>,
    scrub_env: &[String],
) -> Result<Started, CommandError> {
    let SpawnRequest {
        session_id,
        place,
        rows,
        cols,
        program,
        args,
        env,
        run_id,
        parent_session_id,
        child_launcher,
        child_title,
        token_hash_hex,
        isolation,
    } = request;
    if !is_session_id(&session_id) {
        return Err("Invalid terminal session id".into());
    }
    if parent_session_id.as_deref().is_some_and(|pid| {
        !is_session_id(pid) && !crate::terminal::orchestrate::is_valid_external_caller_id(pid)
    }) {
        return Err("Invalid parent terminal session id".into());
    }
    if token_hash_hex.as_deref().is_some_and(|hex| {
        hex.len() != 64
            || !hex
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }) {
        return Err("Invalid terminal session token digest".into());
    }
    if run_id.as_deref().is_some_and(|id| {
        id.is_empty() || id.len() > 128 || !id.chars().all(|c| c.is_ascii_graphic())
    }) {
        return Err("Invalid task run id".into());
    }
    validate_pty_options(program.as_deref(), args.as_deref(), env.as_ref())?;
    let (repo, start) = place.resolve()?;
    if engine.lock_sessions().contains_key(&session_id) {
        return Err(format!("Terminal session '{session_id}' already exists").into());
    }
    let reservation = reserve_session(engine)?;
    let pty_system = native_pty_system();
    let size = bounded_pty_size(rows, cols);
    // `openpty` sets `FD_CLOEXEC` on the master and slave in two `fcntl` calls
    // after the descriptors exist, and `spawn_command` below forks. Both halves
    // of `procguard`'s inheritance race live in this function, and the shell
    // this starts is the longest-lived thief the app has: a stolen `git` pipe
    // end is held for the whole session rather than the next millisecond.
    let pair = crate::procguard::with_inheritance_lock(|| pty_system.openpty(size))
        .map_err(|e| format!("Failed to open PTY: {e}"))?;

    let requested = program.filter(|p| !p.trim().is_empty());
    // A caller-supplied program is an agent CLI (`claude`, `codex`, …); no
    // program means the user's own shell, and only that starts as a login
    // shell.
    let is_default_shell = requested.is_none();
    // The host starts the shell on a thread of its own, where `START_UP_AS` is
    // not set, so a test's shell travels in the request like its home does.
    #[cfg(all(test, unix))]
    let requested = requested.or_else(|| env.as_ref()?.get("SHELL").cloned());
    let shell = requested.unwrap_or_else(default_shell);
    let inner_pty = build_pty_command(
        &shell,
        is_default_shell,
        args.as_deref(),
        env.as_ref(),
        &start,
        &PtyEnv::from_process(),
    );
    let resolved = inner_pty.resolved;
    let isolation_posture = isolation
        .as_ref()
        .map_or(crate::isolation::policy::IsolationPosture::Native, |spec| {
            spec.posture
        });
    let mut container_lane: Option<Arc<ContainerLaneGuard>> = None;
    let mut os_sandbox_proxy: Option<Arc<ProxyThreadGuard>> = None;
    #[cfg(target_os = "linux")]
    let mut os_sandbox_slirp: Option<Arc<crate::isolation::os_sandbox::Slirp4netnsGuard>> = None;
    #[cfg(target_os = "linux")]
    let mut slirp_pending: Option<(
        crate::isolation::os_sandbox::BwrapSlirpPipes,
        crate::isolation::policy::IsolationSpawnSpec,
    )> = None;
    let mut os_sandbox_signing_broker: Option<Arc<ProxyThreadGuard>> = None;
    // What a session that asked to sign and cannot starts with.
    let mut signing_notice: Option<String> = None;
    // Judged from the spec as launched: the OS sandbox branch replaces it once
    // it knows the proxy it started (and on Linux, after slirp4netns is verified).
    let mut effective_isolation = isolation
        .as_ref()
        .map(crate::isolation::policy::IsolationSpawnSpec::effective);
    let mut cmd = if let Some(ref spec) = isolation {
        if spec.owner.is_waylode_os_sandbox() {
            // ONLY Waylode-owned OS sandbox targets (`grok` / raw shells) wrap here;
            // provider-owned sandboxes (`codex`, `claude`, `agy`) never double-sandbox.
            let mut effective_spec = spec.clone();
            let mut proxy_url_override: Option<String> = None;
            // Only the Linux bwrap Unix-bridge branch sets the token.
            #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
            let mut proxy_bridge_token: Option<String> = None;
            if effective_spec.starts_egress_proxy() {
                let secrets = collect_proxy_secrets(&effective_spec.egress, env.as_ref());
                let proxy_auth_token = crate::terminal::orchestrate::mint_session_token()?;
                #[cfg(target_os = "linux")]
                let started_unix_bridge = if effective_spec.owner
                    == crate::isolation::policy::SandboxOwner::WaylodeBwrap
                    && effective_spec.egress.mode == crate::isolation::policy::EgressMode::Allowlist
                {
                    let proxy = spawn_egress_proxy_unix_thread(
                        effective_spec.egress.clone(),
                        secrets.clone(),
                        proxy_auth_token.clone(),
                    )
                    .map_err(CommandError::plain)?;
                    effective_spec.egress_proxy_bridge_socket =
                        Some(proxy.socket_path.to_string_lossy().into_owned());
                    proxy_bridge_token = Some(proxy_auth_token.clone());
                    os_sandbox_proxy = Some(Arc::new(ProxyThreadGuard::new_with_cleanup(
                        proxy.shutdown,
                        Some(proxy.socket_dir),
                    )));
                    true
                } else {
                    false
                };
                #[cfg(not(target_os = "linux"))]
                let started_unix_bridge = false;
                if !started_unix_bridge {
                    let proxy = spawn_egress_proxy_thread(
                        effective_spec.egress.clone(),
                        secrets,
                        proxy_auth_token.clone(),
                    )
                    .map_err(CommandError::plain)?;
                    proxy_url_override =
                        Some(format!("http://waylode:{proxy_auth_token}@{}", proxy.addr));
                    effective_spec.egress_proxy_addr = Some(proxy.addr);
                    os_sandbox_proxy = Some(Arc::new(ProxyThreadGuard::new(proxy.shutdown)));
                }
            }
            let mut signing_env: Vec<(String, String)> = Vec::new();
            let signer = if effective_spec.scoped_git_signing {
                match saved_session_signing(&effective_spec) {
                    SessionSigning::Ready(signer) => Some(signer),
                    SessionSigning::Off => {
                        effective_spec.scoped_git_signing = false;
                        None
                    }
                    SessionSigning::Unusable(why) => {
                        // The flag stays, so nothing turns signing off.
                        let sentence = session_notice(&why);
                        let lane_id = effective_spec.lane_id.as_deref().unwrap_or(&session_id);
                        let program = crate::isolation::git_signing_broker::write_refusing_signer(
                            &crate::isolation::git_boundary::default_container_lane_root(&format!(
                                "sign-{lane_id}"
                            )),
                            &sentence,
                        )
                        .map_err(CommandError::plain)?;
                        signing_env = crate::isolation::git_signing_broker::refusing_signer_env(
                            &program.to_string_lossy(),
                        );
                        signing_notice = Some(sentence);
                        None
                    }
                }
            } else {
                None
            };
            if let Some(host_signer) = signer {
                let lane_id = effective_spec
                    .lane_id
                    .clone()
                    .unwrap_or_else(|| session_id.clone());
                let signing_token = crate::terminal::orchestrate::mint_session_token()?;
                let helper_bin = resolve_signing_helper_binary().map_err(CommandError::plain)?;
                let signing_dir = crate::isolation::git_boundary::default_container_lane_root(
                    &format!("sign-{lane_id}"),
                );
                let wrapper_path =
                    crate::isolation::git_signing_broker::write_lane_signing_wrapper(
                        &signing_dir,
                        &helper_bin,
                    )
                    .map_err(CommandError::plain)?;
                let sock_path = signing_dir.join("broker.sock");
                let broker = spawn_signing_broker_thread(
                    crate::isolation::git_signing_broker::SigningBrokerConfig {
                        lane_id,
                        lane_repo_dir: Some(repo.clone()),
                        auth_token: signing_token.clone(),
                        signer: host_signer,
                        audit: crate::isolation::effective::global_signing_audit_log().clone(),
                    },
                    Some(sock_path),
                )
                .map_err(CommandError::plain)?;
                effective_spec.signing_broker_endpoint = Some(broker.endpoint.clone());
                signing_env = crate::isolation::git_signing_broker::signing_lane_env(
                    &broker.endpoint,
                    &signing_token,
                    broker.format,
                    &wrapper_path,
                );
                os_sandbox_signing_broker = Some(Arc::new(ProxyThreadGuard::new(broker.shutdown)));
            }
            effective_isolation = Some(effective_spec.effective());
            #[cfg(target_os = "linux")]
            let (info_fd, block_fd) =
                if crate::isolation::os_sandbox::requires_slirp4netns(&effective_spec) {
                    let pipes = crate::isolation::os_sandbox::BwrapSlirpPipes::new()
                        .map_err(CommandError::plain)?;
                    let fds = (Some(pipes.info_write_fd()), Some(pipes.block_read_fd()));
                    slirp_pending = Some((pipes, effective_spec.clone()));
                    fds
                } else {
                    (None, None)
                };
            #[cfg(not(target_os = "linux"))]
            let (info_fd, block_fd) = (None, None);
            let mut sandbox_cmd = prepare_os_sandbox_pty_command_with_fds(
                &inner_pty.program,
                is_default_shell,
                args.as_deref(),
                env.as_ref(),
                &start,
                &effective_spec,
                proxy_url_override.as_deref(),
                proxy_bridge_token.as_deref(),
                info_fd,
                block_fd,
            )
            .map_err(CommandError::plain)?;
            for (k, v) in signing_env {
                sandbox_cmd.env(k, v);
            }
            sandbox_cmd
        } else if spec.posture == crate::isolation::policy::IsolationPosture::Container {
            let audit = crate::isolation::devcontainer::audit_devcontainer_in_repo(&repo, true)
                .map_err(CommandError::plain)?;
            if audit.found && !audit.admitted {
                return Err(CommandError::plain(
                    "devcontainer configuration rejected by hardened isolation policy",
                ));
            }
            let image = resolve_container_image(
                &audit,
                is_default_shell,
                spec.provider.as_deref(),
                &resolved,
            )
            .map_err(CommandError::plain)?;
            let backend = crate::isolation::backend::select_backend(spec.runtime)
                .map_err(CommandError::plain)?;
            let lane_id = spec.lane_id.clone().unwrap_or_else(|| session_id.clone());
            let active_containers = engine
                .lock_sessions()
                .values()
                .filter(|entry| entry.container_lane.is_some())
                .count();
            let limits =
                crate::sysload::container_lane_memory_budget(&spec.limits, active_containers + 1);
            let repo_hash = crate::isolation::backend::short_repo_hash(&repo.to_string_lossy());

            // Option A container git boundary (#27): validate lane branch BEFORE touching
            // directories and place clones outside sandboxed `$TMPDIR`.
            let lane_branch = format!("waylode-lane/{lane_id}");
            if !crate::isolation::git_boundary::is_safe_lane_branch(&lane_branch) {
                return Err(CommandError::plain(format!(
                    "refusing unsafe container lane branch '{lane_branch}'"
                )));
            }
            let lane_root = crate::isolation::git_boundary::default_container_lane_root(&lane_id);
            let clone_dir = lane_root.join(CONTAINER_LANE_WORKSPACE);
            let starting = StartingContainerLane::claim(lane_root.clone(), &lane_id)?;
            let isolated_git = crate::isolation::git_boundary::prepare_isolated_shallow_clone(
                &repo,
                &clone_dir,
                &lane_branch,
            )
            .map_err(CommandError::plain)?;

            let git_common_dir = spec
                .git_common_dir
                .as_deref()
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    crate::isolation::provider_sandbox::detect_git_common_dir_best_effort(&repo)
                });

            let mut proxy_shutdown: Option<std::sync::mpsc::Sender<()>> = None;
            let mut signing_broker_shutdown: Option<std::sync::mpsc::Sender<()>> = None;
            let mut egress_proxy_addr = spec.egress_proxy_addr.clone();
            let mut container_env: HashMap<String, String> = HashMap::new();
            let mut extra_ro_mounts: Vec<String> = Vec::new();
            if spec.starts_egress_proxy() {
                let secrets = collect_proxy_secrets(&spec.egress, env.as_ref());
                let proxy_auth_token = crate::terminal::orchestrate::mint_session_token()?;
                let proxy = spawn_egress_proxy_thread(
                    spec.egress.clone(),
                    secrets,
                    proxy_auth_token.clone(),
                )
                .map_err(CommandError::plain)?;
                let gateway_url = format!(
                    "http://waylode:{}@{}",
                    proxy_auth_token,
                    proxy.addr.replace("127.0.0.1", "host.docker.internal")
                );
                container_env = crate::isolation::egress_proxy::sanitized_child_env(
                    &[],
                    &spec.egress,
                    &gateway_url,
                );
                egress_proxy_addr = Some(proxy.addr);
                proxy_shutdown = Some(proxy.shutdown);
            }
            for (k, v) in isolated_git.git_identity_env() {
                container_env.entry(k).or_insert(v);
            }
            let signer = if spec.scoped_git_signing {
                match saved_session_signing(spec) {
                    SessionSigning::Ready(signer) => Some(signer),
                    SessionSigning::Off => None,
                    SessionSigning::Unusable(why) => {
                        let sentence = session_notice(&why);
                        let signing_dir = lane_root.join(CONTAINER_LANE_SIGNING);
                        if let Err(err) =
                            crate::isolation::git_signing_broker::write_refusing_signer(
                                &signing_dir,
                                &sentence,
                            )
                        {
                            if let Some(tx) = proxy_shutdown {
                                let _ = tx.send(());
                            }
                            return Err(CommandError::plain(err));
                        }
                        extra_ro_mounts
                            .push(format!("{}:/run/waylode-signing:ro", signing_dir.display()));
                        container_env.extend(
                            crate::isolation::git_signing_broker::with_git_settings(
                                crate::isolation::git_signing_broker::refusing_signer_env(
                                    &format!(
                                        "/run/waylode-signing/{}",
                                        crate::isolation::git_signing_broker::REFUSING_SIGNER
                                    ),
                                ),
                                &crate::isolation::git_boundary::read_host_sign_settings(
                                    &isolated_git.host_repo_root,
                                ),
                            ),
                        );
                        signing_notice = Some(sentence);
                        None
                    }
                }
            } else {
                None
            };
            if let Some(host_signer) = signer {
                let signing_token = crate::terminal::orchestrate::mint_session_token()
                    .inspect_err(|_| {
                        if let Some(ref tx) = proxy_shutdown {
                            let _ = tx.send(());
                        }
                    })?;
                let signing_dir = lane_root.join(CONTAINER_LANE_SIGNING);
                if let Err(err) = write_container_signing_helper(&signing_dir) {
                    if let Some(tx) = proxy_shutdown {
                        let _ = tx.send(());
                    }
                    return Err(CommandError::plain(err));
                }
                let broker = match spawn_signing_broker_thread(
                    crate::isolation::git_signing_broker::SigningBrokerConfig {
                        lane_id: lane_id.clone(),
                        lane_repo_dir: Some(isolated_git.clone_dir.clone()),
                        auth_token: signing_token.clone(),
                        signer: host_signer,
                        audit: crate::isolation::effective::global_signing_audit_log().clone(),
                    },
                    None,
                ) {
                    Ok(b) => b,
                    Err(err) => {
                        if let Some(tx) = proxy_shutdown {
                            let _ = tx.send(());
                        }
                        return Err(CommandError::plain(err));
                    }
                };
                let container_endpoint =
                    broker.endpoint.replace("127.0.0.1", "host.docker.internal");
                extra_ro_mounts.push(format!("{}:/run/waylode-signing:ro", signing_dir.display()));
                container_env.extend(crate::isolation::git_signing_broker::with_git_settings(
                    crate::isolation::git_signing_broker::signing_lane_env(
                        &container_endpoint,
                        &signing_token,
                        broker.format,
                        std::path::Path::new("/run/waylode-signing/waylode-git-sign"),
                    ),
                    &crate::isolation::git_boundary::read_host_sign_settings(
                        &isolated_git.host_repo_root,
                    ),
                ));
                signing_broker_shutdown = Some(broker.shutdown);
            }

            if let Err(err) =
                backend.start_lane(&crate::isolation::backend::ContainerLaunchConfig {
                    lane_id: lane_id.clone(),
                    boot_id: crate::isolation::reconcile::current_boot_id().to_owned(),
                    repo_hash,
                    image,
                    workspace_host_path: isolated_git.clone_dir.clone(),
                    git_common_dir,
                    limits,
                    egress: spec.egress.clone(),
                    egress_proxy_addr,
                    env: container_env,
                    command: vec!["sleep".to_owned(), "infinity".to_owned()],
                    extra_ro_mounts,
                    use_linux_named_caches: true,
                })
            {
                if let Some(tx) = proxy_shutdown {
                    let _ = tx.send(());
                }
                if let Some(tx) = signing_broker_shutdown {
                    let _ = tx.send(());
                }
                return Err(CommandError::plain(err));
            }
            container_lane = Some(Arc::new(ContainerLaneGuard::new(ContainerLaneState {
                runtime: backend.kind(),
                lane_id: lane_id.clone(),
                isolated_git,
                lane_root: starting.started(),
                proxy_shutdown,
                signing_broker_shutdown,
                preserve_on_drop: false,
            })));
            let cli = backend.kind().cli_binary().unwrap_or("docker");
            let cname = crate::isolation::backend::container_name_for_lane(&lane_id);
            let inner_prog = if is_default_shell {
                "/bin/sh".to_owned()
            } else {
                spec.provider.clone().unwrap_or_else(|| shell.clone())
            };
            let mut exec_args = vec![
                "exec".to_owned(),
                "-i".to_owned(),
                "-t".to_owned(),
                cname,
                inner_prog,
            ];
            exec_args.extend(args.as_deref().unwrap_or_default().iter().cloned());
            let cli_pty = build_pty_command(
                cli,
                false,
                Some(&exec_args),
                env.as_ref(),
                &start,
                &PtyEnv::from_process(),
            );
            if let Some(refusal) = cli_pty.refusal {
                return Err(refusal.into());
            }
            cli_pty.cmd
        } else {
            let mut provider_cmd = inner_pty.cmd;
            scrub_inherited_env(&mut provider_cmd, env.as_ref(), |name| {
                spec.withholds_env(name)
            });
            provider_cmd
        }
    } else {
        inner_pty.cmd
    };
    if container_lane.is_none() {
        // A container brings its own program; every other session needs one from here.
        if let Some(refusal) = inner_pty.refusal {
            return Err(format!("Failed to spawn process '{shell}': {refusal}").into());
        }
    }
    // A Waylode OS sandbox applied integration to the inner shell before
    // wrapping; here `cmd` is the wrapper, whose arguments must stay intact.
    if container_lane.is_none()
        && !isolation
            .as_ref()
            .is_some_and(|spec| spec.owner.is_waylode_os_sandbox())
    {
        shell_integration::apply_to_default_shell(
            &mut cmd,
            &resolved,
            is_default_shell,
            args.as_ref().is_some_and(|a| !a.is_empty()),
        );
    }
    if cfg!(windows) {
        if let Some(refusal) = batch_reparse_refusal(&resolved, args.as_deref().unwrap_or_default())
        {
            return Err(refusal.into());
        }
    }
    if run_id.is_some() {
        let preserved_isolation_git_cfg = if isolation.is_some() && container_lane.is_none() {
            extract_git_config_env(&cmd)
        } else {
            Vec::new()
        };
        normalize_task_environment(&mut cmd, &repo);
        for (k, v) in preserved_isolation_git_cfg {
            append_git_config_env(&mut cmd, &k, &v);
        }
    }
    if container_lane.is_none() {
        if let Some(hooks_path) = env
            .as_ref()
            .and_then(|e| e.get(crate::workbench::terminal_command::COLLISION_HOOKS_PATH_ENV))
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_git_config_env(&mut cmd, "core.hooksPath", hooks_path);
        }
    }

    // The shared child handle serializes termination with reaping. The reader
    // owns the capacity reservation until the child has been reaped.
    // Obtain handles before spawning: allocation failures cannot orphan a child.
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Failed to clone PTY reader: {e}"))?;
    // A session that cannot sign says so before anything it prints.
    if let Some(notice) = signing_notice {
        let line = format!("\x1b[33m{notice}\x1b[0m\r\n");
        reader = Box::new(std::io::Cursor::new(line.into_bytes()).chain(reader));
    }
    #[cfg(unix)]
    let writer = input::open(pair.master.as_ref())?;
    #[cfg(unix)]
    let reader_fd = pair
        .master
        .as_raw_fd()
        .ok_or("PTY has no Unix master descriptor")?;
    #[cfg(not(unix))]
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("Failed to take PTY writer: {e}"))?;
    // What an agent's own hook needs in order to report back precisely: which
    // GitPulse session it is running under, and where to say so. Both are set
    // after the caller's `env` map has been applied, and deliberately so —
    // these two name *this* process's socket and *this* PTY, and an IPC caller
    // supplying its own values would be pointing hooks at neither.
    cmd.env(crate::alerts::bridge::SESSION_ENV, &session_id);
    cmd.env(crate::alerts::bridge::LEGACY_SESSION_ENV, &session_id);
    cmd.env(TERMINAL_SESSION_ENV, &session_id);
    cmd.env(LEGACY_TERMINAL_SESSION_ENV, &session_id);
    // Which agent this is, decided here where the launcher is known rather
    // than guessed from a hook payload that names only the host.
    match launcher_kind(&resolved) {
        Some(kind) => {
            cmd.env(crate::hooks::AGENT_KIND_ENV, kind);
            cmd.env(crate::hooks::LEGACY_AGENT_KIND_ENV, kind);
        }
        None => {
            cmd.env_remove(crate::hooks::AGENT_KIND_ENV);
            cmd.env_remove(crate::hooks::LEGACY_AGENT_KIND_ENV);
        }
    }
    match crate::alerts::bridge::socket_path() {
        Some(path) => {
            cmd.env(crate::alerts::bridge::SOCKET_ENV, &path);
            cmd.env(crate::alerts::bridge::LEGACY_SOCKET_ENV, path);
        }
        // Nothing to point at. Removing it matters: a stale value inherited
        // from a parent Waylode would send this session's hooks to a socket
        // that is not ours.
        None => {
            cmd.env_remove(crate::alerts::bridge::SOCKET_ENV);
            cmd.env_remove(crate::alerts::bridge::LEGACY_SOCKET_ENV);
        }
    }
    // The launch table's environment (the task run id), after the caller's
    // map for the same reason as the two above: it names this launch, and an
    // IPC caller must not be able to file a session under another run.
    for (name, value) in crate::workbench::terminal_command::launch_env(run_id.as_deref()) {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        }
    }
    // An agent CLI's builds go through the build-lease wrapper: its PATH
    // starts with the app's `lease-bin` links. A plain shell tab is a person's
    // own and is not gated.
    if launcher_kind(&resolved).is_some() {
        crate::sysload::sampler::notify_launch_burst();
        let reads_state_dir = isolation.as_ref().is_none_or(|spec| {
            spec.posture != crate::isolation::policy::IsolationPosture::Container
                && !spec.owner.is_waylode_os_sandbox()
        });
        let lease_env = crate::sysload::lease::agent_launch_env(
            &|name| cmd.get_env(name).map(std::ffi::OsStr::to_os_string),
            reads_state_dir,
        );
        for (name, value) in lease_env {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            }
        }
        // Off unless the person turned it on (`agent_git_wrapper`): prepend the
        // PATH `git` wrapper symlink directory for host-local managed agent
        // terminals so plain `git commit` (including
        // `--no-verify`) records deterministic session notes without touching
        // commit messages.
        let on_host = isolation.as_ref().is_none_or(|spec| {
            spec.posture != crate::isolation::policy::IsolationPosture::Container
        });
        if on_host {
            let path_now = cmd
                .get_env("PATH")
                .map(std::ffi::OsStr::to_os_string)
                .or_else(|| std::env::var_os("PATH"));
            for (name, value) in crate::hooks::git_wrapper::agent_launch_env(path_now.as_deref()) {
                match value {
                    Some(value) => cmd.env(name, value),
                    None => cmd.env_remove(name),
                }
            }
        } else {
            cmd.env_remove(crate::hooks::git_wrapper::BIN_ENV);
        }
    }
    if launcher_kind(&resolved).is_some() || run_id.is_some() {
        // A sandbox or container may not see the wrapper, and a build that
        // cannot run its wrapper fails.
        let on_host = isolation.as_ref().is_none_or(|spec| {
            spec.posture != crate::isolation::policy::IsolationPosture::Container
                && !spec.owner.is_waylode_os_sandbox()
        });
        inject_agent_build_cache_env(&mut cmd, &repo, on_host);
    }
    for name in scrub_env {
        cmd.env_remove(name);
    }
    if let Some(observer) = &observer {
        observer.before_spawn(&session_id)?;
    }
    // Not the plain `require`: a PTY child cannot be re-anchored the way
    // `procguard::spawn` re-anchors an ordinary one, because `portable_pty`
    // builds the command, owns its only `pre_exec` hook, and hands back no
    // slave descriptor. So the directory has to be one that cannot be
    // substituted between this check and the launch, and the guard is held
    // across `spawn_command` for the platforms where holding it is what does
    // the work.
    //
    // Trust resolution touches the filesystem and stays outside the inheritance
    // lock; only the fork itself is serialized. The two guards nest rather than
    // compete: `_anchored` is what keeps the approved directory from being
    // substituted, and the inheritance lock is what keeps a concurrent spawn
    // from stealing this child's pipe ends while `FD_CLOEXEC` is still being
    // set in two non-atomic `fcntl` calls.
    #[cfg(target_os = "linux")]
    let ends = slirp_pending.as_mut().map(|(pipes, _)| pipes);
    #[cfg(not(target_os = "linux"))]
    let ends = None;
    let spawn_result =
        crate::repository_trust::require_unsubstitutable_dir(&repo).and_then(|_anchored| {
            use crate::procguard::with_inheritance_lock;
            let spawned = with_inheritance_lock(|| offer(ends, || pair.slave.spawn_command(cmd)))?;
            spawned.map_err(|error| {
                CommandError::from(format!("Failed to spawn process '{shell}': {error}"))
            })
        });
    #[cfg(target_os = "linux")]
    let mut child = match spawn_result {
        Ok(child) => child,
        Err(reason) => {
            if let Some(ref lane) = container_lane {
                lane.stop();
            }
            if let Some(ref proxy) = os_sandbox_proxy {
                proxy.stop();
            }
            if let Some(observer) = &observer {
                observer.spawn_failed(&session_id, reason.message());
            }
            return Err(reason);
        }
    };
    #[cfg(not(target_os = "linux"))]
    let child = match spawn_result {
        Ok(child) => child,
        Err(reason) => {
            if let Some(ref lane) = container_lane {
                lane.stop();
            }
            if let Some(ref proxy) = os_sandbox_proxy {
                proxy.stop();
            }
            if let Some(ref broker) = os_sandbox_signing_broker {
                broker.stop();
            }
            if let Some(observer) = &observer {
                observer.spawn_failed(&session_id, reason.message());
            }
            return Err(reason);
        }
    };
    #[cfg(target_os = "linux")]
    if let Some((pipes, mut pending_spec)) = slirp_pending.take() {
        let proxy_addr = pending_spec
            .egress_proxy_addr
            .as_deref()
            .unwrap_or_default();
        match crate::isolation::os_sandbox::attach_slirp4netns(
            pipes,
            proxy_addr,
            crate::isolation::os_sandbox::DEFAULT_SLIRP4NETNS_TIMEOUT,
        ) {
            Ok(guard) => {
                os_sandbox_slirp = Some(Arc::new(guard));
                pending_spec.slirp4netns_verified = true;
                effective_isolation = Some(pending_spec.effective());
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(ref proxy) = os_sandbox_proxy {
                    proxy.stop();
                }
                if let Some(ref broker) = os_sandbox_signing_broker {
                    broker.stop();
                }
                if let Some(observer) = &observer {
                    observer.spawn_failed(&session_id, &err);
                }
                return Err(CommandError::plain(err));
            }
        }
    }
    // Read now, while the child cannot have been reaped: what a task run
    // records its start with, here or, through the host's reply, in the app.
    let identity = process_identity(child.process_id());
    let start_error = observer
        .as_ref()
        .and_then(|observer| observer.started(&session_id, identity.clone()).err());
    // Registered before the reader exists and before anything can have asked
    // the child whether it ran: a child that exits from here on is reported to
    // the watch, and one that already has is found by the reader's first ask.
    #[cfg(unix)]
    let readiness = readiness::Readiness::new(reader_fd, child.process_id());
    let child = Arc::new(Mutex::new(child));

    // Drop slave explicitly; master remains open.
    drop(pair.slave);

    let dead = Arc::new(AtomicBool::new(false));
    let output_flow = Arc::new(OutputFlow::default());
    let wakeups = Arc::new(AtomicU64::new(0));
    let output_slot = Arc::new(OutputSlot::new(output));
    let hidden = Arc::new(AtomicBool::new(false));
    let output_messages = Arc::new(OutputMessageCounters::default());
    let master: SharedMaster = Arc::new(Mutex::new(Some(pair.master)));
    let closing = Arc::new(AtomicUsize::new(0));
    let console_wait = Arc::new(cursor_query::ConsoleWait::default());
    let ring = Arc::new(Mutex::new(ring::Ring::for_session(
        &engine.ring_taps,
        &session_id,
        size.cols,
    )));
    let telemetry = engine
        .orchestration
        .telemetry_for(&session_id)
        .unwrap_or_else(new_shared_telemetry);
    let (input, geometry) = session_lanes();
    let last_output_ms = Arc::new(AtomicU64::new(clock_ms()));
    let writer_arc = Arc::new(Mutex::new(writer));
    let probe_lane = input.clone();
    let probe_writer = writer_arc.clone();
    let probe_dead = dead.clone();
    let answer_lane = input.clone();
    let answer_writer = writer_arc.clone();
    let answer_dead = dead.clone();
    let answer_wait = console_wait.clone();
    #[cfg(windows)]
    {
        let (writer, wait) = (writer_arc.clone(), console_wait.clone());
        close_console_when_the_shell_exits(&session_id, &child, &master, move || {
            answer_before_close(&wait, &writer);
        });
    }
    let entry = SessionEntry {
        master: master.clone(),
        writer: writer_arc,
        #[cfg(unix)]
        paste_state: Arc::new(Mutex::new(input::PasteState::default())),
        child: child.clone(),
        dead: dead.clone(),
        flow: output_flow.clone(),
        wakeups: wakeups.clone(),
        output: output_slot.clone(),
        hidden: hidden.clone(),
        output_messages: output_messages.clone(),
        closing: closing.clone(),
        console_wait,
        tracked_run: run_id.clone(),
        spawned: TerminalSpawned {
            id: session_id.clone(),
            shell: resolved.clone(),
            cwd: start.to_string_lossy().into_owned(),
            isolation: effective_isolation.clone(),
        },
        repo: repo.clone(),
        input,
        geometry,
        events: events.clone(),
        ring: ring.clone(),
        telemetry: telemetry.clone(),
        rows: Arc::new(AtomicU16::new(size.rows)),
        cols: Arc::new(AtomicU16::new(size.cols)),
        size_mark: ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .size_mark(),
        parent_session_id,
        child_launcher,
        child_title,
        token_hash_hex,
        isolation_posture,
        container_lane: container_lane.clone(),
        os_sandbox_proxy: os_sandbox_proxy.clone(),
        #[cfg(target_os = "linux")]
        os_sandbox_slirp: os_sandbox_slirp.clone(),
        os_sandbox_signing_broker: os_sandbox_signing_broker.clone(),
        last_output_ms: last_output_ms.clone(),
    };

    {
        let mut guard = engine.lock_sessions();
        // Checked again where it counts: two requests naming one id raced past
        // the check above, and the second child is stopped, not filed.
        if guard.contains_key(&session_id) {
            drop(guard);
            dead.store(true, Ordering::SeqCst);
            if let Err(error) = terminate_pty_child(&child, &master, &closing) {
                log::error!(target: "terminal", "could not stop a duplicate session: {error}");
            }
            if let Some(ref lane) = container_lane {
                lane.stop();
            }
            #[cfg(target_os = "linux")]
            if let Some(ref slirp) = os_sandbox_slirp {
                slirp.stop();
            }
            if let Some(ref proxy) = os_sandbox_proxy {
                proxy.stop();
            }
            if let Some(ref broker) = os_sandbox_signing_broker {
                broker.stop();
            }
            return Err(format!("Terminal session '{session_id}' already exists").into());
        }
        guard.insert(session_id.clone(), entry);
    }

    // Reader thread: streams output to the session's view through its output sink.
    let thread_events = events.clone();
    let thread_ring = ring.clone();
    let thread_message_stats = output_messages.clone();
    let thread_orchestration = engine.orchestration.clone();
    let sid_for_thread = session_id.clone();
    let sid_for_exit = session_id.clone();
    let dead_flag = dead.clone();
    let sessions_map = engine.sessions.clone();
    let output_stall_ms = engine.output_stall_ms.clone();
    // The program's name, not its path or the session's id (see
    // `log_sites_do_not_interpolate_session_identifiers`).
    let program_for_log = std::path::Path::new(&resolved).file_name().map_or_else(
        || "shell".to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let thread_child = child.clone();
    let thread_master = master.clone();
    let thread_closing = closing.clone();
    let thread_observer = observer.clone();
    let exit_program = shell.clone();
    let exit_cwd = start.to_string_lossy().into_owned();
    if start_error.is_some() {
        dead.store(true, Ordering::SeqCst);
        output_flow.stop();
        if let Err(error) = terminate_pty_child(&child, &master, &closing) {
            log::error!(target: "terminal", "could not stop a task session after bookkeeping failure: {error}");
        }
    }

    // What a banner from this session will say. Resolved once, here, because
    // the reader thread outlives every borrow it could otherwise take.
    let watcher = SessionWatcher::new(&session_id, &resolved, &repo, events)
        .with_telemetry(telemetry)
        .with_probe_reply(move |reply_bytes| {
            reply_to_program(
                &probe_lane,
                &probe_writer,
                &probe_dead,
                "osc7501_probe",
                reply_bytes.to_vec(),
                WhenClosing::Dropped,
            );
        });

    #[cfg(unix)]
    let watcher = {
        let (child, master, closing) = (child.clone(), master.clone(), closing.clone());
        watcher.with_foreground_probe(move || foreground_agent_now(&child, &master, &closing))
    };

    let slot = SessionSlot {
        sessions: engine.sessions.clone(),
        id: session_id.clone(),
    };
    let reader_thread = crate::supervisor::spawn_once(
        format!("pty-read-{session_id}"),
        "terminal reader",
        move || {
            // Dropped when this thread ends by any road, a panic included.
            let _slot = slot;
            let mut reservation = Some(reservation);
            let mut failure = None;
            let mut watcher = watcher;
            #[cfg(unix)]
            let mut readiness = readiness;
            // One message's worth: output is gathered here until the tty has
            // nothing more queued, or the message is full.
            let mut buf = vec![0u8; OUTPUT_CHUNK_BYTES];
            // How much of `buf` is read but not yet sent. Invariant at the top
            // of the loop: `filled < buf.len()`, so a read never has an empty
            // slice to fill (which would answer `Ok(0)`, the end of the tty).
            let mut filled = 0usize;
            // When `buf` last went from empty to holding output.
            #[cfg_attr(not(unix), allow(unused_assignments, unused_variables))]
            let mut gathering_since = Instant::now();
            // The session's own process is known to have exited.
            #[cfg(unix)]
            let mut exited = false;
            // Logged once per run of failures, not once per chunk.
            let mut emit_failing = false;
            // Sends `data` to the view as one message. A reservation that fails
            // (the flow was stopped) ends the process, as before; everything
            // else (a view that is detached, behind, or whose emit failed) is
            // handled here and never ends it.
            // Answers how many of the cursor-position requests in `data` are left
            // for the reader to answer (see `cursor_query`).
            let mut route_message = |data: &[u8], failure: &mut Option<String>| -> usize {
                let n = data.len();
                let requests = cursor_query::count(data);
                thread_message_stats.record(n);
                let stall = if hidden.load(Ordering::Relaxed) {
                    Duration::from_millis(
                        output_stall_ms
                            .load(Ordering::Acquire)
                            .max(DEFAULT_OUTPUT_STALL.as_millis() as u64 * 4),
                    )
                } else {
                    Duration::from_millis(output_stall_ms.load(Ordering::Acquire))
                };
                // Kept before it is routed, whatever the route: a view that
                // takes this session over later is shown it. Held until the
                // chunk is sent, so a takeover's replay cannot land between
                // keeping it and sending it.
                let mut kept = thread_ring
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                kept.push(data);
                let delivery = output_flow.reserve(n, stall).map(|route| {
                    let resumed = match route {
                        // Detached: the page that would paint this is gone.
                        // The process keeps running; the bytes are kept in
                        // the ring and not sent.
                        Route::Hold => return requests,
                        // The view is alive but behind. Never a reason to
                        // end the process: drop, keep draining, say so once.
                        Route::Shed { began } => {
                            if began {
                                log::warn!(
                                    target: "terminal",
                                    "{program_for_log} terminal: view did not acknowledge output for {}ms; skipping output until it catches up (process left running)",
                                    stall.as_millis()
                                );
                                thread_events.loss(TerminalLossPayload::skipped(
                                    sid_for_thread.clone(),
                                    SHED_NOTICE,
                                ));
                            }
                            return requests;
                        }
                        Route::Resume => true,
                        Route::Deliver => false,
                    };
                    // To the view that shows this session now: a channel that
                    // belongs to it alone, not an event every webview hears.
                    let sink = output_slot.current();
                    // Recorded before it is sent: the view can answer as soon
                    // as it has the message.
                    let to_view = sink.answers_queries() && answer_wait.expect(data);
                    match sink.bytes(&sid_for_thread, data) {
                        Ok(()) => {
                            emit_failing = false;
                            if resumed {
                                log::info!(target: "terminal", "{program_for_log} terminal: view caught up; output resumed");
                                repaint_current(&thread_master, &program_for_log);
                            }
                            if to_view {
                                0
                            } else {
                                requests
                            }
                        }
                        // A failed send is the view's trouble (its page is
                        // gone, or its event loop refused), not the
                        // process's; it keeps running. Shed as after a stall
                        // (see `OutputFlow::shed`).
                        Err(error) => {
                            if !std::mem::replace(&mut emit_failing, true) {
                                log::warn!(target: "terminal", "{program_for_log} terminal: failed to send output to its view, skipping output: {error}");
                            }
                            if output_flow.shed(n) {
                                thread_events.loss(TerminalLossPayload::skipped(
                                    sid_for_thread.clone(),
                                    SHED_NOTICE,
                                ));
                            }
                            if to_view {
                                answer_wait.withdraw(data)
                            } else {
                                requests
                            }
                        }
                    }
                });
                drop(kept);
                let unanswered = *delivery.as_ref().unwrap_or(&requests);
                if let Err(error) = delivery {
                    if hidden.load(Ordering::Relaxed) {
                        if output_flow.shed(n) {
                            thread_events.loss(TerminalLossPayload::skipped(
                                sid_for_thread.clone(),
                                SHED_NOTICE,
                            ));
                        }
                    } else if !dead_flag.swap(true, Ordering::SeqCst) {
                        *failure = Some(error);
                        output_flow.stop();
                        if let Err(error) =
                            terminate_pty_child(&thread_child, &thread_master, &thread_closing)
                        {
                            log::warn!(target: "terminal", "could not signal failed terminal: {error}");
                        }
                    }
                }
                unanswered
            };
            // Routes what was read as messages that never split a cursor-position
            // request, and answers each request no answering view was shown
            // (see `cursor_query`): the view answers the rest, so every request
            // is answered once. An empty `data` is the end of the output, when
            // whatever the cut still holds back goes too. A session that is
            // closing routes nothing (`routed` is false) and the reader answers
            // every request: its view's answers would be refused.
            let mut requests = cursor_query::RequestCut::default();
            let mut deliver = |data: &[u8], failure: &mut Option<String>, routed: bool| {
                let messages = if data.is_empty() {
                    let rest = requests.finish();
                    if rest.is_empty() {
                        Vec::new()
                    } else {
                        vec![rest]
                    }
                } else {
                    requests.messages(data, OUTPUT_CHUNK_BYTES)
                };
                for message in messages {
                    // Output nobody shown it can answer: nothing before it
                    // still waits on a view (`route_message` records what this
                    // one leaves waiting when a view is shown it).
                    answer_wait.printed();
                    let unanswered = if routed {
                        route_message(&message, failure)
                    } else {
                        cursor_query::count(&message)
                    };
                    if let Some(report) = cursor_query::report_for(unanswered) {
                        reply_to_program(
                            &answer_lane,
                            &answer_writer,
                            &answer_dead,
                            "cursor_position_report",
                            report,
                            WhenClosing::Written,
                        );
                    }
                }
            };
            // Sends what has been gathered, unless the session is being torn
            // down: then the bytes are only drained, as `dead_flag` always did.
            // Where DEC 2026 blocks open and close in what is gathered: a
            // visible session does not send a message that ends inside one.
            #[cfg(unix)]
            let mut sync = sync_scan::SyncScan::new(Instant::now());
            macro_rules! flush {
                () => {
                    if filled > 0 {
                        deliver(
                            &buf[..filled],
                            &mut failure,
                            !dead_flag.load(Ordering::Relaxed),
                        );
                    }
                    #[cfg(unix)]
                    sync.consumed(filled);
                    filled = 0;
                };
            }
            // Sends the first `cut` gathered bytes (the frames that are whole)
            // and keeps the rest, an open block, to be sent with its closer.
            #[cfg(unix)]
            macro_rules! flush_prefix {
                ($cut:expr) => {{
                    let cut: usize = $cut;
                    if cut >= filled {
                        flush!();
                    } else if cut > 0 {
                        deliver(
                            &buf[..cut],
                            &mut failure,
                            !dead_flag.load(Ordering::Relaxed),
                        );
                        buf.copy_within(cut..filled, 0);
                        filled -= cut;
                        sync.consumed(cut);
                        gathering_since = Instant::now();
                    }
                }};
            }
            // A panic anywhere in the loop (the scanner, an event listener) is
            // contained here: the thread must not end with the child alive and
            // nothing reading its tty, which is a session "running" forever.
            let pumped = catch_unwind(AssertUnwindSafe(|| loop {
                match reader.read(&mut buf[filled..]) {
                    Ok(0) => {
                        flush!();
                        break;
                    }
                    Ok(n) => {
                        last_output_ms.store(clock_ms(), Ordering::Relaxed);
                        // Read before the liveness check below: a session being
                        // torn down can still be asking for attention, and this
                        // costs one pass over bytes already in cache.
                        let telemetry_changed = watcher.observe(&buf[filled..filled + n]);
                        thread_orchestration
                            .observe_output(&sid_for_thread, &buf[filled..filled + n]);
                        if telemetry_changed {
                            thread_orchestration.notify_changed();
                        }
                        if filled == 0 {
                            gathering_since = Instant::now();
                        }
                        #[cfg(unix)]
                        sync.feed(&buf[filled..filled + n], filled, Instant::now());
                        filled += n;
                        // On close, drain kernel output until EOF. Leaving a
                        // full tty queue undrained can prevent a killed writer
                        // from completing on macOS, stranding its process slot.
                        // Its requests are still answered: a console that waits
                        // for one cannot close.
                        if dead_flag.load(Ordering::Relaxed) {
                            deliver(&buf[..filled], &mut failure, false);
                            #[cfg(unix)]
                            sync.consumed(filled);
                            filled = 0;
                            continue;
                        }
                        // Keep reading while the tty has more: the kernel hands
                        // out a KiB or so per read, and a message per read is
                        // a webview round trip per KiB. A full message goes
                        // now; otherwise the WouldBlock arm below sends what
                        // has been gathered once the tty is dry. Off Unix the
                        // read blocks and never says WouldBlock, so each read
                        // is its own message there.
                        //
                        // A visible session's message does not end inside an
                        // open DEC 2026 block: the whole frames before it go
                        // and the open one waits for its closer (at most
                        // `SYNC_MAX_HOLD`). A full buffer with no whole frame
                        // in it is sent as it is: a message is never larger
                        // than `OUTPUT_CHUNK_BYTES`.
                        if filled == buf.len() || cfg!(not(unix)) {
                            #[cfg(unix)]
                            {
                                let cut = if hidden.load(Ordering::Relaxed) {
                                    filled
                                } else {
                                    match sync.sendable(filled, Instant::now()) {
                                        0 => filled,
                                        whole => whole,
                                    }
                                };
                                flush_prefix!(cut);
                            }
                            #[cfg(not(unix))]
                            {
                                flush!();
                            }
                        } else {
                            // A stream that never goes dry still reaches the
                            // view this often: a visible one at frame rate, a
                            // hidden one a few times a second.
                            #[cfg(unix)]
                            {
                                let held = gathering_since.elapsed();
                                if held >= GATHER_MAX_HOLD
                                    && !(held < HIDDEN_MAX_HOLD && hidden.load(Ordering::Relaxed))
                                {
                                    let cut = if hidden.load(Ordering::Relaxed) {
                                        filled
                                    } else {
                                        sync.sendable(filled, Instant::now())
                                    };
                                    flush_prefix!(cut);
                                }
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    #[cfg(unix)]
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Nothing is queued. Output that looks like a stream may
                        // be only a gap in one: give it a moment, never past
                        // `GATHER_MAX_HOLD` from the first byte. A tab nobody
                        // is looking at gets `HIDDEN_MAX_HOLD`, whatever it
                        // printed, and the wait is for the rest of that hold:
                        // any output ends it, and the hold is re-entered.
                        if filled > 0 {
                            let held = gathering_since.elapsed();
                            let hidden = hidden.load(Ordering::Relaxed);
                            // A visible session with a DEC 2026 block open
                            // sends the frames that are whole and waits for
                            // the closer, bounded by `SYNC_MAX_HOLD`; what
                            // follows the closer is gathered as usual.
                            #[cfg(unix)]
                            if !hidden {
                                let now = Instant::now();
                                if sync.holding(now) {
                                    // The frames before the open block keep
                                    // gathering for `GATHER_MAX_HOLD` like any
                                    // other output, then go without it.
                                    let mut wait = sync.hold_remaining(now);
                                    if held >= GATHER_MAX_HOLD {
                                        flush_prefix!(sync.sendable(filled, now));
                                    } else {
                                        wait = wait.min(GATHER_MAX_HOLD - held);
                                    }
                                    if matches!(
                                        input::wait_for_output_within(reader_fd, wait),
                                        Ok(true)
                                    ) || sync.holding(Instant::now())
                                    {
                                        continue;
                                    }
                                }
                            }
                            let (limit, quiet) = if hidden {
                                (HIDDEN_MAX_HOLD, HIDDEN_MAX_HOLD)
                            } else if filled >= GATHER_MIN_BYTES {
                                (GATHER_MAX_HOLD, GATHER_QUIET)
                            } else {
                                (Duration::ZERO, Duration::ZERO)
                            };
                            if held < limit {
                                let mut wait = quiet.min(limit - held);
                                // A hidden hold is waited out in slices: the
                                // tab may be shown meanwhile, and nothing
                                // else wakes this thread for that. Only while
                                // a hold is in progress, so an idle session
                                // adds no wakeups.
                                if hidden {
                                    wait = wait.min(HIDDEN_WAKE_SLICE);
                                }
                                let heard = input::wait_for_output_within(reader_fd, wait);
                                if hidden {
                                    wakeups.fetch_add(1, Ordering::Relaxed);
                                }
                                if matches!(heard, Ok(true)) {
                                    continue;
                                }
                                if hidden && gathering_since.elapsed() < limit {
                                    // The next pass re-reads the flag: a tab
                                    // that is on screen now sends what it has.
                                    continue;
                                }
                            }
                        }
                        // Everything the session printed has been read: send
                        // it before waiting for more.
                        flush!();
                        // A job left running in the background
                        // (`sleep &`, a dev server) still holds the terminal
                        // open, and EOF will not come while it lives: the
                        // session is over when its own process is, the way
                        // every terminal ends a tab whose shell has exited.
                        //
                        // Asked when the readiness wait says the answer may have
                        // changed (an exit, a timer, the first lap), not on every
                        // pass: output alone says nothing about the child.
                        //
                        // Not while a close is under way: only the closer reaps
                        // the shell until it is done (see `ClosingGuard`), and
                        // the hint is kept for the pass after.
                        //
                        // What it printed after the read that found the terminal
                        // dry and before it exited is still unread, so an exit
                        // sends the reader round once more. The next time the
                        // terminal is dry the session is over.
                        if exited {
                            break;
                        }
                        let closing = thread_closing.load(Ordering::SeqCst) > 0;
                        if !closing && readiness.take_exit_hint() && child_has_exited(&thread_child)
                        {
                            exited = true;
                            continue;
                        }
                        // thread_master owns reader_fd until this thread exits.
                        // The kernel wakes this thread for output or for the
                        // child's exit; a quiet session sleeps, bounded only by
                        // the safety net. During a close it laps instead, so
                        // an exit heard while the question was held back is
                        // asked about as soon as the close is over.
                        let waited = if closing {
                            readiness.wait_within(CLOSING_LAP)
                        } else {
                            readiness.wait()
                        };
                        wakeups.fetch_add(1, Ordering::Relaxed);
                        if let Err(error) = waited {
                            if !dead_flag.swap(true, Ordering::SeqCst) {
                                failure =
                                    Some(format!("Terminal output readiness failed: {error}"));
                                output_flow.stop();
                                if let Err(error) = terminate_pty_child(
                                    &thread_child,
                                    &thread_master,
                                    &thread_closing,
                                ) {
                                    log::warn!(target: "terminal", "could not signal failed terminal: {error}");
                                }
                            }
                            break;
                        }
                    }
                    Err(e) if is_end_of_terminal(&e) => {
                        flush!();
                        break;
                    }
                    Err(e) => {
                        // What was read before the failure is still output.
                        flush!();
                        // The shell may still be running, with nothing left
                        // reading what it prints or delivering what is typed:
                        // stop it and say why, rather than leave a frozen tab.
                        if !dead_flag.swap(true, Ordering::SeqCst) {
                            failure = Some(format!("Terminal output could not be read: {e}"));
                            output_flow.stop();
                            if let Err(error) =
                                terminate_pty_child(&thread_child, &thread_master, &thread_closing)
                            {
                                log::warn!(target: "terminal", "could not signal failed terminal: {error}");
                            }
                        }
                        break;
                    }
                }
            }));
            // An unfinished request the cut held back at the very end is output
            // like any other, unless the session is being torn down.
            if pumped.is_ok() && !dead_flag.load(Ordering::Relaxed) {
                deliver(&[], &mut failure, true);
            }
            if let Err(payload) = pumped {
                // Not "terminal reader": every reader that ends normally
                // clears that record, which would erase this one at once.
                crate::supervisor::note_stopped("terminal reader panic", payload.as_ref());
                failure.get_or_insert_with(|| {
                    format!(
                        "Terminal output reader panicked: {}",
                        crate::supervisor::payload_text(payload.as_ref())
                    )
                });
                dead_flag.store(true, Ordering::SeqCst);
                output_flow.stop();
                if let Err(error) =
                    terminate_pty_child(&thread_child, &thread_master, &thread_closing)
                {
                    log::warn!(target: "terminal", "could not signal a terminal whose reader panicked: {error}");
                }
            }

            // Read before the store below: set means GitPulse ended it.
            let ended_by_gitpulse = dead_flag.load(Ordering::SeqCst);
            dead_flag.store(true, Ordering::SeqCst);
            output_flow.stop();
            watcher.ended();

            // Reap the shell and report its real exit status.
            finalize_pty_session(
                &sid_for_exit,
                move || loop {
                    // Do not hold the child mutex across a blocking wait: EOF
                    // can precede process exit, and Close must still work.
                    // Nor reap under a close in progress: its closer is relying on
                    // the shell staying unreaped (see `ClosingGuard`).
                    if thread_closing.load(Ordering::SeqCst) > 0 {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    let result = thread_child
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .try_wait();
                    match result {
                        Ok(Some(status)) => break Ok(ExitStatusLike::from(&status)),
                        Ok(None) => thread::sleep(Duration::from_millis(10)),
                        Err(error) => break Err(error),
                    }
                },
                |mut payload| {
                    if payload.error.is_none() {
                        payload.error = failure.take();
                    }
                    payload.ended_by_gitpulse = ended_by_gitpulse;
                    // Every end is on record with its cause. A session that
                    // vanished with nothing in the log was undiagnosable.
                    log::info!(
                        target: "terminal",
                        "{program_for_log} terminal session ended: exit_code={:?} signal={:?} reaped={} error={:?}",
                        payload.exit_code, payload.signal, payload.reaped, payload.error
                    );
                    // Shutdown waits for session removal. Persist the owned
                    // process's outcome before telling shutdown it is cleaned up.
                    // A panic in the bookkeeping must not keep the exit from
                    // being announced or the entry from leaving the map.
                    if let Some(observer) = &thread_observer {
                        if let Err(panic) =
                            catch_unwind(AssertUnwindSafe(|| observer.finished(&payload)))
                        {
                            crate::supervisor::note_stopped(
                                "terminal observer panic",
                                panic.as_ref(),
                            );
                        }
                    }
                    drop(reservation.take());
                    let removed_entry = sessions_map
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&sid_for_exit);
                    if let Some(entry) = removed_entry {
                        if let Some(lane) = entry.container_lane {
                            lane.stop();
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(slirp) = entry.os_sandbox_slirp {
                            slirp.stop();
                        }
                        if let Some(proxy) = entry.os_sandbox_proxy {
                            proxy.stop();
                        }
                        if let Some(broker) = entry.os_sandbox_signing_broker {
                            broker.stop();
                        }
                    }
                    thread_orchestration.mark_ended(&sid_for_exit, payload.exit_code);
                    // After the last byte, before the exit: the page delivers
                    // channel messages in order, but an exit is an event and
                    // would overtake bytes still being fetched. The marker is
                    // how the page knows every byte has arrived.
                    if let Err(error) = output_slot.current().end(&sid_for_exit) {
                        log::warn!(target: "terminal", "{program_for_log} terminal: could not mark the end of its output: {error}");
                    }
                    thread_events.exit(SessionEnded {
                        payload,
                        ended_by_gitpulse,
                        program: exit_program.clone(),
                        cwd: exit_cwd.clone(),
                    });
                },
            );
        },
    );
    if let Err(e) = reader_thread {
        let removed = {
            let mut guard = engine.lock_sessions();
            guard.remove(&session_id)
        };
        if let Some(entry) = removed {
            if let Some(lane) = entry.container_lane {
                lane.stop();
            }
            #[cfg(target_os = "linux")]
            if let Some(slirp) = entry.os_sandbox_slirp {
                slirp.stop();
            }
            if let Some(proxy) = entry.os_sandbox_proxy {
                proxy.stop();
            }
            if let Some(broker) = entry.os_sandbox_signing_broker {
                broker.stop();
            }
        }
        dead.store(true, Ordering::SeqCst);
        terminate_pty_child(&child, &master, &closing)?;
        let exit = child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait()
            .map(|status| ExitStatusLike::from(&status));
        if let Some(observer) = &observer {
            observer.finished(&reader_failure_payload(&session_id, exit, &e));
        }
        return Err(format!("Failed to spawn PTY reader thread: {e}").into());
    }
    if let Some(error) = start_error {
        return Err(format!("Task process bookkeeping failed; the child was asked to stop. Inspect the run before another attempt: {error}").into());
    }

    Ok(Started {
        reports_prompts: true,
        spawned: TerminalSpawned {
            // The resolved path, not the requested name: on a GUI launch these
            // differ, and "which binary is this session running" is the
            // question the status row and the harness journal are actually
            // asking.
            shell: resolved,
            id: session_id,
            // Where the process started, the same value the session entry
            // holds.
            cwd: start.to_string_lossy().into_owned(),
            isolation: effective_isolation,
        },
        #[cfg(unix)]
        process: identity,
    })
}

/// A session the engine has started.
pub(crate) struct Started {
    pub spawned: TerminalSpawned,
    /// The process's id and creation identity (`process_birth`), or why they
    /// could not be read.
    #[cfg(unix)]
    pub process: Result<(u32, String), String>,
    /// Whoever started it gives its shell the integration that reports a
    /// prompt; an older terminal host does not.
    pub reports_prompts: bool,
}

/// The id and creation identity of a process just forked.
fn process_identity(pid: Option<u32>) -> Result<(u32, String), String> {
    let pid = pid
        .filter(|pid| *pid > 0)
        .ok_or("PTY did not report a process ID")?;
    Ok((pid, crate::workbench::process_birth::read(pid)?))
}

/// Records `session.spawn` on a thread of its own. `record` rather than
/// `append`: a PTY that could not be logged is still a PTY the user asked for.
/// The failure is counted and surfaced through `LedgerStatus` rather than
/// refusing the session.
///
/// `opened_by` is the session that asked for a child, and what it asked for. A
/// child is the agent's doing whatever it runs, so its row says so.
fn record_session_spawn(
    repository: String,
    shell: String,
    session_id: String,
    args: Option<Vec<String>>,
    is_agent: bool,
    opened_by: Option<(String, String)>,
) {
    let work = move || {
        let actor_kind = if is_agent || opened_by.is_some() {
            crate::ledger::ActorKind::Agent
        } else {
            crate::ledger::ActorKind::Human
        };
        let address = crate::ledger::bindings::repository_address(&repository).ok();
        let ledger_repo = address
            .as_ref()
            .map(|address| address.anchor.clone())
            .unwrap_or_else(|| repository.clone());
        let worktree_path = address.as_ref().and_then(|address| {
            (address.worktree != address.anchor).then(|| address.worktree.clone())
        });
        let task_id = address.and_then(|address| {
            crate::ledger::bindings::resolve(&address.anchor, &address.worktree)
                .ok()
                .flatten()
        });
        let _ = crate::ledger::record(crate::ledger::Draft {
            repo_path: ledger_repo,
            worktree_path,
            actor_kind: Some(actor_kind),
            actor_id: Some(shell.clone()),
            session_id: Some(session_id),
            task_id,
            action: "session.spawn".to_string(),
            object: Some(shell),
            argv_json: args.as_ref().and_then(|a| serde_json::to_string(a).ok()),
            outcome: Some(crate::ledger::Outcome::Ok),
            verdict_json: None,
            before_ref: None,
            after_ref: None,
            duration_ms: None,
            detail_json: opened_by.map(|(parent, launcher)| {
                serde_json::json!({ "parent_session_id": parent, "launcher": launcher }).to_string()
            }),
            event_stamp: None,
        });
    };
    if let Err(error) =
        crate::supervisor::spawn_once("session-spawn-ledger", "terminal ledger record", work)
    {
        log::warn!(target: "terminal", "session.spawn was not recorded: {error}");
    }
}

/// Writes user input bytes into a PTY session.
pub fn write_to_session(
    state: &TerminalSessions,
    session_id: &str,
    data: &str,
) -> Result<(), String> {
    write_input(state, session_id, data.as_bytes())
}

/// One-line prompt injected into an idle `agy` terminal tab when the user
/// clicks `[Deliver]` (or when the 5-invariant quiescent auto-wake fires).
/// `agy`'s `PreInvocation` hook (`gitpulse-hook peer-inbox`) then atomically
/// claims and injects the pending `<gitpulse-peer-message>` envelope.
pub const PEER_WAKE_PROMPT: &str = "Process pending Waylode peer inbox message.\r";

/// Whether `process_name` names the Antigravity CLI (`agy`) in a terminal's
/// foreground. Shells (`zsh`, `bash`, `sh`) and editors (`vim`) return `false`
/// so a post-exit shell can never execute the wake prompt as a command.
///
/// Windows reports no program in front of a terminal
/// ([`TerminalContext::process`] is `None` there), so this is `false` for
/// every Windows terminal and nothing is typed.
pub(crate) fn is_agy_foreground_process(process_name: Option<&str>) -> bool {
    matches!(process_name, Some("agy"))
}

/// Verifies unread peer messages exist in `mailbox` for `provider_session_id`
/// (without claiming them) AND verifies under the session's `child` mutex that
/// `"agy"` is the foreground process before writing [`PEER_WAKE_PROMPT`].
pub(crate) fn deliver_peer_wake_with_mailbox(
    state: &TerminalSessions,
    mailbox: &crate::agent_mailbox::Mailbox,
    session_id: &str,
    provider_session_id: &str,
    now: std::time::SystemTime,
) -> Result<bool, String> {
    if !mailbox
        .has_pending(provider_session_id, now)
        .map_err(|e| e.to_string())?
    {
        return Ok(false);
    }
    if !state.orchestration.can_deliver_peer_wake(session_id) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let context = foreground_fast(state, session_id)?;
        if !is_agy_foreground_process(context.process.as_deref()) {
            return Err(format!(
                "Antigravity (`agy`) is not the foreground process in this terminal (found {}).",
                context.process.as_deref().unwrap_or("unknown")
            ));
        }
        state.host.write_blocking_with_origin(
            session_id,
            PEER_WAKE_PROMPT.as_bytes(),
            InputOrigin::PeerWake,
        )?;
        Ok(true)
    }
    #[cfg(not(unix))]
    {
        let _ = (state, session_id);
        Err("Peer terminal wakeup requires Unix foreground process verification.".into())
    }
}

/// Production entry point using [`crate::agent_mailbox::Mailbox::at_default`].
pub fn deliver_peer_wake(
    state: &TerminalSessions,
    session_id: &str,
    provider_session_id: &str,
) -> Result<bool, String> {
    let mailbox = crate::agent_mailbox::Mailbox::at_default().map_err(|e| e.to_string())?;
    deliver_peer_wake_with_mailbox(
        state,
        &mailbox,
        session_id,
        provider_session_id,
        std::time::SystemTime::now(),
    )
}

/// xterm's onBinary stream encodes one byte per Latin-1 character.
pub fn write_binary_to_session(
    state: &TerminalSessions,
    session_id: &str,
    data: &str,
) -> Result<(), String> {
    write_input(state, session_id, &binary_input(data)?)
}

/// xterm's onBinary characters as the bytes they stand for, one per
/// Latin-1 character.
fn binary_input(data: &str) -> Result<Vec<u8>, String> {
    if data.len() > 2 * MAX_PTY_INPUT_BYTES {
        return Err("Binary terminal input exceeds its limit".into());
    }
    data.chars()
        .map(|c| u8::try_from(u32::from(c)))
        .collect::<Result<_, _>>()
        .map_err(|_| "Invalid binary terminal input".into())
}

/// Input for a session, wherever it lives.
pub(crate) fn write_input(
    state: &TerminalSessions,
    session_id: &str,
    data: &[u8],
) -> Result<(), String> {
    write_input_with_origin(state, session_id, data, InputOrigin::Human)
}

pub(crate) fn write_input_with_origin(
    state: &TerminalSessions,
    session_id: &str,
    data: &[u8],
    origin: InputOrigin,
) -> Result<(), String> {
    if data.len() > MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "Terminal input is {} bytes; the per-write limit is {MAX_PTY_INPUT_BYTES}",
            data.len()
        ));
    }
    if let Some(remote) = state.remote_session(session_id) {
        return remote.write(data);
    }
    #[cfg(unix)]
    {
        state
            .host
            .write_blocking_with_origin(session_id, data, origin)
    }
    #[cfg(not(unix))]
    {
        engine_write_pty_bytes_with_origin(&state.engine, session_id, data, origin)?;
        state
            .orchestration
            .note_input_with_origin(session_id, data, origin);
        Ok(())
    }
}

struct EraseInputCounts {
    erase: usize,
    printable: usize,
    other: usize,
}

/// Counts BS/DEL against the rest of one PTY write. `None` when the write
/// contains no erase, so ordinary typing is not logged. The bytes themselves
/// are never formatted into a log line.
fn describe_erase_input(data: &[u8]) -> Option<EraseInputCounts> {
    if data.is_empty() {
        return None;
    }
    let mut erase = 0usize;
    let mut printable = 0usize;
    let mut other = 0usize;
    for &byte in data {
        if byte == 0x08 || byte == 0x7f {
            erase += 1;
        } else if (0x20..0x7f).contains(&byte) || byte >= 0x80 {
            printable += 1;
        } else {
            other += 1;
        }
    }
    if erase == 0 {
        None
    } else {
        Some(EraseInputCounts {
            erase,
            printable,
            other,
        })
    }
}

fn note_erase_input(data: &[u8]) {
    let Some(counts) = describe_erase_input(data) else {
        return;
    };
    if counts.printable > 0 {
        log::info!(
            target: "terminal",
            "pty write mixed erase with printable bytes: erase={} printable={} other={} bytes={}",
            counts.erase,
            counts.printable,
            counts.other,
            data.len()
        );
    } else {
        log::debug!(
            target: "terminal",
            "pty erase write: erase={} other={} bytes={}",
            counts.erase,
            counts.other,
            data.len()
        );
    }
}

#[cfg(unix)]
pub(in crate::terminal) fn engine_write_pty_bytes(
    engine: &Engine,
    session_id: &str,
    data: &[u8],
) -> Result<(), String> {
    engine_write_pty_bytes_with_origin(engine, session_id, data, InputOrigin::Human)
}

pub(in crate::terminal) fn engine_write_pty_bytes_with_origin(
    engine: &Engine,
    session_id: &str,
    data: &[u8],
    origin: InputOrigin,
) -> Result<(), String> {
    if data.len() > MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "Terminal input is {} bytes; the per-write limit is {MAX_PTY_INPUT_BYTES}",
            data.len()
        ));
    }
    let (writer, dead, telemetry) = {
        let guard = engine.lock_sessions();
        guard
            .get(session_id)
            .map(|session| {
                (
                    session.writer.clone(),
                    session.dead.clone(),
                    session.telemetry.clone(),
                )
            })
            .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?
    };
    #[cfg(unix)]
    let paste_state = engine
        .lock_sessions()
        .get(session_id)
        .map(|session| session.paste_state.clone())
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    note_erase_input(data);
    // Only a person's key that can end a dialog drops the one read off the
    // screen; agent/peer writes are refused while one is open.
    if origin == InputOrigin::Human && ends_dialog(data, false) {
        let (lock, cvar) = &*telemetry;
        if clear_agent_prompt(
            &mut lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        ) {
            cvar.notify_all();
        }
    }
    #[cfg(unix)]
    {
        input::write_with_paste_state(&writer, &dead, &paste_state, data)
    }
    #[cfg(not(unix))]
    {
        if dead.load(Ordering::Acquire) {
            return Err("Terminal session is closed".into());
        }
        let mut writer = writer
            .lock()
            .map_err(|e| format!("Terminal writer lock error: {e}"))?;
        writer
            .write_all(data)
            .map_err(|e| format!("Failed to write to terminal: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("Failed to flush terminal: {e}"))?;
        Ok(())
    }
}

/// Resizes a PTY session.
pub fn resize_session(
    state: &TerminalSessions,
    session_id: &str,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    if let Some(remote) = state.remote_session(session_id) {
        return remote.resize(rows, cols);
    }
    #[cfg(unix)]
    {
        let out = state.host.resize_blocking(session_id, rows, cols);
        if out.is_ok() {
            state.orchestration.resize(session_id, rows, cols);
        }
        out
    }
    #[cfg(not(unix))]
    {
        engine_resize_session(&state.engine, session_id, rows, cols)
    }
}

pub(in crate::terminal) fn engine_resize_session(
    engine: &Engine,
    session_id: &str,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    // The map is let go before the master is waited for: one session's busy
    // master must not stall list, write, kill and attach for all the others.
    let (master, entry_rows, entry_cols, entry_mark) = engine
        .lock_sessions()
        .get(session_id)
        .map(|session| {
            (
                session.master.clone(),
                session.rows.clone(),
                session.cols.clone(),
                session.size_mark.clone(),
            )
        })
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    // Bounded, like a write's wait for its lock: the lane that calls this is
    // one thread, and a master lock that never came free must make this resize
    // fail, not take every later resize of the session down with it.
    let size = bounded_pty_size(rows, cols);
    let resized = {
        let held = lock_within(&master, MASTER_LOCK_BUDGET)?;
        held.as_ref()
            .ok_or_else(|| MASTER_CLOSED.to_string())?
            .resize(size)
    };
    resized.map_err(|e| format!("Failed to resize terminal: {e}"))?;
    if entry_rows.load(Ordering::Acquire) != size.rows
        || entry_cols.load(Ordering::Acquire) != size.cols
    {
        entry_mark.note_resize(size.cols);
    }
    entry_rows.store(size.rows, Ordering::Release);
    entry_cols.store(size.cols, Ordering::Release);
    engine.orchestration.resize(session_id, rows, cols);
    Ok(())
}

/// Takes `lock` within `budget`, recovering a poisoned one (a PTY master holds
/// no state a panic could leave half-written).
fn lock_within<T: ?Sized>(
    lock: &Mutex<T>,
    budget: Duration,
) -> Result<std::sync::MutexGuard<'_, T>, String> {
    let deadline = Instant::now() + budget;
    loop {
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Terminal is busy; the resize gave up after {}ms",
                        budget.as_millis()
                    ));
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

/// A session's master lock, held by a thread of its own until released or
/// dropped. For tests that need the one lock a resize waits on to be busy
/// without reaching into the session map.
#[doc(hidden)]
pub struct MasterHold {
    release: Option<std::sync::mpsc::Sender<()>>,
    holder: Option<thread::JoinHandle<()>>,
    /// Held in the terminal host instead: released by asking it.
    #[cfg(unix)]
    remote: Option<(host::client::HostClient, String)>,
}

impl MasterHold {
    /// Lets go of the lock and waits for the holding thread to end.
    pub fn release(mut self) {
        self.finish();
    }

    #[cfg(unix)]
    pub(crate) fn remote(host: host::client::HostClient, session_id: String) -> Self {
        Self {
            release: None,
            holder: None,
            remote: Some((host, session_id)),
        }
    }

    fn finish(&mut self) {
        #[cfg(unix)]
        if let Some((host, session_id)) = self.remote.take() {
            host.release(&session_id);
        }
        drop(self.release.take());
        if let Some(holder) = self.holder.take() {
            let _ = holder.join();
        }
    }
}

impl Drop for MasterHold {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The size the kernel holds for `session_id`'s PTY, as `(rows, cols)`. For
/// tests that need to know which of many resizes was applied last.
#[doc(hidden)]
pub fn pty_size(state: &TerminalSessions, session_id: &str) -> Result<(u16, u16), String> {
    #[cfg(unix)]
    {
        state.host.size(session_id)
    }
    #[cfg(not(unix))]
    {
        engine_pty_size(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_pty_size(
    engine: &Engine,
    session_id: &str,
) -> Result<(u16, u16), String> {
    let master = engine
        .lock_sessions()
        .get(session_id)
        .map(|session| session.master.clone())
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    let size = {
        let held = lock_within(&master, MASTER_LOCK_BUDGET)?;
        held.as_ref()
            .ok_or_else(|| MASTER_CLOSED.to_string())?
            .get_size()
    }
    .map_err(|e| format!("Failed to read the terminal size: {e}"))?;
    Ok((size.rows, size.cols))
}

/// Takes `session_id`'s master lock on a thread of its own and returns once it
/// is held.
#[doc(hidden)]
pub fn hold_master(state: &TerminalSessions, session_id: &str) -> Result<MasterHold, String> {
    #[cfg(unix)]
    {
        state.host.hold(session_id)
    }
    #[cfg(not(unix))]
    {
        engine_hold_master(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_hold_master(
    engine: &Engine,
    session_id: &str,
) -> Result<MasterHold, String> {
    let master = engine
        .lock_sessions()
        .get(session_id)
        .map(|session| session.master.clone())
        .ok_or_else(|| format!("Terminal session '{session_id}' not found"))?;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let holder = thread::Builder::new()
        .name("master-hold".into())
        .spawn(move || {
            let _guard = master
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = held_tx.send(());
            // Ends when the sender is dropped or sends.
            let _ = released.recv();
        })
        .map_err(|e| e.to_string())?;
    held_rx
        .recv()
        .map_err(|_| "the master hold thread ended before locking".to_string())?;
    Ok(MasterHold {
        release: Some(release),
        holder: Some(holder),
        #[cfg(unix)]
        remote: None,
    })
}

/// Kills a PTY session.
///
/// Signals only the still-owned child and its verified foreground tty group.
/// Waits for the reader to reap the child and release capacity before success;
/// a timeout retains ownership so a retry cannot signal an unrelated process.
///
/// Every close names the route it came by (`origin`). It is logged with the
/// session, its launcher and repository, written to the lifecycle log, and
/// kept on the session's ledger row (`closed_by`). A protected session is
/// spared by the routes that respect protection (`KillOrigin::respects_protection`):
/// nothing is signalled and the answer is [`KillOutcome::SkippedProtected`],
/// which the caller reports with [`lifecycle::skipped_protected_message`].
pub fn kill_session(
    state: &TerminalSessions,
    session_id: &str,
    origin: KillOrigin,
) -> Result<KillOutcome, String> {
    kill_session_as(state, session_id, origin, None)
}

/// `id` as a log field: itself when it is one [`next_session_id`] could have
/// minted, otherwise a fixed word, so an arbitrary IPC string is never logged.
fn loggable_id(id: &str) -> &str {
    if is_session_id(id) {
        id
    } else {
        "invalid-id"
    }
}

/// A caller as a log field: a session id when it is one, else `external`.
fn loggable_caller(caller: &str) -> &str {
    if is_session_id(caller) {
        caller
    } else {
        "external"
    }
}

/// [`kill_session`] naming who asked: `caller` is the agent session (or
/// external caller) behind an agent close, recorded beside the origin.
pub fn kill_session_as(
    state: &TerminalSessions,
    session_id: &str,
    origin: KillOrigin,
    caller: Option<&str>,
) -> Result<KillOutcome, String> {
    let ledger = state.session_ledger();
    let brief = ledger.brief(session_id);
    // A session the ledger never recorded (an orchestrated child) is described
    // from the host's listing instead, so its close is never anonymous.
    let (launcher, repo) = match &brief {
        Some(b) => (b.launcher.clone(), b.repo_path.clone()),
        None => list_sessions(state)
            .ok()
            .and_then(|listed| listed.into_iter().find(|s| s.id == session_id))
            .map_or_else(
                || ("unknown".to_owned(), "unknown".to_owned()),
                |s| (s.launcher.unwrap_or_else(|| "shell".into()), s.repo),
            ),
    };
    // Logged only as a validated id: the argument comes over IPC, and a
    // string no session could have been named must not reach the log verbatim.
    let who = loggable_id(session_id);
    let caller_text = caller.map_or("none", loggable_caller);
    if origin.respects_protection() && brief.as_ref().is_some_and(|b| b.protected) {
        log::info!(
            target: "terminal",
            "terminal close skipped, session is protected: session={who} origin={origin} caller={caller_text} launcher={launcher} repo={repo}"
        );
        ledger.record_lifecycle(
            "kill_skipped_protected",
            serde_json::json!({
                "session_id": who,
                "origin": origin,
                "caller": caller_text,
                "launcher": launcher,
                "repo": repo,
            }),
        );
        return Ok(KillOutcome::SkippedProtected);
    }
    log::info!(
        target: "terminal",
        "terminal close requested: session={who} origin={origin} caller={caller_text} launcher={launcher} repo={repo}"
    );
    ledger.set_closed_by(session_id, origin);
    ledger.record_lifecycle(
        "kill_request",
        serde_json::json!({
            "session_id": who,
            "origin": origin,
            "caller": caller_text,
            "launcher": launcher,
            "repo": repo,
        }),
    );
    // Closing a remote runner tab detaches the local view while leaving
    // the remote session running (matching tmux tab-close semantics so
    // reopening a tab reattaches via `Request::Attach`).
    if let Some(remote) = state.unregister_remote_session(session_id) {
        let _ = remote.detach();
        state.orchestration.mark_ended(session_id, None);
        return Ok(KillOutcome::Killed);
    }
    #[cfg(unix)]
    {
        state.host.kill(session_id)?;
    }
    #[cfg(not(unix))]
    {
        engine_kill_session(&state.engine, session_id)?;
    }
    state.orchestration.mark_ended(session_id, None);
    Ok(KillOutcome::Killed)
}

pub(in crate::terminal) fn engine_kill_session(
    engine: &Engine,
    session_id: &str,
) -> Result<(), String> {
    let handles = {
        let guard = engine.lock_sessions();
        guard.get(session_id).map(|s| {
            (
                s.child.clone(),
                s.master.clone(),
                s.flow.clone(),
                s.dead.clone(),
                s.closing.clone(),
            )
        })
    };
    if let Some((child, master, flow, dead, closing)) = handles {
        log::info!(target: "terminal", "terminal close requested");
        // Marked before the first signal, not after: the reader that sees the
        // child die reads this flag to tell a close GitPulse asked for from an
        // external death, and a reader finishing between the signal and the
        // store would count our own hangup as someone else's kill.
        dead.store(true, Ordering::SeqCst);
        terminate_pty_child(&child, &master, &closing)?;
        flow.stop();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let present = engine.lock_sessions().contains_key(session_id);
            if !present {
                break;
            }
            if Instant::now() >= deadline {
                return Err("Terminal process has not finished cleanup; retry Close".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

/// Application exit closes every owned PTY before the runtime disappears.
///
/// Logged and recorded as one [`KillOrigin::QuitStopAll`] request naming the
/// sessions it could list; it never skips a protected one (quit semantics).
pub fn shutdown_sessions(state: &TerminalSessions) -> Result<(), String> {
    let ledger = state.session_ledger();
    let ids: Vec<String> = live_session_ids(state);
    log::info!(
        target: "terminal",
        "terminal close requested: origin={} sessions={} ids={ids:?}",
        KillOrigin::QuitStopAll,
        ids.len()
    );
    ledger.record_lifecycle(
        "kill_request",
        serde_json::json!({ "origin": KillOrigin::QuitStopAll, "session_ids": ids }),
    );
    ledger.set_closed_by_many(&ids, KillOrigin::QuitStopAll);
    #[cfg(unix)]
    {
        state.host.stop_all()
    }
    #[cfg(not(unix))]
    {
        engine_shutdown_sessions(&state.engine)
    }
}

pub(in crate::terminal) fn engine_shutdown_sessions(engine: &Engine) -> Result<(), String> {
    let ids: Vec<String> = engine.lock_sessions().keys().cloned().collect();
    // Every session at once: each close waits for its own reader (a hangup
    // grace plus a reap), and quitting with a full dock one session after
    // another cost that wait once per session. At most MAX_PTY_SESSIONS threads.
    let failures = thread::scope(|scope| {
        let closes: Vec<_> = ids
            .iter()
            .map(|id| scope.spawn(move || engine_kill_session(engine, id).is_err()))
            .collect();
        closes
            .into_iter()
            .map(|close| close.join().unwrap_or(true))
            .filter(|failed| *failed)
            .count()
    });
    // Drain even after a failure: a session that did close still has to give
    // its slot back before the runtime goes.
    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.active_sessions.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let remaining = engine.active_sessions.load(Ordering::Acquire);
    match (failures, remaining) {
        (0, 0) => Ok(()),
        (0, remaining) => Err(format!(
            "{remaining} terminal processes have not finished cleanup"
        )),
        (failures, _) => Err(format!("Could not stop {failures} terminal sessions")),
    }
}

/// How many times `session_id`'s reader has woken from an idle wait. `None`
/// for a session that is not (or no longer) open. An idle session's reader
/// sleeps until output, an exit or its safety net, so this does not move.
pub fn reader_wakeups(state: &TerminalSessions, session_id: &str) -> Option<u64> {
    #[cfg(unix)]
    {
        state.host.wakeups(session_id).unwrap_or_else(|error| {
            panic!("the terminal host's reader could not be asked: {error}")
        })
    }
    #[cfg(not(unix))]
    {
        engine_reader_wakeups(&state.engine, session_id)
    }
}

pub(in crate::terminal) fn engine_reader_wakeups(engine: &Engine, session_id: &str) -> Option<u64> {
    engine
        .lock_sessions()
        .get(session_id)
        .map(|s| s.wakeups.load(Ordering::Relaxed))
}

/// Longest list of hidden sessions accepted from the view: far past the
/// session cap, a bound on an IPC-supplied list rather than a product limit.
const MAX_BACKGROUND_REPORT: usize = 256;

/// The view reports which of its sessions are on a tab nobody is looking at.
/// Their output is batched harder (`HIDDEN_MAX_HOLD`); every other session,
/// including one the view has never mentioned, is treated as seen. The list
/// is the whole truth each time, so a session that left it is visible again.
pub fn set_background_sessions(state: &TerminalSessions, session_ids: &[String]) {
    #[cfg(unix)]
    {
        let bounded = &session_ids[..session_ids.len().min(MAX_BACKGROUND_REPORT)];
        state.host.set_background(bounded);
    }
    #[cfg(not(unix))]
    {
        engine_set_background_sessions(&state.engine, session_ids);
    }
}

pub(in crate::terminal) fn engine_set_background_sessions(engine: &Engine, session_ids: &[String]) {
    let hidden: std::collections::HashSet<&str> = session_ids
        .iter()
        .take(MAX_BACKGROUND_REPORT)
        .map(String::as_str)
        .collect();
    for (id, session) in engine.lock_sessions().iter() {
        session
            .hidden
            .store(hidden.contains(id.as_str()), Ordering::Relaxed);
    }
}

/// Acknowledgements release only bytes already emitted for this session.
pub fn acknowledge_output(
    state: &TerminalSessions,
    session_id: &str,
    bytes: usize,
) -> Result<(), String> {
    if let Some(remote) = state.remote_session(session_id) {
        return remote.ack(bytes);
    }
    #[cfg(unix)]
    {
        state.host.ack(session_id, bytes)
    }
    #[cfg(not(unix))]
    {
        engine_acknowledge_output(&state.engine, session_id, bytes)
    }
}

pub(in crate::terminal) fn engine_acknowledge_output(
    engine: &Engine,
    session_id: &str,
    bytes: usize,
) -> Result<(), String> {
    let flow = engine
        .lock_sessions()
        .get(session_id)
        .map(|s| s.flow.clone());
    // Final renderer callbacks can arrive after EOF removed the session.
    if let Some(flow) = flow {
        flow.acknowledge(bytes)?;
    }
    Ok(())
}

/// Internal PTY engine entry points used directly by `host::server` (Unix)
/// and by [`TerminalSessions`] on non-Unix platforms.
#[cfg_attr(not(unix), allow(unused_imports))]
pub(in crate::terminal) mod engine {
    #[cfg(any(not(unix), test))]
    pub(in crate::terminal) use super::engine_start_session as start_session;
    pub(in crate::terminal) use super::{
        default_shell, engine_acknowledge_output as acknowledge_output,
        engine_attach_session as attach_session,
        engine_attach_tracked_session as attach_tracked_session, engine_detach_all as detach_all,
        engine_detach_session as detach_session, engine_hold_master as hold_master,
        engine_kill_session as kill_session, engine_list_sessions as list_sessions,
        engine_pty_size as pty_size, engine_reader_wakeups as reader_wakeups,
        engine_resize_session as resize_session, engine_session_context as session_context,
        engine_session_listening_ports as session_listening_ports,
        engine_set_background_sessions as set_background_sessions,
        engine_shutdown_sessions as shutdown_sessions, MasterHold,
    };
    #[cfg(unix)]
    pub(in crate::terminal) use super::{
        engine_hosted_session_snapshot as hosted_session_snapshot,
        engine_session_telemetry as session_telemetry, engine_start_unobserved as start_unobserved,
        engine_write_pty_bytes as write_pty_bytes,
    };
}

/// Whether the session's own process has exited. Reaping here is safe: the
/// status is retained, so `finalize_pty_session`'s `try_wait` still reports it.
#[cfg(unix)]
fn child_has_exited(child: &Arc<Mutex<Box<dyn Child + Send + Sync>>>) -> bool {
    matches!(
        child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_wait(),
        Ok(Some(_))
    )
}

/// How long a terminal's jobs get between the hangup and the kill. An agent
/// CLI runs its SessionEnd hooks and flushes its transcript on SIGHUP, which
/// takes seconds, not the 200 ms `portable_pty` leaves before its own SIGKILL.
/// The wait ends as soon as every job has gone, so only a job that ignores the
/// hangup pays all of it.
pub(crate) const HANGUP_GRACE: Duration = Duration::from_millis(2500);

/// Counts the closes in progress on one session. While it is above zero only a
/// closer reaps the shell: the reader's exit check and its final reap wait,
/// and a context read answers that the terminal is closing.
///
/// A close must not hold the shell's lock for its whole grace (a context read
/// or a second close waited out seconds behind a stubborn job), yet it relies
/// on the shell staying unreaped from the first signal to the last: an
/// unreaped leader keeps its pid, and so the session it leads, from being
/// reused while a signal is aimed at that session. This is that guarantee
/// without the lock.
struct ClosingGuard(Arc<AtomicUsize>);

impl ClosingGuard {
    fn enter(closing: &Arc<AtomicUsize>) -> Self {
        closing.fetch_add(1, Ordering::SeqCst);
        Self(closing.clone())
    }
}

impl Drop for ClosingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How often a Windows session's console watcher looks for its shell's exit.
#[cfg(windows)]
const CONSOLE_EXIT_POLL: Duration = Duration::from_millis(50);

/// Closes a Windows session's pseudoconsole once its shell has exited, so the
/// session can end.
///
/// ConPTY ends its output pipe only when the pseudoconsole closes, and
/// portable-pty closes it when the last master is dropped (`PsuedoCon`'s
/// `Drop`; the slave is dropped right after spawn). The session held that
/// master until its reader ended, and the reader ended only at the pipe's end:
/// a shell that exited, or that Close terminated, left its session open for
/// good, and every Close answered "retry Close" (E2E run 45847340460: `terminal
/// close requested`, then no `terminal session ended`). Taking the master out
/// once the shell has exited closes the console; the pipe then drains to its
/// end and the reader finishes the session through the ordinary path.
///
/// `before_close` runs once, just before the console is closed: what the
/// console still waits for must reach it first (see `cursor_query::ViewAnswers`).
#[cfg(windows)]
fn close_console_when_the_shell_exits(
    session_id: &str,
    child: &Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    master: &SharedMaster,
    before_close: impl FnOnce() + Send + 'static,
) {
    let mut before_close = Some(before_close);
    let child = Arc::clone(child);
    let master = Arc::downgrade(master);
    let session = session_id.to_owned();
    let spawned = crate::supervisor::spawn_one_of_many(
        format!("terminal-console-{session_id}"),
        "terminal console close",
        move || loop {
            // Gone with its session: nothing left to close.
            let Some(held) = master.upgrade() else {
                return;
            };
            let exited = child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_wait();
            match exited {
                Ok(None) => {
                    drop(held);
                    thread::sleep(CONSOLE_EXIT_POLL);
                }
                Ok(Some(status)) => {
                    // Each step of the close is on record with its time, so a
                    // session that still does not end says which step stalled:
                    // this line without the next is a close that never
                    // returned; both without "terminal session ended" is a
                    // console that closed and left its output pipe open.
                    log::info!(target: "terminal", "terminal shell exited ({status:?}); closing its console: session={session}");
                    if let Some(before_close) = before_close.take() {
                        before_close();
                    }
                    let console = held
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    let closing = Instant::now();
                    // Outside the lock: closing waits for the reader to drain
                    // what the console still holds.
                    let had_console = console.is_some();
                    drop(console);
                    log::info!(
                        target: "terminal",
                        "terminal console closed in {} ms (it was {}): session={session}",
                        closing.elapsed().as_millis(),
                        if had_console { "open" } else { "already closed" },
                    );
                    return;
                }
                Err(error) => {
                    log::warn!(target: "terminal", "could not tell whether a terminal's shell exited; its console stays open: {error}");
                    return;
                }
            }
        },
    );
    if let Err(error) = spawned {
        log::warn!(target: "terminal", "a terminal's console will not close when its shell exits: {error}");
    }
}

fn terminate_pty_child(
    child: &Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    master: &SharedMaster,
    closing: &Arc<AtomicUsize>,
) -> Result<(), String> {
    terminate_pty_child_within(child, master, closing, HANGUP_GRACE)
}

fn terminate_pty_child_within(
    child: &Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    master: &SharedMaster,
    closing: &Arc<AtomicUsize>,
    grace: Duration,
) -> Result<(), String> {
    // Before the first look at the shell and until this returns: nothing else
    // reaps it, so its pid, and the session it leads, cannot be reused under
    // this call, with or without the lock below. A panic elsewhere must not
    // make the terminal unkillable.
    let _closing = ClosingGuard::enter(closing);
    let lock = || {
        child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut shell = lock();
    if shell.try_wait().map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // The shell is a session leader only when it still owns the tty; a
        // reused pid or an unrelated session is never signalled.
        let session = shell
            .process_id()
            .and_then(|p| i32::try_from(p).ok())
            // SAFETY: getsid takes a numeric id and reads nothing else.
            .filter(|pid| *pid > 1 && unsafe { libc::getsid(*pid) } == *pid);
        if let Some(sid) = session {
            // The lock is held to list and signal the session and to list and
            // kill what is left, and released for the wait between them.
            if let Some(hung) = jobs::hang_up(sid, &foreground::session_members) {
                drop(shell);
                let gone = jobs::wait_for_exit(hung, grace, &foreground::session_members);
                shell = lock();
                if !gone {
                    jobs::kill_stragglers(sid, &foreground::session_members);
                }
            }
        }
    }
    let _ = master;
    #[cfg(not(unix))]
    let _ = grace;
    // The shell may have gone with its jobs; there is nothing left to signal.
    if shell.try_wait().map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        stop_leader(&mut shell)
    }
    // The shell itself: `kill` hangs it up before it kills it.
    #[cfg(not(unix))]
    {
        shell.kill().map_err(|e| {
            log::warn!(target: "terminal", "could not signal terminal child: {e}");
            format!("Could not stop terminal process: {e}")
        })
    }
}

/// How long the session leader has after its hangup before it is killed: what
/// `portable_pty`'s own `kill` allowed, which this replaces.
#[cfg(unix)]
const LEADER_HANGUP_WAIT: Duration = Duration::from_millis(200);

/// Hangs up the session's own process, then kills it if the hangup did not end
/// it — through `procguard::signal`, the one primitive every signal the app
/// (and the terminal host) sends goes through, never `portable_pty`'s raw
/// `kill(2)`. The caller holds the child's lock and has seen it unreaped, so
/// the pid is still this child's; the start time read here is what
/// `signal_process` re-checks at each signal.
///
/// The shell is often already on its way out: the hangup of its session's
/// jobs reaches it too, and on macOS a killed process blocked on a full tty
/// cannot finish exiting until the reader drains it, which starts only once
/// this close returns. An exiting process, and a zombie, cannot be described by
/// the process table, so the guarded primitive refuses to signal it — where a
/// raw `kill(2)` would have "succeeded" at nothing. This child is unreaped and
/// its lock is held, so its pid cannot belong to anyone else: one the table
/// cannot describe is exiting, needs no signal, and is left to the reaper. One
/// that never finishes is reported by the close's own cleanup deadline.
#[cfg(unix)]
fn stop_leader(shell: &mut Box<dyn Child + Send + Sync>) -> Result<(), String> {
    let pid = shell
        .process_id()
        .and_then(|p| i32::try_from(p).ok())
        .ok_or("The terminal process reports no id; it was not signalled")?;
    let Some(started) = start_of(pid) else {
        log::debug!(target: "terminal", "the terminal process is already exiting; nothing to signal");
        return Ok(());
    };
    if signal_leader(shell, pid, started, libc::SIGHUP)? {
        return Ok(());
    }
    if reaped_within(shell, LEADER_HANGUP_WAIT)? {
        return Ok(());
    }
    signal_leader(shell, pid, started, libc::SIGKILL).map(|_| ())
}

/// The start time the process table reports for `pid`, which
/// `signal_process` compares against the one recorded.
#[cfg(unix)]
fn start_of(pid: i32) -> Option<u64> {
    crate::sysload::procscan::probe_one(pid).map(|facts| facts.start_us)
}

/// Sends `signo` to the session leader through the guarded primitive.
/// `Ok(true)` when the child turned out to be gone already.
#[cfg(unix)]
fn signal_leader(
    shell: &mut Box<dyn Child + Send + Sync>,
    pid: i32,
    started: u64,
    signo: libc::c_int,
) -> Result<bool, String> {
    match crate::procguard::signal::signal_process(pid, started, &start_of, signo, "terminal close")
    {
        Ok(()) => Ok(false),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(true),
        // Refused because the table no longer describes it: exiting.
        Err(_) if start_of(pid).is_none() => Ok(true),
        Err(error) => {
            if reaped_within(shell, LEADER_HANGUP_WAIT)? {
                return Ok(true);
            }
            log::warn!(target: "terminal", "could not signal terminal child: {error}");
            Err(format!("Could not stop terminal process: {error}"))
        }
    }
}

/// Whether the child exits (and is reaped here) within `within`.
#[cfg(unix)]
fn reaped_within(
    shell: &mut Box<dyn Child + Send + Sync>,
    within: Duration,
) -> Result<bool, String> {
    let deadline = Instant::now() + within;
    loop {
        if shell.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// One-shot bounded command execution in `repo_path`.
pub fn run_terminal(
    repo_path: &str,
    args: &[String],
    timeout_secs: Option<u64>,
) -> Result<TerminalRunResult, CommandError> {
    run_terminal_inner(repo_path, args, timeout_secs, None, None)
}

/// Executes one command proposed by MANVI's local-model plane.
///
/// This is deliberately separate from [`run_terminal`], the user-owned
/// console. The app chooses the purpose, the backend validates the command
/// against that purpose, and every accepted command reaches the MANVI command
/// gate (not only Git). The allowlist remains authoritative because host
/// posture can demote a sidecar allowlist miss to an allow.
pub fn run_manvi_action(
    repo_path: &str,
    args: &[String],
    action_kind: ManviActionKind,
    timeout_secs: Option<u64>,
) -> Result<TerminalRunResult, CommandError> {
    run_manvi_action_cancellable(repo_path, args, action_kind, timeout_secs, None)
}

/// [`run_manvi_action`] that stops, with every process it started, once
/// `cancel` is set.
pub(crate) fn run_manvi_action_cancellable(
    repo_path: &str,
    args: &[String],
    action_kind: ManviActionKind,
    timeout_secs: Option<u64>,
    cancel: Option<&ReadCancel>,
) -> Result<TerminalRunResult, CommandError> {
    validate_manvi_action(args, action_kind)?;
    let repo = validate_repo(repo_path)?;
    validate_manvi_paths(&repo, args, action_kind)?;
    run_terminal_inner(repo_path, args, timeout_secs, Some(action_kind), cancel)
}

fn run_terminal_inner(
    repo_path: &str,
    args: &[String],
    timeout_secs: Option<u64>,
    manvi_action: Option<ManviActionKind>,
    cancel: Option<&ReadCancel>,
) -> Result<TerminalRunResult, CommandError> {
    if args.is_empty() {
        return Err("No command provided".into());
    }
    validate_argv_bounds(args)?;
    let repo = validate_repo(repo_path)?;
    let program = &args[0];
    if program.trim().is_empty() {
        return Err("Invalid program name".into());
    }

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let command_rendered = crate::harness::render_command(&arg_refs);

    // Git commands pass through the MANVI harness command gate.
    // Force pushes and other policy-violating git mutations are blocked.
    // Non-git commands bypass the harness gate (which only judges git commands)
    // and follow the deps/CI execution precedent.
    //
    // That includes wrapper programs: `sh -c 'git push --force'`, `env git ...`,
    // `xargs git ...` and the like are NOT gated, because only argv[0] is
    // classified and the inner command of a wrapper is deliberately not parsed.
    // The console is ungated for everything but git (and the Manvi actions,
    // which are allowlist-authoritative).
    //
    // argv[0] is classified case-insensitively (see `is_git_program`), so a
    // spelling like `GIT.EXE` is gated on a case-insensitive filesystem. On a
    // case-sensitive one `GIT` names no git, and gating it anyway is accepted
    // over-gating: this fails closed.
    let is_git = is_git_program(program);
    let should_gate = is_git || manvi_action.is_some();
    let (policy_verdict, gated) = if should_gate {
        match guard_command(repo_path, &judged_argv(&arg_refs, is_git)) {
            Ok(verdict) => (Some(verdict), true),
            Err(refusal) => {
                // Return honest refusal/failure if blocked or gate failed.
                return Err(refusal.into());
            }
        }
    } else {
        (None, false)
    };

    let timeout = timeout_secs
        .map(|s| Duration::from_secs(s).clamp(MIN_RUN_TIMEOUT, MAX_RUN_TIMEOUT))
        .unwrap_or(DEFAULT_RUN_TIMEOUT);

    let started = Instant::now();
    let outcome = match cancel {
        Some(cancel) => run_captured_cancellable(
            program,
            &arg_refs[1..],
            &repo,
            timeout,
            TERMINAL_TAIL_CAP_BYTES,
            cancel,
        ),
        None => run_captured_with_project(
            program,
            &arg_refs[1..],
            &repo,
            timeout,
            TERMINAL_TAIL_CAP_BYTES,
        ),
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    match outcome {
        Ok(RunOutcome::Finished(run)) => Ok(TerminalRunResult {
            command: command_rendered,
            gated,
            policy: policy_verdict,
            timed_out: false,
            cancelled: false,
            exit_code: Some(run.status_code),
            stdout_tail: run.stdout_tail,
            stderr_tail: run.stderr_tail,
            truncated: run.truncated,
            truncation_reason: run.truncation_reason,
            duration_ms,
        }),
        Ok(RunOutcome::TimedOut(dur)) => Ok(TerminalRunResult {
            command: command_rendered,
            gated,
            policy: policy_verdict,
            timed_out: true,
            cancelled: false,
            exit_code: None,
            stdout_tail: String::new(),
            stderr_tail: format!("Command timed out after {}s", dur.as_secs()),
            truncated: false,
            truncation_reason: None,
            duration_ms,
        }),
        Err(e) if cancel.is_some() && is_cancelled_error(&e) => Ok(TerminalRunResult {
            command: command_rendered,
            gated,
            policy: policy_verdict,
            timed_out: false,
            cancelled: true,
            exit_code: None,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
            truncated: false,
            truncation_reason: None,
            duration_ms,
        }),
        Err(e) => Err(e),
    }
}

/// The argv the command gate and the ledger judge. A spelling of git the
/// console accepts (`GIT.EXE`, `/usr/bin/GIT`, `git.cmd`) is judged as `git`:
/// the review gate and the ledger's action names match the literal `git`, so
/// the raw spelling would be gated but read as a non-git command by both. The
/// program that is spawned stays the one the caller named.
pub(crate) fn judged_argv<'a>(args: &[&'a str], is_git: bool) -> Vec<&'a str> {
    let mut judged = args.to_vec();
    if is_git {
        if let Some(program) = judged.first_mut() {
            *program = "git";
        }
    }
    judged
}

pub(crate) fn validate_argv_bounds(args: &[String]) -> Result<(), String> {
    if args.len() > TERMINAL_ARG_COUNT_CAP {
        return Err(format!(
            "Command has {} arguments; the limit is {TERMINAL_ARG_COUNT_CAP}",
            args.len()
        ));
    }
    let mut total = 0usize;
    for arg in args {
        if arg.len() > TERMINAL_ARG_BYTES_CAP {
            return Err(format!(
                "Command argument is {} bytes; the per-argument limit is {TERMINAL_ARG_BYTES_CAP}",
                arg.len()
            ));
        }
        if arg.chars().any(char::is_control) {
            return Err("Command arguments cannot contain control characters".into());
        }
        total = total.saturating_add(arg.len());
        if total > TERMINAL_ARGV_BYTES_CAP {
            return Err(format!(
                "Command argv exceeds the {TERMINAL_ARGV_BYTES_CAP}-byte limit"
            ));
        }
    }
    Ok(())
}

fn has_parent_or_absolute_path(value: &str) -> bool {
    let candidate = value.split_once('=').map_or(value, |(_, rhs)| rhs);
    if candidate.is_empty() || candidate.starts_with('-') {
        return false;
    }
    let path = std::path::Path::new(candidate);
    path.is_absolute()
        || candidate.starts_with("\\\\")
        || candidate.as_bytes().get(1) == Some(&b':')
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
}

fn command_is_one_of(args: &[String], allowed: &[&str]) -> bool {
    args.get(1)
        .map(|arg| allowed.contains(&arg.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Whether an allowed `go` or `cargo` command carries a flag that makes it run a
/// program the allowlist never saw. For go (one or two dashes): `-exec`, `-toolexec`,
/// `-overlay`, and the tool flag lists, except `-ldflags` holding only flags known to
/// name nothing ([`go_ldflags_are_plain`]). For cargo: `--config`, which can set a
/// runner or a compiler wrapper, and `-Z`, alone or bundled behind other short flags
/// (`-qZ`). `cargo tarpaulin --config` names tarpaulin's own settings file, and what
/// follows `--` in `cargo test` goes to the test binary.
fn toolchain_args_name_a_program(program: &str, args: &[String]) -> bool {
    let subcommand = args.get(1).map(String::as_str);
    let mut rest = args.iter().skip(1).map(String::as_str);
    while let Some(arg) = rest.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        if program == "cargo" {
            if arg == "--" && subcommand == Some("test") {
                return false;
            }
            // `-rZx` is `-r -Zx`, but in `-pZed` the rest is a value: only a flag that takes
            // one ends the bundle, so an unknown letter does not hide the `Z`.
            let unstable = name
                .strip_prefix('-')
                .filter(|short| !short.starts_with('-'))
                .and_then(|short| short.split_once('Z'))
                .is_some_and(|(before, _)| !before.contains(['p', 'j', 'F', 'C']));
            if unstable || (name == "--config" && subcommand != Some("tarpaulin")) {
                return true;
            }
            continue;
        }
        match name.strip_prefix("--").or_else(|| name.strip_prefix('-')) {
            Some("exec" | "toolexec" | "overlay" | "gcflags" | "asmflags" | "gccgoflags") => {
                return true
            }
            Some("ldflags") => {
                let flags = value.or_else(|| rest.next()).unwrap_or_default();
                if !go_ldflags_are_plain(flags) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether every linker flag is one that names no program or file: `-s`, `-w`, and
/// `-X importpath.name=value`. Anything else, quoting included, is not.
fn go_ldflags_are_plain(flags: &str) -> bool {
    let mut words = flags.split_whitespace();
    let mut any = false;
    while let Some(word) = words.next() {
        any = true;
        let assignment = match word {
            "-s" | "-w" => continue,
            "-X" => words.next(),
            _ => word.strip_prefix("-X="),
        };
        if !assignment.is_some_and(|a| {
            !a.starts_with('-') && a.contains('=') && !a.contains(['"', '\'', '\\'])
        }) {
            return false;
        }
    }
    any
}

/// `go test ...` or `go -C <dir> test ...`. `-C` must be first (see `go help`).
fn go_coverage_test_allowed(args: &[String]) -> bool {
    match args.get(1).map(String::as_str) {
        Some("test") => true,
        Some("-C") => {
            let dir = args.get(2).map(String::as_str).unwrap_or("");
            !dir.is_empty()
                && !dir.starts_with('-')
                && args.get(3).map(String::as_str) == Some("test")
        }
        _ => false,
    }
}

/// Coverage generation may mutate the host toolchain in exactly one way:
/// `cargo install cargo-llvm-cov --locked` (flag order may swap). Extra
/// crates, `--git`, `--path`, or a missing `--locked` are refused. Analysis
/// (`Coverage`) never calls this.
fn cargo_llvm_cov_install_allowed(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some("install") {
        return false;
    }
    let rest: Vec<&str> = args.iter().skip(2).map(String::as_str).collect();
    rest.len() == 2 && rest.contains(&"--locked") && rest.contains(&"cargo-llvm-cov")
}

/// `python -m venv .venv` — creating the project's own virtualenv.
///
/// The target directory is pinned to the two conventional names rather than
/// "any repository-relative path": coverage generation has exactly one reason
/// to create a virtualenv, and a free-form path would let plan text scatter
/// interpreters through the checkout.
/// Resolves a bare program name against the process PATH to its canonical
/// path, leaving out what is inside the repository at `repo`: only then does
/// the repository have no say in it, which is what makes it usable as a trust
/// anchor.
fn resolve_on_path(repo: &std::path::Path, program: &str) -> Option<std::path::PathBuf> {
    let found = crate::engine::process::find_on_path_outside(path_candidates(program), repo)?;
    std::fs::canonicalize(found).ok()
}

/// Spellings of `program` to look for in one PATH directory.
///
/// Windows resolves a bare program name through an executable suffix: the file
/// on disk is `python3.exe`, and joining the bare name matched nothing there,
/// so the PATH identity check below could never succeed on Windows at all.
/// Only `.exe` is added, deliberately — the wider `PATHEXT` set would let this
/// resolve a `.bat`/`.cmd` shim, and the only caller is deciding which binary
/// it is willing to execute.
fn path_candidates(program: &str) -> Vec<String> {
    let direct = program.to_string();
    if cfg!(windows) && !program.contains('.') {
        vec![format!("{program}.exe"), direct]
    } else {
        vec![direct]
    }
}

/// Upper bound on an interpreter this will read in order to compare it.
/// CPython's launcher is well under a megabyte on every platform.
const MAX_INTERPRETER_BYTES: u64 = 32 * 1024 * 1024;

/// Whether two paths hold the same program, byte for byte.
///
/// Length is compared first, so the common mismatch costs two stats rather
/// than two reads. A zero-length file matches nothing: an empty "interpreter"
/// is never the program that would otherwise have run.
fn same_program_bytes(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !meta_a.is_file() || !meta_b.is_file() || meta_a.len() == 0 {
        return false;
    }
    if meta_a.len() != meta_b.len() || meta_a.len() > MAX_INTERPRETER_BYTES {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Whether `target` is an unmodified copy of a virtualenv launcher shipped by
/// the Python installation that `host` belongs to.
///
/// Windows `python -m venv` does not copy the interpreter into the virtualenv.
/// It copies a launcher, which reads `pyvenv.cfg` at run time and re-executes
/// the real interpreter. Measured on CPython 3.12.10: the base install's
/// `python.exe` is 104,952 bytes, the virtualenv's is 274,424, and the latter
/// is byte-identical to `<install>\Lib\venv\scripts\nt\python.exe`.
///
/// The directory is scanned rather than a file name assumed: the launcher is
/// named `python.exe` there in 3.12 and `venvlauncher.exe` in older releases,
/// and a name list would silently stop matching on the next rename. Scanning
/// admits nothing extra — the bytes still have to equal a file the trusted
/// installation ships.
fn is_shipped_venv_launcher(host: &std::path::Path, target: &std::path::Path) -> bool {
    let Some(install) = host.parent() else {
        return false;
    };
    let launchers = install.join("Lib").join("venv").join("scripts").join("nt");
    let Ok(entries) = std::fs::read_dir(launchers) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_file())
            && same_program_bytes(&entry.path(), target)
    })
}

/// True when `name` is a Python interpreter's file name (`python`, `python3`,
/// `python3.14`, `python3.14t`), and not some other executable a symlink was
/// pointed at. This is what separates a virtualenv from `.venv/bin/python`
/// aimed at `/bin/sh`.
fn is_python_interpreter_name(name: &str) -> bool {
    let name = name.trim_suffix(".exe");
    if name == "python" || name == "python3" {
        return true;
    }
    name.strip_prefix("python3.")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// True when the virtualenv's interpreter resolves to a Python that GitPulse
/// is willing to execute.
///
/// Every way to qualify starts from the same property: the process GitPulse
/// executes must be the interpreter that would have run anyway. A virtualenv
/// changes which site-packages are imported, not which binary runs.
///
/// The target must be named like a Python in every case. Then one of:
///
/// 1. It IS the Python on PATH — the same canonical path. Exact, and true
///    whenever GitPulse runs from a shell.
/// 2. It resolves somewhere outside the repository and its other checkouts.
///    This exists because (1) silently fails for an installed app: a macOS app
///    launched from Finder
///    inherits launchd's PATH, not the user's shell PATH, so anchoring only on
///    (1) made GitPulse refuse the very virtualenv it had just created — but
///    only once installed, which is the configuration users actually run.
/// 3. It is byte-for-byte a host interpreter, when it resolves INSIDE the
///    repository.
///
/// (3) exists because `python -m venv` does not build the same thing on every
/// platform. On Unix it symlinks `.venv/bin/python` out to the host toolchain,
/// which is what (2) is about. On Windows it COPIES `python.exe` into
/// `.venv\Scripts\`, so the target is repository-resident and (2) refused
/// every real virtualenv there — Python coverage could not run at all.
///
/// Windows `venv` does not even copy the interpreter — it installs a launcher
/// that re-executes the real one — so the comparison is against every file the
/// trusted installation ships for that purpose, found by scanning its
/// `Lib\venv\scripts\nt` directory. `pyvenv.cfg` is required to exist, as the
/// marker of a real virtualenv, but is never read: it is repository content,
/// and nothing a repository writes should be able to nominate the bytes
/// GitPulse will execute. A repository that drops a payload at the virtualenv
/// spelling fails every branch — the bytes are not the host interpreter's and
/// not any launcher the host ships.
///
/// SECURITY IMPACT: this is the one path on which GitPulse will execute a file
/// that lives inside the opened repository. Byte equality with a qualifying
/// host interpreter is the whole of what makes that safe — weaken it and the
/// Windows virtualenv spelling becomes an arbitrary execution primitive.
/// Writing a hostile binary named `python3` outside the repository already
/// requires the code execution this check exists to prevent.
fn resolves_to_trusted_python(repo: &std::path::Path, interpreter: &std::path::Path) -> bool {
    let Ok(target) = std::fs::canonicalize(interpreter) else {
        return false;
    };
    let hosts: Vec<std::path::PathBuf> = ["python3", "python"]
        .iter()
        .filter_map(|name| resolve_on_path(repo, name))
        .collect();
    if hosts.contains(&target) {
        return true;
    }
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !is_python_interpreter_name(name) {
        return false;
    }
    // The repository's other checkouts count as the repository.
    if crate::engine::process::is_outside_repository(&target, repo) {
        return true;
    }
    // Repository-resident: admitted only as bytes the trusted host
    // installation itself ships — either the interpreter, or the virtualenv
    // launcher it installs in place of one. `pyvenv.cfg` is deliberately not
    // consulted: it is repository content, and nothing a repository writes
    // should be able to nominate what GitPulse will execute.
    hosts
        .iter()
        .any(|host| same_program_bytes(host, &target) || is_shipped_venv_launcher(host, &target))
}

/// Validates the project virtualenv's interpreter as a program.
///
/// Canonical containment — the rule every other repository-local program is
/// held to — is the wrong test here and would reject every real virtualenv:
/// `python -m venv` builds `.venv/bin/python` as a symlink *out* to the host
/// toolchain, by construction. So the property is preserved a different way
/// rather than dropped. Three things must hold:
///
/// 1. the venv directory carries `pyvenv.cfg`, the marker of a real
///    virtualenv rather than a directory shaped like one;
/// 2. the interpreter path exists inside the repository, lexically; and
/// 3. it is the same program as `python3`/`python` on PATH — see
///    [`resolves_to_trusted_python`] for what "same" means on each platform.
///
/// (3) is the load-bearing one. It means the process GitPulse executes is the
/// interpreter it would have executed regardless — the virtualenv changes
/// which site-packages get imported, not which binary runs. A repository that
/// ships `.venv/bin/python` as a symlink to `/bin/sh`, to a checked-in
/// payload, or to any other interpreter fails it and is refused.
pub(crate) fn check_venv_interpreter(
    repo: &std::path::Path,
    relative: &str,
) -> Result<(), &'static str> {
    let Some(venv_dir) = relative.split('/').next().filter(|dir| !dir.is_empty()) else {
        return Err("has no virtualenv directory");
    };
    // Presence only. Its CONTENTS are never read: it is repository content,
    // and nothing a repository writes should influence what gets executed.
    match sandbox_join_canonical(repo, &format!("{venv_dir}/pyvenv.cfg")) {
        Ok(cfg) if cfg.is_file() => {}
        _ => return Err("is not inside a virtualenv (no pyvenv.cfg)"),
    }
    let Ok(interpreter) = sandbox_join(repo, relative) else {
        return Err("is not a repository-relative path");
    };
    if !interpreter.is_file() {
        return Err("is not a repository file");
    }
    if !resolves_to_trusted_python(repo, &interpreter) {
        return Err("does not resolve to a Python interpreter outside the repository");
    }
    Ok(())
}

fn validate_venv_interpreter(
    repo: &std::path::Path,
    relative: &str,
    kind: ManviActionKind,
) -> Result<(), String> {
    check_venv_interpreter(repo, relative).map_err(|detail| {
        format!(
            "MANVI {} action refused: virtualenv interpreter '{relative}' {detail}; Waylode will not execute it",
            kind.label()
        )
    })
}

/// Single owner of "is this program a repository file rather than a PATH
/// name". Three checks must agree on it — the executable-path refusal, the
/// allowlist match, and path validation — and they previously each carried
/// their own literal list, which is how the vendored phpunit and venv
/// interpreter the scanner plans could be accepted by one and refused by
/// another.
fn program_is_repo_local(program_raw: &str) -> bool {
    repo_local_program(&normalized_program(program_raw)).is_some()
}

fn python_venv_create_allowed(args: &[String]) -> bool {
    args.len() == 4
        && args.get(2).map(String::as_str) == Some("venv")
        && args
            .get(3)
            .is_some_and(|dir| VENV_DIR_NAMES.contains(&dir.as_str()))
}

/// `<repo venv>/bin/python -m pip install pytest pytest-cov`.
///
/// `pip install` is absent from every other allowlist arm on purpose. This is
/// the single pinned exception and it is refused outright unless the
/// interpreter is the repository's own virtualenv: installing into whatever
/// interpreter happens to be on PATH mutates the host Python (and on a
/// PEP 668 system fails or demands `--break-system-packages`), which is not a
/// trade a coverage panel may make. The package set is fixed, so this cannot
/// become a general package installer.
fn pip_coverage_install_allowed(args: &[String], interpreter_is_repo_local: bool) -> bool {
    if !interpreter_is_repo_local {
        return false;
    }
    if args.get(3).map(String::as_str) != Some("install") {
        return false;
    }
    let packages: Vec<&str> = args.iter().skip(4).map(String::as_str).collect();
    // Two pinned sets, not a general installer: the pytest toolchain for the
    // Python family and gcovr for the C/C++ one. Both are rendered into the
    // planner's command text from these same slices.
    !packages.is_empty()
        && packages
            .iter()
            .all(|pkg| PYTEST_PACKAGES.contains(pkg) || GCOVR_PACKAGES.contains(pkg))
}

/// `cmake -S . -B build-gitpulse-coverage -DCMAKE_*_FLAGS=--coverage` and
/// `cmake --build build-gitpulse-coverage`.
///
/// Pinned to the two shapes the planner emits. Notably NOT permitted: any
/// `-D` other than the three flag variables and the build type, `--install`
/// (which writes outside the build directory), `-P` (which executes an
/// arbitrary CMake script), and any build directory other than the managed
/// one — a configure into the project's own `build/` would silently replace a
/// developer's build with an instrumented one.
fn cmake_coverage_allowed(args: &[String]) -> bool {
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    match rest.first().copied() {
        // `cmake --build <managed dir>` and nothing else.
        Some("--build") => rest.len() == 2 && rest[1] == NATIVE_COVERAGE_BUILD_DIR,
        // The configure step.
        Some("-S") => {
            let allowed_define = |arg: &str| {
                matches!(
                    arg,
                    "-DCMAKE_BUILD_TYPE=Debug" | "-DCMAKE_BUILD_TYPE=RelWithDebInfo"
                ) || matches!(
                    arg.strip_suffix(NATIVE_COVERAGE_FLAG)
                        .and_then(|head| head.strip_suffix('=')),
                    Some("-DCMAKE_C_FLAGS")
                        | Some("-DCMAKE_CXX_FLAGS")
                        | Some("-DCMAKE_EXE_LINKER_FLAGS")
                        | Some("-DCMAKE_SHARED_LINKER_FLAGS")
                )
            };
            rest.len() >= 4
                && rest[1] == "."
                && rest[2] == "-B"
                && rest[3] == NATIVE_COVERAGE_BUILD_DIR
                && rest[4..].iter().all(|arg| allowed_define(arg))
        }
        _ => false,
    }
}

/// `ctest --test-dir build-gitpulse-coverage --output-on-failure`.
///
/// The directory is pinned so this cannot drive an arbitrary test tree, and
/// the only other accepted token is the diagnostic output flag. `--build-and-test`
/// and `-S` (script mode) are excluded: both execute project-supplied code
/// beyond running the tests that were just built.
fn ctest_coverage_allowed(args: &[String]) -> bool {
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    if rest.first().copied() != Some("--test-dir")
        || rest.get(1).copied() != Some(NATIVE_COVERAGE_BUILD_DIR)
    {
        return false;
    }
    rest[2..].iter().all(|arg| *arg == "--output-on-failure")
}

/// `gcovr -r . build-gitpulse-coverage --lcov build-gitpulse-coverage/lcov.info`.
///
/// gcovr reads gcov data and writes a report; the only write it is allowed
/// here is the pinned lcov path inside the managed build directory. Every
/// other output flag (`--html`, `--json`, `--output`, `--txt`) is refused so
/// this cannot be turned into a file writer aimed anywhere else.
fn gcovr_coverage_allowed(args: &[String]) -> bool {
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    rest.first().copied() == Some("-r")
        && rest.get(1).copied() == Some(".")
        && rest.get(2).copied() == Some(NATIVE_COVERAGE_BUILD_DIR)
        && rest.get(3).copied() == Some("--lcov")
        && rest.get(4).copied() == Some(NATIVE_COVERAGE_LCOV)
        && rest.len() == 5
}

/// `npm install --save-dev @vitest/coverage-v8`.
///
/// A project devDependency, not a host mutation — but still a write to
/// package.json and the lockfile, so it is pinned to the provider set and
/// requires an explicit dev flag. A bare `npm install <anything>` under a
/// coverage action would let plan text add any package to the project.
fn node_coverage_provider_install_allowed(args: &[String]) -> bool {
    if !matches!(
        args.get(1).map(String::as_str),
        Some("install" | "i" | "add")
    ) {
        return false;
    }
    let rest: Vec<&str> = args.iter().skip(2).map(String::as_str).collect();
    let dev_flag = |arg: &str| matches!(arg, "--save-dev" | "-D" | "--dev");
    if !rest.iter().copied().any(dev_flag) {
        return false;
    }
    // Every token is either the dev flag or a pinned provider: no stray flags
    // (`--registry`, `--force`) and no extra packages ride along.
    let mut packages = 0usize;
    for arg in &rest {
        if dev_flag(arg) {
            continue;
        }
        if !JS_COVERAGE_PROVIDERS.contains(arg) {
            return false;
        }
        packages += 1;
    }
    packages > 0
}

fn rustup_llvm_tools_allowed(args: &[String]) -> bool {
    args.len() == 4
        && args.get(1).map(String::as_str) == Some("component")
        && args.get(2).map(String::as_str) == Some("add")
        && args.get(3).map(String::as_str) == Some("llvm-tools-preview")
}

fn npm_run_is_verification(args: &[String]) -> bool {
    let Some(script) = args.get(2).map(|s| s.to_ascii_lowercase()) else {
        return false;
    };
    [
        "test", "check", "lint", "cover", "coverage", "audit", "verify", "ci",
    ]
    .iter()
    .any(|needle| {
        script == *needle
            || script
                .strip_prefix(needle)
                .is_some_and(|suffix| suffix.starts_with(':') || suffix.starts_with('-'))
    })
}

fn local_js_runner(args: &[String], flag_index: usize) -> bool {
    matches!(
        (
            args.get(flag_index).map(String::as_str),
            args.get(flag_index + 1).map(String::as_str)
        ),
        (
            Some("--no" | "--no-install"),
            Some("vitest" | "jest" | "c8" | "nyc")
        )
    )
}

fn build_tool_tasks_allowed(args: &[String], kind: ManviActionKind) -> bool {
    let mut saw_task = false;
    for raw in args.iter().skip(1) {
        let arg = raw.to_ascii_lowercase();
        if matches!(
            arg.as_str(),
            "--no-daemon" | "--stacktrace" | "--info" | "--quiet" | "--offline" | "-q"
        ) {
            continue;
        }
        saw_task = true;
        let allowed = match kind {
            ManviActionKind::Health => matches!(
                arg.as_str(),
                "clean"
                    | "test"
                    | "check"
                    | "verify"
                    | "build"
                    | "dependencyupdates"
                    | "dependency:tree"
                    | "versions:display-dependency-updates"
                    | "versions:use-latest-releases"
            ),
            ManviActionKind::Coverage | ManviActionKind::CoverageGenerator => matches!(
                arg.as_str(),
                "clean"
                    | "test"
                    | "check"
                    | "verify"
                    | "jacocotestreport"
                    | "jacoco:test"
                    | "jacoco:report"
                    | "koverxmlreport"
                    | "koverhtmlreport"
            ),
        };
        if !allowed {
            return false;
        }
    }
    saw_task
}

fn node_package_command_allowed(args: &[String], kind: ManviActionKind) -> bool {
    let Some(subcommand) = args.get(1).map(|s| s.to_ascii_lowercase()) else {
        return false;
    };
    match kind {
        ManviActionKind::Health => match subcommand.as_str() {
            "audit" | "outdated" | "update" | "upgrade" | "install" | "ci" | "test" => true,
            "run" => npm_run_is_verification(args),
            _ => false,
        },
        ManviActionKind::Coverage => match subcommand.as_str() {
            "test" => true,
            "run" => npm_run_is_verification(args),
            // npm exec may otherwise download a missing package. `--no` makes
            // this a local-dependency-only execution on supported npm builds.
            "exec" => local_js_runner(args, 2),
            _ => false,
        },
        // Generation may additionally install the missing coverage provider.
        // Analysis (`Coverage`) never writes to the project.
        ManviActionKind::CoverageGenerator => match subcommand.as_str() {
            "test" => true,
            "run" => npm_run_is_verification(args),
            "exec" => local_js_runner(args, 2),
            "install" | "i" | "add" => node_coverage_provider_install_allowed(args),
            _ => false,
        },
    }
}

fn python_module_allowed(
    args: &[String],
    kind: ManviActionKind,
    interpreter_is_repo_local: bool,
) -> bool {
    if args.get(1).map(String::as_str) != Some("-m") {
        return false;
    }
    let module = args.get(2).map(|s| s.to_ascii_lowercase());
    match kind {
        ManviActionKind::Health => match module.as_deref() {
            Some("pip") => command_is_one_of(&args[2..], &["check", "list", "audit"]),
            Some("pip_audit" | "pytest") => true,
            _ => false,
        },
        ManviActionKind::Coverage => match module.as_deref() {
            Some("pytest") => true,
            Some("coverage") => command_is_one_of(
                &args[2..],
                &["run", "report", "html", "xml", "json", "lcov"],
            ),
            _ => false,
        },
        // Generation may additionally build the project virtualenv and put
        // the pytest coverage toolchain in it. Both steps are pinned; neither
        // is reachable from the read-only analysis action.
        ManviActionKind::CoverageGenerator => match module.as_deref() {
            Some("pytest") => true,
            // The C/C++ report step, run through the interpreter gcovr was
            // installed into. `args[2..]` starts at the module name, which is
            // where `gcovr_coverage_allowed` expects the program to sit.
            // Repo-local only, for the same reason `pip install` is: the
            // planner never names the host interpreter, so neither may the
            // gate accept one.
            Some(m) if m == GCOVR_MODULE => {
                interpreter_is_repo_local && gcovr_coverage_allowed(&args[2..])
            }
            Some("coverage") => command_is_one_of(
                &args[2..],
                &["run", "report", "html", "xml", "json", "lcov"],
            ),
            Some("venv") => python_venv_create_allowed(args),
            Some("pip") => pip_coverage_install_allowed(args, interpreter_is_repo_local),
            _ => false,
        },
    }
}

/// Backend authority boundary for commands originating in model text.
///
/// This intentionally validates shapes, not exact package names: reports can
/// cover any ecosystem and package. Program families and verbs are bounded,
/// shells/network/file utilities are absent, paths cannot be absolute or walk
/// upward, and the separate MANVI policy gate still judges every accepted
/// command immediately before execution.
pub(crate) fn validate_manvi_action(args: &[String], kind: ManviActionKind) -> Result<(), String> {
    if args.is_empty() {
        return Err("MANVI action has no command".into());
    }
    validate_argv_bounds(args).map_err(|e| format!("MANVI action refused: {e}"))?;

    let program_raw = args[0].trim();
    let repo_wrapper = program_is_repo_local(program_raw);
    if !repo_wrapper
        && (program_raw.contains('/')
            || program_raw.contains('\\')
            || has_parent_or_absolute_path(program_raw))
    {
        return Err(format!(
            "MANVI {} action refused: executable paths are not allowed",
            kind.label()
        ));
    }
    if args
        .iter()
        .skip(1)
        .any(|arg| has_parent_or_absolute_path(arg))
    {
        return Err(format!(
            "MANVI {} action refused: arguments must stay inside the open repository",
            kind.label()
        ));
    }
    if args.iter().skip(1).any(|arg| {
        let lower = arg.to_ascii_lowercase();
        ["http:", "https:", "file:", "git:", "git+", "ssh:"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
    }) {
        return Err(format!(
            "MANVI {} action refused: external URLs and transports are not allowed",
            kind.label()
        ));
    }
    if args.iter().skip(1).any(|arg| {
        matches!(
            arg.to_ascii_lowercase().as_str(),
            "-g" | "--global" | "--user" | "--system" | "--location=global"
        )
    }) {
        return Err(format!(
            "MANVI {} action refused: global package-environment mutation is not allowed",
            kind.label()
        ));
    }

    let spelled = normalized_program(program_raw);
    // A repository-local executable is judged as the tool it is, once its
    // spelling has been pinned to a known-safe exact path.
    let repo_local = repo_local_program(&spelled);
    let program = repo_local.unwrap_or(spelled.as_str()).to_string();
    if matches!(program.as_str(), "go" | "cargo") && toolchain_args_name_a_program(&program, args) {
        return Err(format!(
            "MANVI {} action refused: a flag that makes {program} run another program is not allowed",
            kind.label()
        ));
    }
    let allowed = match program.as_str() {
        "npm" | "pnpm" | "yarn" | "bun" => node_package_command_allowed(args, kind),
        "npx" => {
            matches!(
                kind,
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
            ) && local_js_runner(args, 1)
        }
        "cargo" => match kind {
            ManviActionKind::Health => command_is_one_of(
                args,
                &["audit", "update", "test", "check", "clippy", "tree"],
            ),
            ManviActionKind::Coverage => {
                command_is_one_of(args, &["llvm-cov", "tarpaulin", "test", "nextest"])
            }
            ManviActionKind::CoverageGenerator => {
                command_is_one_of(args, &["llvm-cov", "tarpaulin", "test", "nextest"])
                    || cargo_llvm_cov_install_allowed(args)
            }
        },
        "rustup" => kind == ManviActionKind::CoverageGenerator && rustup_llvm_tools_allowed(args),
        "python" | "python3" | "py" => {
            python_module_allowed(args, kind, repo_local == Some("python"))
        }
        "pip" | "pip3" => {
            kind == ManviActionKind::Health && command_is_one_of(args, &["check", "list", "audit"])
        }
        "pip-audit" => kind == ManviActionKind::Health,
        "pytest" => {
            matches!(
                kind,
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
            ) || kind == ManviActionKind::Health
        }
        "coverage" => {
            matches!(
                kind,
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
            ) && command_is_one_of(args, &["run", "report", "html", "xml", "json", "lcov"])
        }
        "go" => match kind {
            ManviActionKind::Health => command_is_one_of(args, &["get", "mod", "test", "list"]),
            ManviActionKind::Coverage | ManviActionKind::CoverageGenerator => {
                go_coverage_test_allowed(args)
            }
        },
        "govulncheck" => kind == ManviActionKind::Health,
        "composer" => match kind {
            ManviActionKind::Health => command_is_one_of(
                args,
                &["audit", "update", "require", "install", "show", "test"],
            ),
            // Materializing dependencies already pinned in composer.lock is
            // what makes vendor/bin/phpunit exist at all.
            ManviActionKind::CoverageGenerator => command_is_one_of(args, &["install", "test"]),
            ManviActionKind::Coverage => command_is_one_of(args, &["test"]),
        },
        "bundle" | "bundler" => match args.get(1).map(String::as_str) {
            Some("audit" | "update" | "check") => kind == ManviActionKind::Health,
            // `bundle install` resolves the Gemfile so `bundle exec` can run
            // at all; generation needs it, analysis does not.
            Some("install") => matches!(
                kind,
                ManviActionKind::Health | ManviActionKind::CoverageGenerator
            ),
            Some("exec") => args.get(2).is_some_and(|tool| match kind {
                ManviActionKind::Health => {
                    matches!(tool.as_str(), "rake" | "rspec" | "bundler-audit")
                }
                // The Ruby generate command the scanner plans, and only it.
                // Without this arm the command was planned and then refused at
                // the gate. `rake` stays health-only: coverage has no reason
                // to invoke arbitrary project tasks.
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator => {
                    tool.as_str() == "rspec"
                }
            }),
            _ => false,
        },
        "dotnet" => match kind {
            ManviActionKind::Health => {
                command_is_one_of(args, &["add", "remove", "list", "restore", "test"])
            }
            ManviActionKind::Coverage | ManviActionKind::CoverageGenerator => {
                command_is_one_of(args, &["test"])
            }
        },
        "swift" => {
            matches!(
                kind,
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
            ) && command_is_one_of(args, &["test"])
        }
        "dart" => {
            matches!(
                kind,
                ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
            ) && command_is_one_of(args, &["test"])
        }
        // C/C++: configure and build an INSTRUMENTED tree in a directory
        // GitPulse owns, run its tests, and turn the gcov data into lcov.
        // Generation only — coverage analysis is read-only and never builds.
        "cmake" => kind == ManviActionKind::CoverageGenerator && cmake_coverage_allowed(args),
        "ctest" => kind == ManviActionKind::CoverageGenerator && ctest_coverage_allowed(args),
        "gcovr" => kind == ManviActionKind::CoverageGenerator && gcovr_coverage_allowed(args),
        "mvn" | "mvnw" | "./mvnw" | ".\\mvnw" | "gradle" | "gradlew" | "./gradlew"
        | ".\\gradlew" => build_tool_tasks_allowed(args, kind),
        "phpunit" => matches!(
            kind,
            ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
        ),
        _ => false,
    };

    if !allowed {
        return Err(format!(
            "MANVI {} action refused: '{}' is outside the purpose-specific command allowlist",
            kind.label(),
            crate::harness::render_command(&args.iter().map(String::as_str).collect::<Vec<_>>())
        ));
    }
    Ok(())
}

/// Resolves every path-bearing option the supported tools can write or read.
/// Lexical checks above reject obvious `/` and `..` escapes; canonical
/// resolution here also refuses a repository symlink that points outside.
pub(crate) fn validate_manvi_paths(
    repo: &std::path::Path,
    args: &[String],
    kind: ManviActionKind,
) -> Result<(), String> {
    const NEXT_PATH_FLAGS: &[&str] = &[
        "--manifest-path",
        "--output-path",
        "--package-path",
        "--junitxml",
        "--cov-config",
        "--rcfile",
        "--requirement",
        "--constraint",
        // pytest exclusion appended when GitPulse recovers a collection abort.
        "--ignore",
        "-r",
        "-c",
        "-C",
        // CMake source/build trees and the ctest build directory. Belt and
        // braces: the allowlist already pins these to one literal directory,
        // and this proves that directory resolves inside the repository.
        "-S",
        "-B",
        "--build",
        "--test-dir",
    ];
    const PREFIX_PATH_FLAGS: &[&str] = &[
        "--manifest-path=",
        "--output-path=",
        "--package-path=",
        "--junitxml=",
        "--cov-config=",
        "--rcfile=",
        "--requirement=",
        "--constraint=",
        "--ignore=",
        "-coverprofile=",
        "--coverage=",
    ];

    let program_raw = args.first().map(String::as_str).unwrap_or_default();
    // Programs that are files in the repository rather than names on PATH:
    // build wrappers, the project virtualenv's interpreter, vendored phpunit.
    // The allowlist has already pinned the spelling; this proves the path
    // resolves to a real file that has not been symlinked out of the tree.
    if program_is_repo_local(program_raw) {
        let normalized = program_raw.replace('\\', "/");
        let relative = normalized.trim_prefix("./");
        // The virtualenv interpreter is validated on its own terms; every
        // other repository-local program must canonically resolve inside the
        // tree. Both fall through to the argument checks below.
        if repo_local_program(&normalized_program(program_raw)) == Some("python") {
            validate_venv_interpreter(repo, relative, kind)?;
        } else {
            let wrapper = sandbox_join_canonical(repo, relative).map_err(|e| {
                format!(
                    "MANVI {} action refused: wrapper '{}' escapes the open repository: {e}",
                    kind.label(),
                    program_raw
                )
            })?;
            if !wrapper.is_file() {
                return Err(format!(
                    "MANVI {} action refused: wrapper '{}' is not a repository file",
                    kind.label(),
                    program_raw
                ));
            }
        }
    }

    let mut path_values: Vec<&str> = Vec::new();
    let mut index = 1usize;
    while index < args.len() {
        let arg = &args[index];
        if NEXT_PATH_FLAGS.contains(&arg.as_str()) {
            let value = args.get(index + 1).ok_or_else(|| {
                format!(
                    "MANVI {} action refused: {arg} requires a repository-relative path",
                    kind.label()
                )
            })?;
            path_values.push(value);
            index += 2;
            continue;
        }
        if let Some(value) = PREFIX_PATH_FLAGS
            .iter()
            .find_map(|prefix| arg.strip_prefix(prefix))
        {
            path_values.push(value);
        }
        // pytest's `--cov-report=xml:path` carries a path after the format.
        if let Some(value) = arg.strip_prefix("--cov-report=") {
            if let Some((_, path)) = value.split_once(':') {
                path_values.push(path);
            }
        }
        index += 1;
    }

    for value in path_values {
        if value.trim().is_empty() {
            return Err(format!(
                "MANVI {} action refused: output/input path cannot be empty",
                kind.label()
            ));
        }
        sandbox_join_canonical(repo, value).map_err(|e| {
            format!(
                "MANVI {} action refused: path '{}' escapes the open repository: {e}",
                kind.label(),
                value
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    #[cfg(unix)]
    use base64::Engine;
    use tempfile::TempDir;

    #[cfg(unix)]
    mod ack_cost;
    #[cfg(unix)]
    mod adopt;
    #[cfg(unix)]
    mod gather;
    #[cfg(unix)]
    mod hidden_stall;
    #[cfg(unix)]
    mod last_output;
    #[cfg(unix)]
    mod nudge;
    #[cfg(unix)]
    mod wake;

    #[cfg(unix)]
    const BASE64_STANDARD: base64::engine::general_purpose::GeneralPurpose =
        base64::engine::general_purpose::STANDARD;

    /// Somewhere to send output that the test does not look at. It is no view
    /// and holds no app handle, so a session outlives the `App` that spawned it.
    fn discard() -> OutputSink {
        OutputSink::channel(tauri::ipc::Channel::new(|_| Ok(())))
    }

    /// A Windows batch shim re-reads the command line through cmd.exe, so an
    /// argument that is safe for the program can still be a second command.
    #[test]
    fn a_batch_shim_refuses_what_cmd_would_read_as_syntax() {
        let shim = r"C:\Users\a\AppData\Roaming\npm\codex.cmd";
        let ok = |args: &[&str]| {
            batch_reparse_refusal(
                shim,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            )
        };
        // What a task launch passes: flags, an absolute path, and a prompt
        // whose JSON-quoted brief path sits inside cmd's quoted region.
        assert_eq!(
            ok(&[
                "--cd",
                r"C:\code\app",
                "--",
                "Read the brief at \"C:\\tmp\\brief.md\" and do it."
            ]),
            None
        );
        assert_eq!(ok(&["--model", "opus[1m]", "--effort", "high"]), None);
        // Quoted as a whole and holding no quote, a metacharacter is text.
        assert_eq!(ok(&["fix the R&D build"]), None);
        // Unquoted: cmd runs `calc` after the agent.
        assert!(ok(&["fix&calc"]).is_some());
        assert!(ok(&["--cd", r"C:\code\R&D\app"]).is_some());
        assert!(ok(&["a|b"]).is_some() && ok(&["a>out"]).is_some() && ok(&["a^b"]).is_some());
        // An inner quote ends cmd's quoted region early: the JSON-quoted path
        // is exactly the part cmd reads unquoted.
        assert!(ok(&["Read the brief at \"C:\\R&D\\brief.md\" now"]).is_some());
        // Expanded wherever it stands, quoted or not.
        assert!(ok(&["see %PATH% here"]).is_some());
        // A line break ends the command cmd runs.
        assert!(ok(&["one\r\ntwo"]).is_some());
        // The shim's own path is read the same way.
        assert!(batch_reparse_refusal(r"C:\R&D\npm\codex.cmd", &[]).is_some());
        // Only batch files are re-read; an .exe gets its arguments as written.
        assert_eq!(
            batch_reparse_refusal(r"C:\bin\codex.exe", &["fix&calc".into()]),
            None
        );
        assert!(batch_reparse_refusal(r"C:\bin\CODEX.BAT", &["fix&calc".into()]).is_some());
        // cmd's quoting carries across arguments: an odd inner quote leaves it
        // inside, so the next argument's opening quote takes it out again.
        assert!(ok(&["a \"b", "x & calc"]).is_some());
    }

    /// Fuzzes the batch check against the whole command line, built by a port
    /// of portable-pty's `append_quoted` and read as cmd reads it.
    #[test]
    fn the_batch_check_agrees_with_cmd_over_the_whole_line() {
        fn append_quoted(arg: &str, line: &mut String) {
            if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
                line.push_str(arg);
                return;
            }
            line.push('"');
            let chars: Vec<char> = arg.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                let mut slashes = 0;
                while i < chars.len() && chars[i] == '\\' {
                    i += 1;
                    slashes += 1;
                }
                if i == chars.len() {
                    line.push_str(&"\\".repeat(slashes * 2));
                    break;
                } else if chars[i] == '"' {
                    line.push_str(&"\\".repeat(slashes * 2 + 1));
                } else {
                    line.push_str(&"\\".repeat(slashes));
                }
                line.push(chars[i]);
                i += 1;
            }
            line.push('"');
        }
        fn cmd_acts_on(line: &str) -> bool {
            let mut inside = false;
            for c in line.chars() {
                match c {
                    '%' | '\r' | '\n' => return true,
                    '"' => inside = !inside,
                    '&' | '|' | '<' | '>' | '^' if !inside => return true,
                    _ => {}
                }
            }
            false
        }
        let pool = [
            'a', ' ', '"', '\\', '&', '|', '^', '<', '>', '%', '\t', 'z', '-',
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut refused, mut cases) = (0, 0);
        for _ in 0..20_000 {
            let args: Vec<String> = (0..(next() % 4))
                .map(|_| {
                    (0..(next() % 7))
                        .map(|_| pool[(next() % pool.len() as u64) as usize])
                        .collect()
                })
                .collect();
            let program = r"C:\npm\codex.cmd";
            let mut line = String::new();
            append_quoted(program, &mut line);
            for arg in &args {
                line.push(' ');
                append_quoted(arg, &mut line);
            }
            let verdict = batch_reparse_refusal(program, &args);
            assert_eq!(
                verdict.is_some(),
                cmd_acts_on(&line),
                "args {args:?} → line {line}"
            );
            cases += 1;
            refused += usize::from(verdict.is_some());
        }
        // Both answers were exercised, not one of them 20 000 times.
        assert!(
            refused > 1_000 && cases - refused > 1_000,
            "{refused} of {cases} refused"
        );
    }

    #[test]
    fn late_trust_revocation_records_a_failed_spawn_without_starting_a_child() {
        struct RevokeBeforeSpawn {
            repo: std::path::PathBuf,
            failed: std::sync::atomic::AtomicBool,
        }
        impl SessionObserver for RevokeBeforeSpawn {
            fn run_id(&self) -> &str {
                "revoked-launch"
            }
            fn before_spawn(&self, _: &str) -> Result<(), String> {
                crate::repository_trust::revoke(self.repo.to_str().unwrap())
                    .map_err(CommandError::into_message)
            }
            fn started(&self, _: &str, _: Result<(u32, String), String>) -> Result<(), String> {
                panic!("revoked launch started")
            }
            fn spawn_failed(&self, _: &str, reason: &str) {
                assert!(reason.contains(crate::repository_trust::REQUIRED));
                self.failed.store(true, Ordering::SeqCst);
            }
            fn finished(&self, _: &TerminalExitPayload) {
                panic!("revoked launch acquired a child")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let observer = Arc::new(RevokeBeforeSpawn {
            repo: dir.path().to_path_buf(),
            failed: std::sync::atomic::AtomicBool::new(false),
        });
        let result = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "touch revoked-launch-marker".into()]),
            None,
            discard(),
            Some(observer.clone()),
        );
        assert!(result
            .unwrap_err()
            .contains(crate::repository_trust::REQUIRED));
        assert!(!dir.path().join("revoked-launch-marker").exists());
        assert!(
            observer.failed.load(Ordering::SeqCst),
            "a consumed launch claim must receive its failure receipt"
        );
    }

    /// Under severe memory pressure an agent launch is refused before its PTY
    /// opens and before it takes a session slot, naming the binding resource
    /// and value. The user's own shell is never gated, and the launch is
    /// admitted again once the pressure clears.
    #[cfg(unix)]
    #[test]
    fn an_agent_pty_is_refused_under_pressure_a_shell_is_not_and_it_resumes() {
        use crate::sysload::GovernorInput;
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let marker = dir.path().join("agent-ran");
        let agent = |state: &TerminalSessions| {
            spawn_session_inner(
                app.handle(),
                state,
                repo,
                None,
                24,
                80,
                Some("/bin/sh".into()),
                Some(vec!["-c".into(), format!("touch '{}'", marker.display())]),
                None,
                discard(),
                None,
            )
        };

        let pressed = crate::sysload::inject_governor(GovernorInput::test_pressure(
            crate::sysload::Level::Critical,
        ));
        let refusal = agent(&state).unwrap_err();
        assert!(
            refusal.contains("Agent launch refused (pty_spawn)"),
            "{refusal}",
            refusal = refusal.message()
        );
        assert!(
            refusal.contains("critical (kernel level 4)"),
            "{refusal}",
            refusal = refusal.message()
        );
        assert_eq!(
            state.test_engine.active_sessions.load(Ordering::SeqCst),
            0,
            "a refused launch holds no session slot"
        );
        assert!(!marker.exists());

        // The user's own shell (no program) is not an agent launch.
        let shell = spawn_session_inner(
            app.handle(),
            &state,
            repo,
            None,
            24,
            80,
            None,
            None,
            None,
            discard(),
            None,
        )
        .expect("a plain shell is never refused");
        kill_session(&state, &shell.id, KillOrigin::Unspecified).unwrap();
        drop(pressed);

        // Pressure cleared: the same launch is admitted and runs.
        let _calm = crate::sysload::inject_governor(GovernorInput::test_pressure(
            crate::sysload::Level::Normal,
        ));
        agent(&state).expect("admitted once the pressure clears");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !marker.exists() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(marker.exists(), "the admitted agent ran");
    }

    /// A task attempt's terminal carries its run id in `GITPULSE_RUN_ID`; a
    /// plain terminal carries none. Neither can be set by the IPC caller: a
    /// spoofed value in the caller's map is replaced or removed.
    #[cfg(unix)]
    #[test]
    fn a_task_terminal_carries_its_run_id_and_a_plain_one_none_whatever_the_caller_sent() {
        struct Run;
        impl SessionObserver for Run {
            fn run_id(&self) -> &str {
                "run-4f2a"
            }
            fn before_spawn(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn started(&self, _: &str, _: Result<(u32, String), String>) -> Result<(), String> {
                Ok(())
            }
            fn spawn_failed(&self, _: &str, reason: &str) {
                panic!("spawn failed: {reason}")
            }
            fn finished(&self, _: &TerminalExitPayload) {}
        }
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let spoof = HashMap::from([(
            crate::sysload::RUN_ID_ENV.to_string(),
            "run-spoofed".to_string(),
        )]);
        let seen = |marker: &str, observer: Option<Arc<dyn SessionObserver>>| {
            let path = dir.path().join(marker);
            spawn_session_inner(
                app.handle(),
                &state,
                dir.path().to_str().unwrap(),
                None,
                24,
                80,
                Some("/bin/sh".into()),
                Some(vec![
                    "-c".into(),
                    format!(
                        "printf '[%s]' \"${{{}-unset}}\" > {marker}.tmp && mv {marker}.tmp {marker}",
                        crate::sysload::RUN_ID_ENV
                    ),
                ]),
                Some(spoof.clone()),
                discard(),
                observer,
            )
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !path.exists() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            std::fs::read_to_string(&path).unwrap()
        };
        assert_eq!(seen("task-marker", Some(Arc::new(Run))), "[run-4f2a]");
        assert_eq!(seen("plain-marker", None), "[unset]");
    }

    /// The defect: a webview reload left every PTY running with nobody to
    /// acknowledge its output. The first time one printed a window's worth,
    /// its reader stalled, the program blocked on a full tty, and 30 s later
    /// the session was killed as "renderer did not acknowledge output".
    #[cfg(unix)]
    #[test]
    fn a_session_whose_page_reloaded_keeps_running_and_can_be_shown_again() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let marker = dir.path().join("printed-past-the-window");
        // Prints more than the output window, which nothing acknowledges,
        // then leaves a marker and waits.
        let script = format!(
            "head -c {} /dev/zero | tr '\\000' a; : > '{}'; read finish",
            flow::OUTPUT_WINDOW * 3,
            marker.display()
        );
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), script]),
            None,
            discard(),
            None,
        )
        .unwrap();
        let wait_for = |done: &dyn Fn() -> bool, within: Duration| {
            let deadline = std::time::Instant::now() + within;
            while !done() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            done()
        };
        // Attached and unacknowledged, the program is held back by the window.
        assert!(!wait_for(&|| marker.exists(), Duration::from_millis(1500)));
        assert!(!list_sessions(&state).unwrap()[0].detached);
        assert_eq!(
            attach_session(&state, &spawned.id, 24, 80, discard()).unwrap_err(),
            "This terminal is already shown in a tab."
        );

        assert_eq!(detach_all(&state), 1);
        assert!(
            wait_for(&|| marker.exists(), Duration::from_secs(10)),
            "a detached session must keep running past its output window"
        );
        let listed = list_sessions(&state).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, spawned.id);
        assert!(listed[0].detached);
        assert_eq!(listed[0].launcher, None);
        assert_eq!(listed[0].run_id, None);

        // S2-11: what was printed while nobody held the session is not lost
        // to the next view. It is shown the ring's tail first — here all
        // `a`s, the newest window of the 1.5 MiB the program printed — and,
        // because more was printed while detached than the ring keeps, told
        // that the rest was not kept.
        let losses: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        {
            use tauri::Listener;
            let losses = losses.clone();
            app.listen_any("terminal-loss", move |event| {
                losses
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(event.payload()).unwrap());
            });
        }
        let (view, shown_bytes) = recording();
        let shown = attach_session(&state, &spawned.id, 30, 100, view).unwrap();
        assert_eq!(shown.id, spawned.id);
        let replayed = shown_bytes.lock().unwrap().concat();
        assert_eq!(replayed.len(), RING_BYTES, "the whole ring is replayed");
        assert!(replayed.iter().all(|b| *b == b'a'));
        let losses = losses.lock().unwrap();
        assert_eq!(losses.len(), 1, "{losses:?}");
        assert_eq!(losses[0]["id"], spawned.id.as_str());
        assert!(losses[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Output while detached was not kept"));
        drop(losses);
        assert!(!list_sessions(&state).unwrap()[0].detached);
        assert!(attach_session(&state, &spawned.id, 30, 100, discard()).is_err());
        assert!(attach_session(&state, "term-missing", 30, 100, discard()).is_err());

        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(list_sessions(&state).unwrap().is_empty());
        assert_eq!(detach_all(&state), 0);
    }

    #[cfg(unix)]
    fn allowlist_spawn_spec(
        owner: crate::isolation::policy::SandboxOwner,
        repo: &std::path::Path,
    ) -> crate::isolation::policy::IsolationSpawnSpec {
        use crate::isolation::policy::{EgressMode, EgressPolicy, IsolationPosture};
        crate::isolation::policy::IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner,
            runtime: Default::default(),
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.example.com".into()],
                ..Default::default()
            },
            limits: Default::default(),
            repo_root: Some(repo.to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![repo.to_string_lossy().into_owned()],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: None,
            egress_proxy_addr: None,
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        }
    }

    /// O1: the isolation a session reports is what it runs under, not what was
    /// asked for, and a later attach (a reloaded page) reports the same. A
    /// codex session asked for an Allowlist runs with open egress: codex
    /// enforces no domain allowlist and nothing else blocks direct connections.
    #[cfg(unix)]
    #[test]
    fn a_spawned_session_reports_and_reattaches_with_its_effective_isolation() {
        use crate::isolation::policy::{EgressMode, SandboxOwner};
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_test_repo(&repo);
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_session_recorded_isolated(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sleep".into()),
            Some(vec!["30".into()]),
            None,
            discard(),
            session_ledger::SpawnHints::default(),
            Some(allowlist_spawn_spec(SandboxOwner::ProviderCodex, &repo)),
        )
        .unwrap();
        let reported = spawned
            .isolation
            .clone()
            .expect("an isolated spawn reports its isolation");
        assert_eq!(reported.owner, SandboxOwner::ProviderCodex);
        assert_eq!(reported.egress_mode, EgressMode::Open, "{reported:?}");
        assert!(reported
            .degraded_reason
            .as_deref()
            .is_some_and(|r| r.starts_with("Network allowlist not enforced: ")));

        assert_eq!(detach_all(&state), 1);
        let shown = attach_session(&state, &spawned.id, 24, 80, discard()).unwrap();
        assert_eq!(
            shown.isolation,
            Some(reported),
            "attach hands back the same isolation"
        );

        let native = spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sleep".into()),
            Some(vec!["30".into()]),
            None,
            discard(),
            None,
        )
        .unwrap();
        assert_eq!(
            native.isolation, None,
            "a session without isolation claims none"
        );

        let listed = list_sessions(&state).unwrap();
        let listed_isolation = |id: &str| {
            listed
                .iter()
                .find(|item| item.id == id)
                .unwrap_or_else(|| panic!("{id} is listed"))
                .isolation
                .clone()
        };
        assert_eq!(
            listed_isolation(&spawned.id),
            spawned.isolation,
            "the listing carries the isolation the spawn reported"
        );
        assert_eq!(
            listed_isolation(&native.id),
            None,
            "the listing claims no isolation for a session started without it"
        );

        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        kill_session(&state, &native.id, KillOrigin::Unspecified).unwrap();
    }

    /// O1: a Seatbelt Allowlist session starts its own egress proxy, and the
    /// isolation it reports is judged after that, so it is the enforced
    /// Allowlist and not the "no proxy" degradation the spec alone would show.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_seatbelt_allowlist_session_reports_the_allowlist_its_proxy_enforces() {
        use crate::isolation::policy::{EgressMode, SandboxOwner};
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_test_repo(&repo);
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let spec = allowlist_spawn_spec(SandboxOwner::WaylodeSeatbelt, &repo);
        assert_eq!(
            spec.effective().egress_mode,
            EgressMode::Open,
            "before the spawn starts a proxy, the spec alone is unconfined"
        );
        let spawned = spawn_session_recorded_isolated(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sleep".into()),
            Some(vec!["30".into()]),
            None,
            discard(),
            session_ledger::SpawnHints::default(),
            Some(spec),
        )
        .unwrap();
        let reported = spawned.isolation.clone().expect("isolated spawn reports");
        assert_eq!(reported.egress_mode, EgressMode::Allowlist, "{reported:?}");
        assert_eq!(reported.degraded_reason, None);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// S2-11's other half: a program that never repaints (a shell prompt, a
    /// test run) printing a little while detached comes back with exactly
    /// that, in order, and with no "not kept" notice, because nothing was lost.
    #[cfg(unix)]
    #[test]
    fn output_printed_while_detached_is_replayed_to_the_next_view() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let go = dir.path().join("go");
        let printed = dir.path().join("printed");
        let script = format!(
            "printf 'before\\n'; while [ ! -e '{go}' ]; do sleep 0.02; done; \
             printf 'while-away-1\\nwhile-away-2\\n'; : > '{printed}'; read finish",
            go = go.display(),
            printed = printed.display(),
        );
        let (first, first_bytes) = recording();
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), script]),
            None,
            first,
            None,
        )
        .unwrap();
        let wait_for = |done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            done()
        };
        let seen = |log: &Arc<Mutex<Vec<Vec<u8>>>>| {
            String::from_utf8_lossy(&log.lock().unwrap().concat()).into_owned()
        };
        assert!(wait_for(&|| seen(&first_bytes).contains("before")));
        assert!(detach_session(&state, &spawned.id).unwrap());
        std::fs::write(&go, b"").unwrap();
        assert!(wait_for(&|| printed.exists()));
        // Read past the marker's creation: the reader may not have kept the
        // last line yet when the file appears.
        thread::sleep(Duration::from_millis(200));
        assert!(
            !seen(&first_bytes).contains("while-away"),
            "the view that went away was sent nothing more"
        );

        let (second, second_bytes) = recording();
        attach_session(&state, &spawned.id, 24, 80, second).unwrap();
        let replay = seen(&second_bytes);
        let at = |needle: &str| {
            replay
                .find(needle)
                .unwrap_or_else(|| panic!("{needle:?} in {replay:?}"))
        };
        assert!(at("before") < at("while-away-1") && at("while-away-1") < at("while-away-2"));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// A sink whose messages are kept, raw, in order.
    #[cfg(unix)]
    fn recording() -> (OutputSink, Arc<Mutex<Vec<Vec<u8>>>>) {
        let log: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let into = log.clone();
        let sink = OutputSink::channel(tauri::ipc::Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Raw(bytes) = body {
                into.lock().unwrap().push(bytes);
            }
            Ok(())
        }));
        (sink, log)
    }

    /// An observer that panics when told the process ended, standing for any
    /// bookkeeping the end of a session runs before it lets go of the entry.
    #[cfg(unix)]
    struct PanicsOnFinish;
    #[cfg(unix)]
    impl SessionObserver for PanicsOnFinish {
        fn run_id(&self) -> &str {
            "run-panics"
        }
        fn before_spawn(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn started(&self, _: &str, _: Result<(u32, String), String>) -> Result<(), String> {
            Ok(())
        }
        fn spawn_failed(&self, _: &str, reason: &str) {
            panic!("spawn failed: {reason}")
        }
        fn finished(&self, _: &TerminalExitPayload) {
            panic!("injected panic in the end-of-session bookkeeping");
        }
    }

    /// The defect: a panic in the reader thread's tail left the session in the
    /// map for good - listed as live and never announced as exited - because
    /// only the tail removed it. The frontend then showed a terminal with no
    /// process behind it.
    #[cfg(unix)]
    #[test]
    fn a_panic_ending_a_session_still_removes_it_and_announces_the_exit() {
        use tauri::Listener;
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let exited = Arc::new(AtomicBool::new(false));
        let flag = exited.clone();
        app.listen("terminal-exit", move |_| flag.store(true, Ordering::SeqCst));
        spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "exit 0".into()]),
            None,
            discard(),
            Some(Arc::new(PanicsOnFinish)),
        )
        .unwrap();
        assert!(
            wait_until(Duration::from_secs(10), || list_sessions(&state)
                .unwrap()
                .is_empty()),
            "a session whose end-of-session bookkeeping panicked stayed in the map"
        );
        assert!(
            wait_until(Duration::from_secs(5), || exited.load(Ordering::SeqCst)),
            "the view is told the session ended"
        );
        assert_eq!(state.test_engine.active_sessions.load(Ordering::SeqCst), 0);
    }

    /// Runs `script` under `/bin/sh` in the engine with `sink`, and returns
    /// what it printed once it has ended.
    #[cfg(unix)]
    fn engine_output_of(script: &str, sink_answers: bool) -> String {
        engine_output_with(script, sink_answers, |_, _, _| {})
    }

    /// [`engine_output_of`], running `during` while the session runs with the
    /// engine, the session's id and what it has printed so far.
    #[cfg(unix)]
    fn engine_output_with(
        script: &str,
        sink_answers: bool,
        during: impl FnOnce(&super::Engine, &str, &Mutex<Vec<u8>>),
    ) -> String {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let engine = super::Engine::default();
        let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
            app.handle(),
            Arc::default(),
            Arc::new(session_ledger::SessionLedger::in_memory()),
        ));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let seen = Arc::clone(&seen);
            OutputSink::from_fn(move |_, data| {
                if let Some(data) = data {
                    seen.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(data);
                }
                Ok(())
            })
        };
        let sink = if sink_answers {
            sink.relayed_to_views()
        } else {
            sink
        };
        let session_id = next_session_id();
        engine::start_session(
            &engine,
            SpawnRequest {
                session_id: session_id.clone(),
                place: Place::Repo {
                    repo_path: dir.path().to_str().unwrap().into(),
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: Some(vec!["-c".into(), script.into()]),
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
            sink,
            events,
            None,
        )
        .unwrap();
        during(&engine, &session_id, &seen);
        assert!(
            wait_until(Duration::from_secs(20), || engine::list_sessions(&engine)
                .unwrap()
                .is_empty()),
            "the session did not end"
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        String::from_utf8_lossy(&seen).into_owned()
    }

    /// Asks for the cursor position and prints, in hex, what came back on its
    /// input within three seconds: `GOT<>` when nothing did.
    #[cfg(unix)]
    const ASKS_FOR_THE_CURSOR: &str = "stty -icanon -echo min 0 time 30; printf '\\033[6n'; \
         r=$(dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \\n'); printf 'GOT<%s>\\n' \"$r\"";

    /// A session no view answers for (an orchestrated child's discard sink, a
    /// test's capture) is answered by the reader: once, with the home position.
    /// Before, nothing answered and a program waiting for it waited for good;
    /// on Windows that held the shell (`a_windows_shell_that_exits_ends_its_session`).
    #[cfg(unix)]
    #[test]
    fn the_reader_answers_a_cursor_request_that_no_view_was_shown() {
        let printed = engine_output_of(ASKS_FOR_THE_CURSOR, false);
        assert!(printed.contains("GOT<1b5b313b3152>"), "{printed:?}");
    }

    /// Where a view answers, the reader does not: a second answer would reach
    /// the program as typed input.
    #[cfg(unix)]
    #[test]
    fn the_reader_leaves_a_cursor_request_a_view_was_shown_to_the_view() {
        let printed = engine_output_of(ASKS_FOR_THE_CURSOR, true);
        assert!(printed.contains("GOT<>"), "{printed:?}");
    }

    /// Waits until the session has printed `what`.
    #[cfg(unix)]
    fn has_printed(seen: &Mutex<Vec<u8>>, what: &[u8]) -> bool {
        wait_until(Duration::from_secs(10), || {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .windows(what.len())
                .any(|window| window == what)
        })
    }

    /// The close, through the session's own ledger and writer, as the Windows
    /// console watcher runs it just before the console closes.
    #[cfg(unix)]
    fn close_answers(engine: &super::Engine, id: &str) -> usize {
        let (wait, writer) = {
            let sessions = engine.lock_sessions();
            let session = sessions.get(id).expect("the session is running");
            (session.console_wait.clone(), session.writer.clone())
        };
        answer_before_close(&wait, &writer)
    }

    /// A request a view was shown and never answered (its page went before
    /// it parsed it, or a Close refused the answer) is answered by the close,
    /// before the console closes: on Windows, conhost waiting for it cannot
    /// close (`a_close_finishes_while_the_console_waits_for_a_views_answer`).
    #[cfg(unix)]
    #[test]
    fn the_close_answers_a_request_its_view_never_answered() {
        let mut answered = None;
        let printed = engine_output_with(ASKS_FOR_THE_CURSOR, true, |engine, id, seen| {
            assert!(
                has_printed(seen, cursor_query::REQUEST),
                "the program never asked"
            );
            answered = Some(close_answers(engine, id));
        });
        assert_eq!(answered, Some(1));
        assert!(printed.contains("GOT<1b5b313b3152>"), "{printed:?}");
    }

    /// A program that printed after asking was not waiting: the close leaves
    /// it alone, where an answer would arrive as typing.
    #[cfg(unix)]
    #[test]
    fn the_close_leaves_a_request_the_program_printed_after() {
        let script = "stty -icanon -echo min 0 time 30; printf '\\033[6nmore\\n'; \
             r=$(dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \\n'); printf 'GOT<%s>\\n' \"$r\"";
        let mut answered = None;
        let printed = engine_output_with(script, true, |engine, id, seen| {
            assert!(
                has_printed(seen, b"more"),
                "the program never printed after asking"
            );
            answered = Some(close_answers(engine, id));
        });
        assert_eq!(answered, Some(0));
        assert!(printed.contains("GOT<>"), "{printed:?}");
    }

    /// The reviewer's case: a key typed while the program waits that encodes
    /// exactly like a report (xterm sends Shift+F3 as `ESC [ 1 ; 2 R`) must not
    /// stand in for the answer the close owes. Before, the ledger counted
    /// reports in a view's input, so this key cancelled the close's answer and
    /// a Close that followed hung.
    #[cfg(unix)]
    #[test]
    fn a_key_that_encodes_like_a_report_does_not_cancel_the_close_answer() {
        let script = "stty -icanon -echo min 0 time 30; printf '\\033[6n'; \
             r=$(dd bs=1 count=12 2>/dev/null | od -An -tx1 | tr -d ' \\n'); printf 'GOT<%s>\\n' \"$r\"";
        let mut answered = None;
        let printed = engine_output_with(script, true, |engine, id, seen| {
            assert!(
                has_printed(seen, cursor_query::REQUEST),
                "the program never asked"
            );
            engine_write_pty_bytes(engine, id, b"\x1b[1;2R").expect("Shift+F3 is typed");
            answered = Some(close_answers(engine, id));
        });
        assert_eq!(answered, Some(1));
        assert!(
            printed.contains("GOT<1b5b313b32521b5b313b3152>"),
            "{printed:?}"
        );
    }

    /// A hosted session's host leaves its requests to the app (an app is
    /// connected), and an app with no view that answers for the session (here
    /// a capture, as an orchestrated child's discard is) answers them itself.
    /// Before, the host counted on the app's views and the app on the host's
    /// reader, and nothing answered.
    #[cfg(unix)]
    #[test]
    fn a_hosted_request_no_view_in_the_app_was_shown_is_answered_by_the_app() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let state = TerminalSessions::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let output = {
            let seen = Arc::clone(&seen);
            OutputSink::from_fn(move |_, data| {
                if let Some(data) = data {
                    seen.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(data);
                }
                Ok(())
            })
        };
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), ASKS_AND_READS_TWELVE.into()]),
            None,
            output,
            None,
        )
        .unwrap();
        assert!(
            has_printed(&seen, b">\r\n"),
            "the program never reported what it read"
        );
        let printed = String::from_utf8_lossy(
            &seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_owned();
        // One answer and nothing after it: a second would have been read too.
        assert!(printed.contains("GOT<1b5b313b3152>"), "{printed:?}");
    }

    /// Asks for the cursor position and prints, in hex, everything that came
    /// back on its input until three quiet seconds: a second answer shows.
    #[cfg(unix)]
    const ASKS_AND_READS_TWELVE: &str = "stty -icanon -echo min 0 time 30; printf '\\033[6n'; \
         r=$(dd bs=1 count=12 2>/dev/null | od -An -tx1 | tr -d ' \\n'); printf 'GOT<%s>\\n' \"$r\"";

    /// The answers the app and the reader write go through the same write
    /// path as a person's keys (`InputOrigin::Human`, or a host `Write`), and
    /// a cursor report must never count as answering a standing permission
    /// dialog there: it is a CSI, which `input_answers_prompt` skips.
    #[test]
    fn a_cursor_report_never_answers_a_permission_dialog() {
        assert!(!input_answers_prompt(cursor_query::HOME_REPORT));
        assert!(!input_answers_prompt(&cursor_query::HOME_REPORT.repeat(3)));
        assert!(
            input_answers_prompt(b"y"),
            "the check itself still sees a key"
        );
    }

    /// The close's answer waits for the session's writer a bounded time, so
    /// a write stuck on a console that reads nothing cannot hold the close too.
    #[test]
    fn the_close_answer_gives_up_on_a_writer_that_stays_busy() {
        let wait = cursor_query::ConsoleWait::default();
        assert!(wait.expect(cursor_query::REQUEST));
        let writer: Mutex<Box<dyn Write + Send>> = Mutex::new(Box::new(Vec::new()));
        let held = writer.lock().unwrap();
        let started = Instant::now();
        let answered = answer_before_close(&wait, &writer);
        let waited = started.elapsed();
        drop(held);
        assert_eq!(answered, 0, "nothing was written");
        assert!(
            waited >= CLOSE_ANSWER_WAIT && waited < CLOSE_ANSWER_WAIT * 5,
            "waited {waited:?}"
        );
    }

    /// The defect: a panic in an engine reader thread ended the thread with the
    /// child still alive and nothing reading its tty. The session stayed "running"
    /// forever and its output backed up until the program blocked. The engine
    /// reader now contains the panic, stops the child, and takes the normal exit path.
    #[cfg(unix)]
    #[test]
    fn a_panic_while_reading_output_ends_the_session_instead_of_orphaning_it() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let engine = super::Engine::default();
        let pid_file = dir.path().join("reader-panic.pid");
        let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
            app.handle(),
            Arc::default(),
            Arc::new(session_ledger::SessionLedger::in_memory()),
        ));
        let sink = OutputSink::from_fn(|_, data| {
            if data.is_some() {
                panic!("injected panic while delivering output");
            }
            Ok(())
        });
        engine::start_session(
            &engine,
            SpawnRequest {
                session_id: next_session_id(),
                place: Place::Repo {
                    repo_path: dir.path().to_str().unwrap().into(),
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: Some(vec![
                    "-c".into(),
                    format!("echo $$ > '{}'; echo hello; sleep 300", pid_file.display()),
                ]),
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
            sink,
            events,
            None,
        )
        .unwrap();
        let pid = read_pid(&pid_file);
        assert!(
            wait_until(Duration::from_secs(15), || engine::list_sessions(&engine)
                .unwrap()
                .is_empty()),
            "the reader panicked and the session was left running"
        );
        assert!(
            wait_until(Duration::from_secs(5), || unsafe { libc::kill(pid, 0) }
                != 0),
            "the child of a reader that panicked was left running"
        );
    }

    /// When PTYs live in the separate host process, a panic in an app-side
    /// output listener is contained by the host delivery thread (acknowledging
    /// the frame so the host does not stall) and leaves the hosted PTY running.
    #[cfg(unix)]
    #[test]
    fn a_panic_in_an_app_output_listener_sheds_and_leaves_the_hosted_session_running() {
        use tauri::Listener;
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        app.listen("terminal-output", |_| {
            panic!("injected panic while delivering output");
        });
        let pid_file = dir.path().join("listener-panic.pid");
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec![
                "-c".into(),
                format!("echo $$ > '{}'; echo hello; sleep 300", pid_file.display()),
            ]),
            None,
            OutputSink::events(app.handle()),
            None,
        )
        .unwrap();
        let pid = read_pid(&pid_file);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "an app listener panic must not kill the hosted PTY"
        );
        assert!(
            !list_sessions(&state).unwrap().is_empty(),
            "the hosted session remains listed after app listener panic"
        );
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            wait_until(Duration::from_secs(5), || unsafe { libc::kill(pid, 0) }
                != 0),
            "the hosted child stopped when explicitly killed"
        );
    }

    /// The defect: `resize_session` held the whole session map while it waited
    /// for one session's master lock, so one busy master stalled list, write,
    /// kill and attach for every other session.
    #[cfg(unix)]
    #[test]
    fn a_resize_waiting_on_one_master_does_not_hold_the_session_map() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "sleep 300".into());
        let master = state
            .test_engine
            .lock_sessions()
            .get(&spawned.id)
            .unwrap()
            .master
            .clone();
        let held = master.lock().unwrap();
        let resizer = {
            let state = state.clone();
            let id = spawned.id.clone();
            thread::spawn(move || resize_session(&state, &id, 30, 100))
        };
        thread::sleep(Duration::from_millis(200));
        let (send, receive) = std::sync::mpsc::channel();
        let lister = state.clone();
        thread::spawn(move || send.send(list_sessions(&lister).unwrap().len()));
        let listed = receive.recv_timeout(Duration::from_secs(2));
        drop(held);
        resizer.join().unwrap().unwrap();
        assert_eq!(
            listed.expect("list_sessions was stuck behind another session's resize"),
            1
        );
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The defect: a poisoned master lock made every later resize fail with
    /// "Terminal size lock error", so the PTY kept its old size for good.
    #[cfg(unix)]
    #[test]
    fn a_poisoned_master_lock_does_not_stop_resizing() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "sleep 300".into());
        let master = state
            .test_engine
            .lock_sessions()
            .get(&spawned.id)
            .unwrap()
            .master
            .clone();
        let poisoner = master.clone();
        let _ = thread::spawn(move || {
            let _held = poisoner.lock().unwrap();
            panic!("injected panic under the master lock");
        })
        .join();
        assert!(
            master.is_poisoned(),
            "positive control: the lock is poisoned"
        );
        resize_session(&state, &spawned.id, 40, 120).unwrap();
        let size = master
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .expect("the session is open")
            .get_size()
            .unwrap();
        assert_eq!((size.rows, size.cols), (40, 120));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The native smoke test the browser harness cannot be: it executes a real
    /// command. Bytes typed into the session go through a real `openpty` pair to
    /// a real `/bin/sh`, and what the shell prints comes back out of the master
    /// as a `terminal-output` event, followed by `terminal-exit`. Every other
    /// test here asserts argv or a side-effect file, so a PTY that opened and
    /// spawned but never delivered output would pass them all.
    #[cfg(unix)]
    #[test]
    fn a_real_shell_command_round_trips_through_the_pty() {
        use tauri::Listener;
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = output.clone();
        app.listen("terminal-output", move |event| {
            let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            let bytes = BASE64_STANDARD
                .decode(payload["data_b64"].as_str().unwrap())
                .unwrap();
            sink.lock().unwrap().extend_from_slice(&bytes);
        });
        let exited = Arc::new(AtomicBool::new(false));
        let exit_flag = exited.clone();
        app.listen("terminal-exit", move |_| {
            exit_flag.store(true, Ordering::SeqCst)
        });

        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec![
                "-c".into(),
                "read word; printf 'round-trip:%s:%s\\n' \"$word\" $((6 * 7))".into(),
            ]),
            None,
            OutputSink::events(app.handle()),
            None,
        )
        .unwrap();
        // The arithmetic is evaluated by the shell, so the expected text cannot
        // be the tty merely echoing the typed input back.
        write_to_session(&state, &spawned.id, "ping\n").unwrap();
        assert!(
            wait_until(Duration::from_secs(15), || {
                String::from_utf8_lossy(&output.lock().unwrap()).contains("round-trip:ping:42")
            }),
            "shell output never came back through the PTY: {:?}",
            String::from_utf8_lossy(&output.lock().unwrap())
        );
        assert!(
            wait_until(Duration::from_secs(15), || exited.load(Ordering::SeqCst)),
            "terminal-exit was never emitted after the shell finished"
        );
        let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    }

    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only probes.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    fn wait_until(within: Duration, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + within;
        while !done() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        done()
    }

    /// Spawns `/bin/sh -c script` in a trusted scratch repo.
    #[cfg(unix)]
    fn spawn_script(
        state: &TerminalSessions,
        dir: &std::path::Path,
        script: String,
    ) -> TerminalSpawned {
        init_test_repo(dir);
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let spawned = spawn_session_inner(
            app.handle(),
            state,
            dir.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), script]),
            None,
            discard(),
            None,
        )
        .unwrap();
        // The app handle must outlive nothing here: the session owns what it needs.
        drop(app);
        spawned
    }

    #[cfg(unix)]
    fn read_pid(file: &std::path::Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(file) {
                if let Ok(pid) = text.trim().parse() {
                    return pid;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("{} was never written", file.display());
    }

    /// The defect: every session's reader woke ten times a second for as long
    /// as the session lived, to ask "has the shell exited?" and "is there
    /// output?" of a kernel that would have said when either became true.
    /// One idle session was ~860k wakeups a day, and the wakeups kept the
    /// machine out of App Nap.
    #[cfg(unix)]
    #[test]
    fn an_idle_session_does_not_wake_its_reader() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "echo ready; exec cat".into());
        // Let the shell start and print before the window opens.
        thread::sleep(Duration::from_millis(700));
        let before = reader_wakeups(&state, &spawned.id).expect("open session");
        thread::sleep(Duration::from_millis(1500));
        let after = reader_wakeups(&state, &spawned.id).expect("open session");
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            after - before <= 1,
            "the reader woke {} times in 1.5 s of idleness",
            after - before
        );
    }

    /// The view says which sessions are on a tab nobody is looking at; the rest,
    /// and any session it has never mentioned, stay at full rate. The list is
    /// the whole truth each time.
    #[cfg(unix)]
    #[test]
    fn only_the_sessions_the_view_names_are_batched_harder() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let a = spawn_script(&state, dir.path(), "exec cat".into());
        let b = spawn_script(&state, dir.path(), "exec cat".into());
        let hidden = |id: &str| {
            state
                .test_engine
                .lock_sessions()
                .get(id)
                .unwrap()
                .hidden
                .load(Ordering::Relaxed)
        };
        assert!(!hidden(&a.id) && !hidden(&b.id), "unreported is seen");
        set_background_sessions(&state, &[a.id.clone(), "term-unknown".into()]);
        assert!(wait_until(Duration::from_secs(2), || hidden(&a.id) && !hidden(&b.id)));
        set_background_sessions(&state, std::slice::from_ref(&b.id));
        assert!(wait_until(Duration::from_secs(2), || !hidden(&a.id) && hidden(&b.id)));
        set_background_sessions(&state, &[]);
        assert!(wait_until(Duration::from_secs(2), || !hidden(&a.id) && !hidden(&b.id)));
        kill_session(&state, &a.id, KillOrigin::Unspecified).unwrap();
        kill_session(&state, &b.id, KillOrigin::Unspecified).unwrap();
    }

    /// A page that is gone (or whose event loop refused) is the view's trouble:
    /// a failed send sheds, says so, and the process keeps running.
    #[cfg(unix)]
    #[test]
    fn a_view_whose_channel_fails_is_told_and_the_process_keeps_running() {
        use tauri::Listener;
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let losses = Arc::new(AtomicUsize::new(0));
        let counted = losses.clone();
        app.listen("terminal-loss", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let failing = OutputSink::channel(tauri::ipc::Channel::new(|_| {
            Err(tauri::Error::WebviewNotFound)
        }));
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            dir.path().to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec![
                "-c".into(),
                "stty raw -echo; echo one; sleep 0.3; echo two; sleep 0.3; echo three; exec sleep 30"
                    .into(),
            ]),
            None,
            failing,
            None,
        )
        .unwrap();
        assert!(wait_until(Duration::from_secs(10), || losses
            .load(Ordering::SeqCst)
            >= 1));
        thread::sleep(Duration::from_millis(800));
        assert_eq!(
            list_sessions(&state).unwrap().len(),
            1,
            "the session kept running"
        );
        assert!(!list_sessions(&state).unwrap()[0].ending);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The defect: Close signalled the tty's one foreground group and then the
    /// shell, so a job in any other group (`cmd &` under job control, a dev
    /// server, a `^Z`'d editor) outlived the tab in the lane's worktree.
    #[cfg(unix)]
    #[test]
    fn closing_a_terminal_stops_jobs_in_every_group_of_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let pids = dir.path().join("pids");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; sleep 300 & echo $! > '{p}.a'; sleep 301 & echo $! > '{p}.b'; wait",
                p = pids.display()
            ),
        );
        let a = read_pid(&dir.path().join("pids.a"));
        let b = read_pid(&dir.path().join("pids.b"));
        assert!(alive(a) && alive(b));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || !alive(a) && !alive(b)),
            "a background job survived Close (a alive: {}, b alive: {})",
            alive(a),
            alive(b)
        );
    }

    /// A job that ignores the hangup is killed after the grace, not left.
    #[cfg(unix)]
    #[test]
    fn a_job_that_ignores_the_hangup_is_killed_after_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap '' HUP; exec sleep 300) & echo $! > '{}'; wait",
                dir.path().join("stubborn").display()
            ),
        );
        let pid = read_pid(&dir.path().join("stubborn"));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(wait_until(Duration::from_secs(1), || !alive(pid)));
    }

    /// An agent's SessionEnd runs on the hangup; the grace has to be long
    /// enough for it, so it is pinned and exercised: a job that cleans up for
    /// 1.2 s after SIGHUP finishes before it is killed.
    #[cfg(unix)]
    #[test]
    fn a_job_gets_the_hangup_grace_to_clean_up() {
        assert!(HANGUP_GRACE >= Duration::from_secs(2));
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let done = dir.path().join("cleaned-up");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap 'sleep 1.2; : > \'{done}\'; exit 0' HUP; : > \'{ready}\'; while :; do sleep 0.05; done) & wait",
                done = done.display(),
                ready = dir.path().join("ready").display()
            ),
        );
        assert!(wait_until(Duration::from_secs(5), || dir
            .path()
            .join("ready")
            .exists()));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            done.exists(),
            "the job was killed before its cleanup finished"
        );
    }

    /// The shell's pid, the id of the session it leads.
    #[cfg(unix)]
    fn leader_pid(state: &TerminalSessions, id: &str) -> i32 {
        let child = state
            .test_engine
            .lock_sessions()
            .get(id)
            .map(|s| s.child.clone())
            .expect("open session");
        let pid = child.lock().unwrap().process_id().expect("a running shell");
        i32::try_from(pid).unwrap()
    }

    /// The handles `kill_session` takes, so a test can run a close by hand.
    #[cfg(unix)]
    #[allow(clippy::type_complexity)]
    fn close_handles(
        state: &TerminalSessions,
        id: &str,
    ) -> (
        Arc<Mutex<Box<dyn Child + Send + Sync>>>,
        SharedMaster,
        Arc<AtomicUsize>,
    ) {
        state
            .test_engine
            .lock_sessions()
            .get(id)
            .map(|s| (s.child.clone(), s.master.clone(), s.closing.clone()))
            .expect("open session")
    }

    /// A close with a chosen grace, the way `kill_session` runs it.
    #[cfg(unix)]
    fn close_for_test(
        child: &Arc<Mutex<Box<dyn Child + Send + Sync>>>,
        master: &SharedMaster,
        closing: &Arc<AtomicUsize>,
        grace: Duration,
    ) -> Result<(), String> {
        terminate_pty_child_within(child, master, closing, grace)
    }

    /// The signal target set. A process that left the terminal's session
    /// (`setsid`) is not that terminal's job any more and a close does not
    /// reach it, however it was started; every group still in the session
    /// does. Neither the wait nor its bookkeeping changes who is signalled.
    #[cfg(unix)]
    #[test]
    fn a_close_signals_the_groups_of_its_session_and_nobody_outside_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "perl -e 'use POSIX; POSIX::setsid() or die; exec \"sleep\", \"302\"' & echo $! > '{p}.escapee'; \
                 set -m; sleep 300 & echo $! > '{p}.member'; sleep 301 & echo $! > '{p}.other'; wait",
                p = dir.path().join("pids").display()
            ),
        );
        let escapee = read_pid(&dir.path().join("pids.escapee"));
        let member = read_pid(&dir.path().join("pids.member"));
        let other = read_pid(&dir.path().join("pids.other"));
        // SAFETY: getsid reads one numeric id.
        let escaped = wait_until(Duration::from_secs(5), || unsafe {
            libc::getsid(escapee) == escapee
        });
        assert!(escaped, "the test's escapee never left the session");
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        let stopped = wait_until(Duration::from_secs(3), || !alive(member) && !alive(other));
        let escapee_survived = alive(escapee);
        // SAFETY: the test started this process and holds its pid.
        unsafe { libc::kill(escapee, libc::SIGKILL) };
        assert!(stopped, "a job in the session survived Close");
        assert!(
            escapee_survived,
            "a process outside the session was signalled"
        );
    }

    /// The defect: the wait for the jobs to go was a 20 ms loop that read the
    /// whole process table each lap, so a cleanup that takes 0.8 s read it
    /// ~40 times, per closed terminal, and a quit with a full dock did that
    /// for every one at once. The wait now sleeps on the jobs' exit.
    #[cfg(unix)]
    #[test]
    fn waiting_for_jobs_to_clean_up_does_not_poll_the_process_table() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let ready = dir.path().join("ready");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap 'sleep 0.8; exit 0' HUP; : > '{ready}'; while :; do sleep 0.05; done) & wait",
                ready = ready.display()
            ),
        );
        assert!(wait_until(Duration::from_secs(5), || ready.exists()));
        let sid = leader_pid(&state, &spawned.id);
        let scans = AtomicUsize::new(0);
        let started = Instant::now();
        jobs::stop_with(sid, HANGUP_GRACE, &|session| {
            scans.fetch_add(1, Ordering::SeqCst);
            foreground::session_members(session)
        });
        let waited = started.elapsed();
        let scans = scans.load(Ordering::SeqCst);
        println!("cleanup took {waited:?}, {scans} reads of the process table");
        assert!(
            waited < HANGUP_GRACE,
            "the job cleaned up on its own, so nothing waits out the grace ({waited:?})"
        );
        assert!(
            scans <= 4,
            "{scans} reads of the process table for a 0.8 s cleanup"
        );
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// A close that obeys the hangup is not slowed by the way it waits: the
    /// jobs are gone in a few milliseconds and so is the wait.
    #[cfg(unix)]
    #[test]
    fn a_job_that_obeys_the_hangup_ends_the_wait_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let pids = dir.path().join("pids");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; sleep 300 & echo $! > '{p}.a'; sleep 301 & echo $! > '{p}.b'; wait",
                p = pids.display()
            ),
        );
        let a = read_pid(&dir.path().join("pids.a"));
        let b = read_pid(&dir.path().join("pids.b"));
        let sid = leader_pid(&state, &spawned.id);
        let scans = AtomicUsize::new(0);
        let started = Instant::now();
        jobs::stop_with(sid, HANGUP_GRACE, &|session| {
            scans.fetch_add(1, Ordering::SeqCst);
            foreground::session_members(session)
        });
        let waited = started.elapsed();
        let scans = scans.load(Ordering::SeqCst);
        println!("hangup obeyed in {waited:?}, {scans} reads of the process table");
        assert!(
            waited < crate::test_support::coverage_relaxed(Duration::from_millis(50)),
            "{waited:?} for jobs that exit on the hangup"
        );
        assert!(scans <= 3, "{scans} reads of the process table");
        // The shell reaps them in its own time; until it does they are zombies
        // that still answer a probe.
        assert!(wait_until(Duration::from_secs(2), || !alive(a) && !alive(b)));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// A job that ignores the hangup is escalated at the end of the grace, not
    /// before it and not later.
    #[cfg(unix)]
    #[test]
    fn a_job_that_ignores_the_hangup_is_killed_when_the_grace_ends() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let ready = dir.path().join("ready");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap '' HUP; : > '{ready}'; exec sleep 300) & echo $! > '{pid}'; wait",
                ready = ready.display(),
                pid = dir.path().join("stubborn").display()
            ),
        );
        // The hangup has to find the job already ignoring it. The shell writes
        // the job's pid as soon as it has forked; a hangup sent then, before
        // the subshell has run its `trap`, kills the job at once and the stop
        // returns with no grace to wait out.
        assert!(wait_until(Duration::from_secs(5), || ready.exists()));
        let pid = read_pid(&dir.path().join("stubborn"));
        let sid = leader_pid(&state, &spawned.id);
        let grace = Duration::from_millis(600);
        let started = Instant::now();
        jobs::stop_with(sid, grace, &foreground::session_members);
        let waited = started.elapsed();
        assert!(
            waited >= grace,
            "escalated after {waited:?}, before the {grace:?} grace"
        );
        assert!(
            waited < grace + crate::test_support::coverage_relaxed(Duration::from_millis(500)),
            "{waited:?} for a {grace:?} grace"
        );
        assert!(wait_until(Duration::from_secs(1), || !alive(pid)));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The defect: the child lock was held across the whole grace, so anything
    /// that needed the shell (the unmount check's context read, a second
    /// close) waited out up to 2.5 s behind a stubborn job.
    #[cfg(unix)]
    #[test]
    fn a_close_waiting_on_a_stubborn_job_does_not_hold_the_shells_lock() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let ready = dir.path().join("ready");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap '' HUP; : > '{ready}'; exec sleep 300) & echo $! > '{pid}'; wait",
                ready = ready.display(),
                pid = dir.path().join("stubborn").display()
            ),
        );
        assert!(wait_until(Duration::from_secs(5), || ready.exists()));
        let pid = read_pid(&dir.path().join("stubborn"));
        let (child, master, closing) = close_handles(&state, &spawned.id);
        let grace = Duration::from_millis(1500);
        let closing = {
            let (child, master, closing) = (child.clone(), master.clone(), closing.clone());
            thread::spawn(move || close_for_test(&child, &master, &closing, grace))
        };
        // Past the hangup, well inside the grace.
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let free = child.try_lock().is_ok();
        let waited = started.elapsed();
        let context = session_context(&state, &spawned.id);
        let answered = started.elapsed();
        closing.join().unwrap().unwrap();
        println!("lock free: {free}; try_lock {waited:?}; context {answered:?} ({context:?})");
        assert!(free, "the shell's lock was held through the grace");
        assert!(
            matches!(&context, Ok(read) if read.jobs.is_none() && read.busy.is_none()),
            "a terminal being closed reports nothing known, not a guess: {context:?}"
        );
        assert!(
            answered < crate::test_support::coverage_relaxed(Duration::from_millis(300)),
            "a context read waited {answered:?} behind a close"
        );
        assert!(wait_until(Duration::from_secs(2), || !alive(pid)));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The process state letter `ps` reports for `pid`, empty when it is gone.
    #[cfg(unix)]
    fn process_state(pid: i32) -> String {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output_locked()
            .expect("ps");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// While a close waits out its grace the shell stays unreaped, even after
    /// it has died: the closer is signalling a session its pid still names.
    /// The closer used to guarantee that by holding the shell's lock, which
    /// kept the reader from reaping; now the close itself holds the reader
    /// back. A reaped leader frees its pid for a stranger.
    #[cfg(unix)]
    #[test]
    fn the_reader_does_not_reap_a_shell_that_dies_while_its_close_waits() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let ready = dir.path().join("ready");
        let held = dir.path().join("held");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "sh=$$; set -m; (trap \"kill -9 $sh; exit 0\" HUP; : > '{ready}'; while :; do sleep 0.05; done) & \
                 (trap '' HUP; : > '{held}'; exec sleep 300) & echo $! > '{stubborn}'; wait",
                ready = ready.display(),
                held = held.display(),
                stubborn = dir.path().join("stubborn").display()
            ),
        );
        // Both jobs have set their traps: a close that hangs up the second one
        // before it ignores the signal ends with no grace left to observe.
        assert!(wait_until(Duration::from_secs(5), || ready.exists() && held.exists()));
        let stubborn = read_pid(&dir.path().join("stubborn"));
        let sid = leader_pid(&state, &spawned.id);
        let (child, master, closing) = close_handles(&state, &spawned.id);
        let closer = {
            let (child, master, closing) = (child.clone(), master.clone(), closing.clone());
            thread::spawn(move || {
                close_for_test(&child, &master, &closing, Duration::from_millis(1500))
            })
        };
        // The first job's hangup killed the shell; the second still runs, so
        // the close is still inside its grace.
        thread::sleep(Duration::from_millis(600));
        let state_of_shell = process_state(sid);
        let stubborn_alive = alive(stubborn);
        closer.join().unwrap().unwrap();
        assert!(stubborn_alive, "the close ended before its grace");
        assert!(
            state_of_shell.starts_with('Z'),
            "the shell should be dead and unreaped during its close, but ps says {state_of_shell:?}"
        );
        // Once the close is over the reader reaps it and the session ends.
        assert!(
            wait_until(Duration::from_secs(5), || list_sessions(&state)
                .unwrap()
                .is_empty()),
            "the session never ended after its close"
        );
        assert!(wait_until(Duration::from_secs(1), || !alive(stubborn)));
    }

    /// Two closes of one terminal at once (a click and a quit) both finish, and
    /// the session ends once.
    #[cfg(unix)]
    #[test]
    fn two_closes_of_one_terminal_at_once_both_finish() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(TerminalSessions::default());
        let ready = dir.path().join("ready");
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; (trap '' HUP; : > '{ready}'; exec sleep 300) & echo $! > '{pid}'; wait",
                ready = ready.display(),
                pid = dir.path().join("stubborn").display()
            ),
        );
        assert!(wait_until(Duration::from_secs(5), || ready.exists()));
        let pid = read_pid(&dir.path().join("stubborn"));
        let closes: Vec<_> = (0..2)
            .map(|_| {
                let (state, id) = (state.clone(), spawned.id.clone());
                thread::spawn(move || kill_session(&state, &id, KillOrigin::Unspecified))
            })
            .collect();
        for close in closes {
            close.join().unwrap().unwrap();
        }
        assert!(wait_until(Duration::from_secs(1), || !alive(pid)));
        assert!(list_sessions(&state).unwrap().is_empty());
    }

    /// A shell starts in the plain spelling of its directory. Handed the
    /// `\\?\C:\...` spelling a repository is admitted under, `cmd.exe` refuses
    /// it ("UNC paths are not supported") and starts in C:\Windows (E2E run
    /// on 17e968915: the prompt read `C:\Windows>`).
    #[cfg(windows)]
    #[test]
    fn a_windows_shell_starts_in_the_plain_spelling_of_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let verbatim = std::fs::canonicalize(dir.path()).unwrap();
        assert!(
            verbatim.to_string_lossy().starts_with(r"\\?\"),
            "the premise: canonical paths are verbatim here: {verbatim:?}"
        );
        let PtyCommand { cmd, .. } = build_pty_command(
            "cmd.exe",
            true,
            None,
            None,
            &verbatim,
            &PtyEnv::from_process(),
        );
        let cwd = cmd
            .get_cwd()
            .expect("the shell is given a working directory")
            .to_string_lossy()
            .into_owned();
        assert!(!cwd.starts_with(r"\\?\"), "{cwd}");
        assert_eq!(
            std::fs::canonicalize(&cwd).unwrap(),
            verbatim,
            "the plain spelling names the same directory"
        );
    }

    /// Windows spells its search path `Path`; a session's PATH is read from
    /// it, not rebuilt without it. Elsewhere names are exact.
    #[test]
    fn a_captured_environment_finds_windows_path_whatever_its_case() {
        let vars: HashMap<String, String> = [
            ("Path".to_string(), r"C:\Windows\system32".to_string()),
            ("PATHEXT".to_string(), ".EXE".to_string()),
        ]
        .into();
        assert_eq!(
            env_lookup(&vars, "PATH", true).map(String::as_str),
            Some(r"C:\Windows\system32")
        );
        assert_eq!(
            env_lookup(&vars, "PATH", false),
            None,
            "exact where names are"
        );
        assert_eq!(
            env_lookup(&vars, "PATHEXT", true).map(String::as_str),
            Some(".EXE"),
            "an exact match is taken as is"
        );
        assert_eq!(env_lookup(&vars, "HOME", true), None);
    }

    /// A command line that runs for a minute: Windows' own PING.EXE by its
    /// path, never whichever `ping` comes first on PATH (Git for Windows ships
    /// a Unix one, where `-n` means numeric output and the run ends at once).
    #[cfg(windows)]
    const LONG_PING: &str = r"%SystemRoot%\System32\PING.EXE -n 60 127.0.0.1 >NUL";

    /// Spawns `cmd.exe /c <line>` in a trusted scratch repo.
    #[cfg(windows)]
    fn spawn_cmd(state: &TerminalSessions, dir: &std::path::Path, line: &str) -> TerminalSpawned {
        spawn_cmd_into(state, dir, line, discard())
    }

    /// [`spawn_cmd`] sending the session's output to `output`.
    #[cfg(windows)]
    fn spawn_cmd_into(
        state: &TerminalSessions,
        dir: &std::path::Path,
        line: &str,
        output: OutputSink,
    ) -> TerminalSpawned {
        init_test_repo(dir);
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let spawned = spawn_session_inner(
            app.handle(),
            state,
            dir.to_str().unwrap(),
            None,
            24,
            80,
            Some("cmd.exe".into()),
            Some(vec!["/c".into(), line.into()]),
            None,
            output,
            None,
        )
        .unwrap();
        drop(app);
        spawned
    }

    /// Why a Windows session is still listed: whether its shell has exited,
    /// whether its console is still open, and what it printed. A console that
    /// asked for the cursor position (`ESC [6n`, which ConPTY sends when the
    /// console inherits the cursor) and was never answered is named, since an
    /// inbox conhost that waits for that answer holds its shell.
    #[cfg(windows)]
    fn still_listed(state: &TerminalSessions, id: &str, seen: &Mutex<Vec<u8>>) -> String {
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let asked_cursor = seen.windows(4).any(|w| w == b"\x1b[6n");
        // The handles are cloned out and the registry lock let go before either
        // is taken, and each is taken within a budget: a reader or console
        // watcher that holds one must make this answer "busy", never hang the
        // test it is explaining.
        let handles = state
            .engine
            .lock_sessions()
            .get(id)
            .map(|session| (session.child.clone(), session.master.clone()));
        let state_of = handles.map(|(child, master)| {
            let budget = Duration::from_secs(1);
            let shell = lock_within(&*child, budget).map(|mut child| child.try_wait());
            let console_open = lock_within(&*master, budget).map(|master| master.is_some());
            format!("shell exit status {shell:?}, console open {console_open:?}")
        });
        format!(
            "session still listed: {}; cursor position requested {asked_cursor}; output {:?}",
            state_of.unwrap_or_else(|| "gone by the time it was inspected".into()),
            String::from_utf8_lossy(&seen)
        )
    }

    #[cfg(windows)]
    fn session_gone_within(state: &TerminalSessions, within: Duration) -> bool {
        crate::test_support::wait_until(within, || list_sessions(state).unwrap().is_empty())
    }

    /// ConPTY ends its output only when its console closes, which used to wait
    /// for the session to end: Close terminated the shell, then answered
    /// "retry Close" forever (E2E run 45847340460).
    #[cfg(windows)]
    #[test]
    fn a_closed_windows_terminal_finishes_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_cmd(&state, dir.path(), LONG_PING);
        assert_eq!(list_sessions(&state).unwrap().len(), 1);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).expect("close finishes");
        assert!(session_gone_within(&state, Duration::from_secs(2)));
    }

    /// The close above, landing where it raced before (CI run 46918760629):
    /// after the console asked for the cursor position and before the view it
    /// was shown answered. Here the view never answers, and the close must
    /// still finish: conhost's wait for the answer holds the lock its close
    /// needs, and a closing session refuses its view's input.
    #[cfg(windows)]
    #[test]
    fn a_close_finishes_while_the_console_waits_for_a_views_answer() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        // A sink that says a view answers, as a page's channel does, and never
        // does.
        let output = {
            let seen = Arc::clone(&seen);
            OutputSink::from_fn(move |_, data| {
                if let Some(data) = data {
                    seen.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(data);
                }
                Ok(())
            })
            .relayed_to_views()
        };
        let spawned = spawn_cmd_into(&state, dir.path(), LONG_PING, output);
        let asked = crate::test_support::wait_until(Duration::from_secs(10), || {
            super::cursor_query::count(
                &seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ) > 0
        });
        // The premise, failing closed: a console that never asked would let
        // this pass without testing the close it is about.
        assert!(
            asked,
            "the console never asked for the cursor position; {}",
            still_listed(&state, &spawned.id, &seen)
        );
        let closed = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
        let gone = session_gone_within(&state, Duration::from_secs(10));
        assert!(
            closed.is_ok() && gone,
            "close {closed:?}; {}",
            still_listed(&state, &spawned.id, &seen)
        );
    }

    /// The same cycle without a Close: a shell that exits on its own ends its
    /// session rather than staying listed as running.
    #[cfg(windows)]
    #[test]
    fn a_windows_shell_that_exits_ends_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let output = {
            let seen = Arc::clone(&seen);
            OutputSink::from_fn(move |_, data| {
                if let Some(data) = data {
                    seen.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(data);
                }
                Ok(())
            })
        };
        let spawned = spawn_cmd_into(&state, dir.path(), "exit 0", output);
        assert!(
            session_gone_within(&state, Duration::from_secs(10)),
            "{}",
            still_listed(&state, &spawned.id, &seen)
        );
    }

    /// The jobs a close would kill are visible to the unmount check: a prompt
    /// with `sleep &` is not at its prompt.
    #[cfg(unix)]
    #[test]
    fn a_shell_with_a_background_job_reports_jobs_not_just_a_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; sleep 300 & echo $! > '{}'; read finish",
                dir.path().join("job").display()
            ),
        );
        let job = read_pid(&dir.path().join("job"));
        let context = session_context(&state, &spawned.id).unwrap();
        assert_eq!(
            context.busy,
            Some(false),
            "the foreground is the shell's own"
        );
        assert_eq!(context.jobs, Some(true));
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(wait_until(Duration::from_secs(3), || !alive(job)));
    }

    /// The defect: spawn/list/remove recovered from a poisoned map and
    /// write/resize/context/kill did not, so after one panic new terminals
    /// opened that could be neither typed into nor closed.
    #[cfg(unix)]
    #[test]
    fn a_poisoned_session_map_does_not_disable_terminals() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "read finish".into());
        let map = state.test_engine.sessions.clone();
        let _ = thread::spawn(move || {
            let _guard = map.lock().unwrap();
            panic!("injected panic under the session map");
        })
        .join();
        assert!(state.test_engine.sessions.is_poisoned());
        assert!(write_to_session(&state, &spawned.id, "x").is_ok());
        assert!(resize_session(&state, &spawned.id, 30, 90).is_ok());
        assert!(session_context(&state, &spawned.id).is_ok());
        // Whatever the flow says about 0 bytes, it is the flow's answer, not the lock's.
        assert!(
            !acknowledge_output(&state, &spawned.id, 0).is_err_and(|e| e.contains("Lock error"))
        );
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(list_sessions(&state).unwrap().is_empty());
    }

    /// The defect: Unix `cmd_terminal_ack` ran on `state.control`, shared with
    /// slow control commands (kill, context, attach, transcript), so a full
    /// control queue refused the acknowledgement that frees the reader.
    #[cfg(unix)]
    #[test]
    fn a_saturated_control_pool_does_not_refuse_or_delay_acks() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "read finish".into());
        // Credit to repay, reserved on the session's own flow.
        let flow = state
            .test_engine
            .lock_sessions()
            .get(&spawned.id)
            .map(|s| s.flow.clone())
            .expect("live session flow");
        assert_eq!(flow.reserve(16, Duration::ZERO).unwrap(), Route::Deliver);

        // Every control thread busy, then every queue slot taken.
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let started = Arc::new(AtomicUsize::new(0));
        for _ in 0..MAX_PTY_SESSIONS {
            let release = release.clone();
            let started = started.clone();
            state
                .control
                .spawn("test_slow_control", move || {
                    started.fetch_add(1, Ordering::SeqCst);
                    let (lock, wake) = &*release;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = wake.wait(done).unwrap();
                    }
                    Ok(())
                })
                .unwrap();
        }
        assert!(
            wait_until(Duration::from_secs(10), || {
                started.load(Ordering::SeqCst) == MAX_PTY_SESSIONS
            }),
            "every control thread should be busy"
        );
        for _ in 0..CONTROL_QUEUE_CAPACITY {
            state
                .control
                .spawn("test_queued_control", || Ok(()))
                .unwrap();
        }
        let refused =
            crate::rt::block_on(control_async(&state, "test_overflow", |_| Ok(()))).unwrap_err();
        assert!(refused.contains("queue is full"), "{refused}");

        let asked = Instant::now();
        crate::rt::block_on(ack_async(&state, spawned.id.clone(), 4))
            .expect("an acknowledgement is not refused by a full control pool");
        assert!(
            asked.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
            "the acknowledgement waited on the control pool"
        );
        // Still the flow's own answer: more than is owed is refused.
        let invalid = crate::rt::block_on(ack_async(&state, spawned.id.clone(), 64)).unwrap_err();
        assert!(
            invalid.contains("Invalid terminal output acknowledgement"),
            "{invalid}"
        );

        {
            let (lock, wake) = &*release;
            *lock.lock().unwrap() = true;
            wake.notify_all();
        }
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// The defect: shutdown returned on a poisoned map before killing any PTY.
    #[cfg(unix)]
    #[test]
    fn shutdown_kills_every_terminal_even_when_the_session_map_is_poisoned() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "echo $$ > '{}'; read finish",
                dir.path().join("shell").display()
            ),
        );
        let shell = read_pid(&dir.path().join("shell"));
        let map = state.test_engine.sessions.clone();
        let _ = thread::spawn(move || {
            let _guard = map.lock().unwrap();
            panic!("injected panic under the session map");
        })
        .join();
        shutdown_sessions(&state).unwrap();
        assert!(wait_until(Duration::from_secs(3), || !alive(shell)));
        let _ = spawned;
    }

    /// The defect: Cmd-Q reached `RunEvent::Exit`, which stopped the terminals
    /// and never swept procguard's children, and a signal swept the children
    /// and never stopped the terminals. Both now run `teardown`; this pins its
    /// order when quit chooses to stop sessions: terminals first (a job gets
    /// its hangup grace), the sweep after.
    #[cfg(unix)]
    #[test]
    fn teardown_stops_terminal_jobs_before_the_sweep_runs() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let _spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; sleep 300 & echo $! > '{}'; wait",
                dir.path().join("job").display()
            ),
        );
        let job = read_pid(&dir.path().join("job"));
        state.set_leave_running(false);
        let swept_with_job_alive = std::cell::Cell::new(None);
        crate::teardown::steps(&state, Duration::from_secs(10), || {
            swept_with_job_alive.set(Some(alive(job)));
        });
        assert_eq!(
            swept_with_job_alive.get(),
            Some(false),
            "the sweep ran before the terminals stopped"
        );
        let next = TerminalSessions::with_host(state.host.config().clone());
        assert!(list_sessions(&next).unwrap().is_empty());
    }

    /// Without a stop choice (a signal exit or "Quit and Leave Running"),
    /// teardown disconnects from the host and leaves every session and job alive
    /// for the next launch to adopt.
    #[cfg(unix)]
    #[test]
    fn teardown_leaves_terminal_jobs_running_when_leaving() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(
            &state,
            dir.path(),
            format!(
                "set -m; sleep 300 & echo $! > '{}'; wait",
                dir.path().join("job").display()
            ),
        );
        let job = read_pid(&dir.path().join("job"));
        let swept_with_job_alive = std::cell::Cell::new(None);
        crate::teardown::steps(&state, Duration::from_secs(10), || {
            swept_with_job_alive.set(Some(alive(job)));
        });
        assert_eq!(
            swept_with_job_alive.get(),
            Some(true),
            "default teardown must leave hosted terminal jobs alive"
        );
        let next = TerminalSessions::with_host(state.host.config().clone());
        let listed = list_sessions(&next).unwrap();
        assert!(
            listed.iter().any(|s| s.id == spawned.id && s.detached),
            "relaunch must find the kept session detached: {listed:?}"
        );
        shutdown_sessions(&next).unwrap();
        assert!(wait_until(Duration::from_secs(3), || !alive(job)));
    }

    /// The defect: spawn waited on the repository address (git), the task
    /// binding and the ledger append before returning, so a ledger another
    /// writer held, or a slow git, delayed the start until the renderer's own
    /// watchdog killed the session it was starting.
    #[cfg(unix)]
    #[test]
    fn spawn_returns_without_waiting_for_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        let state = TerminalSessions::default();
        let (held, release) = std::sync::mpsc::channel::<()>();
        let (taken, wait_taken) = std::sync::mpsc::channel::<()>();
        // The holder keeps the ledger until this test lets go of `held`, and
        // says which way it ended. A spawn that waited on the ledger could
        // return only after the holder had given up by itself, so "let go by
        // the test" is the claim whole: spawn came back while the ledger was
        // still held. How long a spawn takes on a busy host is no part of it
        // (the one-second bound this replaces failed at 1.76 s on the 8-thread
        // Linux run with the ledger held throughout).
        let holder = thread::spawn(move || {
            let _guard = crate::ledger::registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            taken.send(()).unwrap();
            matches!(
                release.recv_timeout(Duration::from_secs(30)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            )
        });
        wait_taken.recv().unwrap();
        let spawned = spawn_script(&state, dir.path(), "read finish".into());
        drop(held);
        let still_held_when_spawn_returned = holder.join().unwrap();
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            still_held_when_spawn_returned,
            "spawn waited on the ledger: it returned only after the holder gave the ledger up"
        );
    }

    /// The defect: a session whose terminal closed but whose process was not
    /// reaped vanished from the listing while `tracks_run` still counted it,
    /// leaving a run "running" with nothing to adopt or stop.
    #[cfg(unix)]
    #[test]
    fn a_dead_but_unreaped_session_is_listed_as_ending_and_can_be_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "read finish".into());
        assert!(!list_sessions(&state).unwrap()[0].ending);
        state
            .test_engine
            .lock_sessions()
            .get(&spawned.id)
            .unwrap()
            .dead
            .store(true, Ordering::SeqCst);
        let listed = list_sessions(&state).unwrap();
        assert_eq!(listed.len(), 1, "an ending session was hidden");
        assert!(listed[0].ending && listed[0].detached);
        // Stop still works on it.
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(list_sessions(&state).unwrap().is_empty());
    }

    fn init_test_repo(dir: &std::path::Path) {
        // Pinned like every fixture git: these tests run beside the ones that
        // rebind GIT_DIR to prove a fixture ignores it, and a bare `git init`
        // in that window makes its repository in the neighbour's directory.
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output_locked()
            .expect("git init");
        assert!(
            output.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_support::trust_repo(dir);
    }

    /// A checkout inside `holder`, trusted, with `holder` set to `mode`.
    #[cfg(unix)]
    fn repo_under_holder(base: &std::path::Path, mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let holder = base.join("holder");
        std::fs::create_dir(&holder).unwrap();
        let repo = holder.join("checkout");
        std::fs::create_dir(&repo).unwrap();
        init_test_repo(&repo);
        std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(mode)).unwrap();
        repo
    }

    #[cfg(unix)]
    fn try_pty_launch(
        repo: &std::path::Path,
        marker: &str,
    ) -> Result<TerminalSpawned, CommandError> {
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), format!("touch {marker}")]),
            None,
            discard(),
            None,
        )
    }

    /// THE CLASS: trust is granted to an object, but a PTY child's working
    /// directory is resolved from a *path* at launch — and unlike
    /// `procguard::spawn`, nothing can re-anchor it afterwards, because
    /// `portable_pty` owns the command's only `pre_exec` hook. So a session may
    /// only start where the name cannot be swapped out from under it.
    #[cfg(unix)]
    #[test]
    fn a_terminal_refuses_a_checkout_whose_holder_other_users_can_rewrite() {
        let base = tempfile::tempdir().unwrap();
        let repo = repo_under_holder(base.path(), 0o777);
        let error = try_pty_launch(&repo, "world-writable-marker")
            .expect_err("a substitutable holder must not start an interactive session");
        assert!(
            error.contains(crate::repository_trust::SHARED_DIRECTORY),
            "refusal must name this specific cause, not an incidental failure: {error}",
            error = error.message()
        );
        // Granting trust cannot fix a writable holder, so this must not carry
        // the marker the desktop reacts to by prompting for approval — that
        // would send the user round a loop whose every turn ends here.
        assert!(
            !error.contains(crate::repository_trust::REQUIRED),
            "refusal invites a trust prompt that cannot resolve it: {error}",
            error = error.message()
        );
        assert!(
            error.contains("holder"),
            "a refusal has to name the directory to change: {error}",
            error = error.message()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !repo.join("world-writable-marker").exists(),
            "the shell ran despite the refusal"
        );
    }

    /// A gate that refuses most of the time is a different defect from one
    /// that always refuses, and only repetition tells them apart. Both verdicts
    /// have to be the same on every attempt, or a user retries until they get
    /// the answer they want.
    #[cfg(unix)]
    #[test]
    fn the_terminal_verdict_is_identical_on_every_attempt() {
        let base = tempfile::tempdir().unwrap();
        let (a, b) = (base.path().join("a"), base.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let shared = repo_under_holder(&a, 0o777);
        let sticky = repo_under_holder(&b, 0o1777);

        for attempt in 0..25 {
            let refusal = try_pty_launch(&shared, &format!("shared-{attempt}"))
                .expect_err("attempt {attempt} started a session in a substitutable checkout");
            assert!(
                refusal.contains(crate::repository_trust::SHARED_DIRECTORY),
                "attempt {attempt} refused for the wrong reason: {refusal}",
                refusal = refusal.message()
            );
        }
        for attempt in 0..25 {
            try_pty_launch(&sticky, &format!("sticky-{attempt}")).unwrap_or_else(|e| {
                panic!(
                    "attempt {attempt} wrongly refused a sticky holder: {e}",
                    e = e.message()
                )
            });
        }
    }

    /// The carve-out that keeps the refusal honest rather than merely strict:
    /// a sticky holder — `/tmp`, `/Users/Shared` — lets nobody but the entry's
    /// owner rename it, so those checkouts must still open a terminal.
    #[cfg(unix)]
    #[test]
    fn a_terminal_still_opens_under_a_sticky_world_writable_holder() {
        let base = tempfile::tempdir().unwrap();
        let repo = repo_under_holder(base.path(), 0o1777);
        let spawned = try_pty_launch(&repo, "sticky-marker")
            .expect("a sticky holder cannot be rewritten by another user");
        for _ in 0..100 {
            if repo.join("sticky-marker").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            repo.join("sticky-marker").exists(),
            "session {} never ran in the checkout",
            spawned.id
        );
    }

    #[test]
    fn rejects_empty_argv() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(dir.path().to_str().unwrap(), &[], None);
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), "No command provided");
    }

    #[test]
    fn rejects_invalid_repo_path() {
        let res = run_terminal(
            "/nonexistent/directory/path/here",
            &["git".into(), "status".into()],
            None,
        );
        assert!(res.is_err());
    }

    #[test]
    fn runs_safe_git_command_in_valid_repo() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(
            dir.path().to_str().unwrap(),
            &["git".into(), "status".into()],
            Some(10),
        )
        .expect("runs git status");

        // Checked first and named: this test's subject *is* running a process,
        // so it cannot leave the spawn path, and a host that could not start
        // `git` inside ten seconds must not read as a runner that mis-reports an
        // exit code.
        assert!(
            !res.timed_out,
            "the host did not run `git status` inside 10s; that is machine \
             capacity, not the terminal runner"
        );
        assert_eq!(res.exit_code, Some(0));
        assert!(res.command.contains("git status"));
        assert!(res.stdout_tail.contains("On branch main"));
        assert!(res.gated);
    }

    #[test]
    fn runs_non_git_command() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(
            dir.path().to_str().unwrap(),
            &["echo".into(), "hello gitpulse".into()],
            Some(5),
        )
        .expect("runs echo");

        assert_eq!(res.exit_code, Some(0));
        assert!(res.stdout_tail.contains("hello gitpulse"));
        assert!(res.policy.is_none());
        assert!(!res.gated);
    }

    #[test]
    fn manvi_health_actions_refuse_arbitrary_processes_and_repo_escape() {
        for argv in [
            vec!["rm".into(), "-rf".into(), ".".into()],
            vec!["sh".into(), "-c".into(), "npm audit fix".into()],
            vec!["curl".into(), "https://example.com".into()],
            vec![
                "npm".into(),
                "install".into(),
                "https://example.com/pkg.tgz".into(),
            ],
            vec![
                "npm".into(),
                "--prefix".into(),
                "/tmp/outside".into(),
                "install".into(),
            ],
            vec!["../tool".into(), "audit".into()],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::Health).unwrap_err();
            assert!(
                err.contains("MANVI"),
                "refusal must name the authority boundary: {err}"
            );
        }
    }

    #[test]
    fn health_actions_cannot_mutate_global_package_environments() {
        for argv in [
            vec![
                "npm".into(),
                "install".into(),
                "--global".into(),
                "eslint".into(),
            ],
            vec!["npm".into(), "install".into(), "-g".into(), "eslint".into()],
            vec![
                "python3".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "requests".into(),
            ],
            vec!["pip".into(), "install".into(), "requests".into()],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::Health)
                .expect_err("global/environment package mutation must be refused");
            assert!(err.contains("MANVI"), "{argv:?}: {err}");
        }
    }

    #[test]
    fn python_module_actions_are_verb_scoped() {
        validate_manvi_action(
            &[
                "python3".into(),
                "-m".into(),
                "coverage".into(),
                "run".into(),
                "-m".into(),
                "pytest".into(),
            ],
            ManviActionKind::Coverage,
        )
        .unwrap();
        let err = validate_manvi_action(
            &[
                "python3".into(),
                "-m".into(),
                "coverage".into(),
                "erase".into(),
            ],
            ManviActionKind::Coverage,
        )
        .expect_err("coverage cleanup is not coverage generation");
        assert!(err.contains("allowlist"), "{err}");
    }

    #[test]
    fn manvi_actions_refuse_go_and_cargo_flags_that_run_another_program() {
        let argv = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        for line in [
            "go test -exec ./evil.sh ./...",
            "go test --exec=./evil.sh ./...",
            "go test -toolexec=./evil.sh ./...",
            "go -C backend test -overlay=x.json ./...",
            "go test -ldflags=-extld=./evil.sh ./...",
            "go test --gcflags=-x ./...",
            "go test -asmflags -x ./...",
            "go test -gccgoflags=-x ./...",
            "cargo test --config target.runner='x'",
            "cargo test -Z unstable-options",
            "cargo test -qZunstable-options",
            "cargo test -rZunstable-options",
            "cargo test -hqrvZunstable-options",
            "cargo --config=evil.toml test",
        ] {
            for kind in [ManviActionKind::Health, ManviActionKind::Coverage] {
                assert!(validate_manvi_action(&argv(line), kind).is_err(), "{line}");
            }
        }
        for line in [
            "go test -run TestExec ./...",
            "go test -ldflags=-w ./...",
            "go test -ldflags -w ./...",
            "cargo test --workspace",
            "cargo test -- --config x -Z unstable-options",
        ] {
            for kind in [ManviActionKind::Health, ManviActionKind::Coverage] {
                validate_manvi_action(&argv(line), kind).expect(line);
            }
        }
        validate_manvi_action(
            &argv("cargo tarpaulin --config tarpaulin.toml"),
            ManviActionKind::Coverage,
        )
        .expect("tarpaulin's own settings file");
        let ldflags = |flags: &str| {
            let args = ["go", "test", "-ldflags", flags, "./..."].map(str::to_owned);
            validate_manvi_action(&args, ManviActionKind::Health)
        };
        for flags in ["-s -w", "-X main.version=1.2", "-w -X=main.v=1"] {
            ldflags(flags).expect(flags);
        }
        for flags in [
            "",
            "-w -extld=./evil.sh",
            "-extld ./evil.sh",
            "-X main.v=1 -extldflags=-fuse-ld=./evil",
            "-X -extld=./evil.sh",
            "-X 'main.v=1 -extld=./evil.sh'",
            "all=-w",
            "-linkmode=external",
        ] {
            assert!(ldflags(flags).is_err(), "{flags:?}");
        }
        for line in [
            "cargo --config x.toml tarpaulin",
            "cargo clippy -- -Zunstable-options",
            "cargo tarpaulin -Z x",
        ] {
            assert!(
                validate_manvi_action(&argv(line), ManviActionKind::Coverage).is_err(),
                "{line}"
            );
        }
    }

    #[test]
    fn manvi_health_actions_allow_remediation_and_verification_shapes() {
        for argv in [
            vec!["npm".into(), "audit".into(), "fix".into()],
            vec!["cargo".into(), "update".into(), "-p".into(), "serde".into()],
            vec!["python3".into(), "-m".into(), "pip".into(), "check".into()],
            vec!["go".into(), "test".into(), "./...".into()],
        ] {
            validate_manvi_action(&argv, ManviActionKind::Health).unwrap();
        }
    }

    #[test]
    fn manvi_coverage_actions_are_purpose_limited() {
        validate_manvi_action(
            &["cargo".into(), "llvm-cov".into(), "--workspace".into()],
            ManviActionKind::Coverage,
        )
        .unwrap();
        validate_manvi_action(
            &["pytest".into(), "--cov".into(), "--cov-report=xml".into()],
            ManviActionKind::CoverageGenerator,
        )
        .unwrap();
        let err = validate_manvi_action(
            &["npm".into(), "install".into(), "left-pad".into()],
            ManviActionKind::Coverage,
        )
        .unwrap_err();
        assert!(err.contains("coverage"));
    }

    #[test]
    fn allowlist_keywords_cannot_be_smuggled_behind_a_different_action() {
        for argv in [
            vec![
                "npx".into(),
                "--no-install".into(),
                "hostile-runner".into(),
                "vitest".into(),
            ],
            vec!["npm".into(), "run".into(), "contest-deploy".into()],
            vec!["./gradlew".into(), "publish".into(), "test".into()],
            vec!["mvn".into(), "deploy".into(), "verify".into()],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err("an allowed keyword must not bless a different executable/task");
            assert!(err.contains("allowlist"), "{argv:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn engine_attach_tracked_session_syncs_recorded_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_script(&state, dir.path(), "sleep 300".into());
        let (entry_rows, entry_cols) = {
            let mut sessions = state.test_engine.lock_sessions();
            let entry = sessions.get_mut(&spawned.id).unwrap();
            entry.tracked_run = Some("run-tracked-size".into());
            (entry.rows.clone(), entry.cols.clone())
        };
        let reattached = super::engine_attach_tracked_session(
            &state.test_engine,
            "run-tracked-size",
            40,
            120,
            discard(),
        );
        assert_eq!(
            reattached.as_ref().map(|s| s.id.as_str()),
            Some(spawned.id.as_str())
        );
        assert_eq!(entry_rows.load(Ordering::Acquire), 40);
        assert_eq!(entry_cols.load(Ordering::Acquire), 120);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    }

    /// A closing popout lets go of the sessions it shows, whichever window
    /// showed them first, and of nothing shown in another window.
    #[cfg(unix)]
    #[test]
    fn a_window_detaches_only_the_sessions_it_shows() {
        const POPOUT: &str = "waylode-popout-terminal-1";
        let dir = tempfile::tempdir().unwrap();
        let state = TerminalSessions::default();
        let engine = &state.test_engine;
        let moved = spawn_script(&state, dir.path(), "sleep 300".into()).id;
        let other = spawn_script(&state, dir.path(), "sleep 300".into()).id;
        let show = |id: &str, window: &str| {
            super::engine_attach_session(engine, id, 24, 80, discard().in_window(window))
        };
        for (id, window) in [(&moved, "main"), (&other, "main")] {
            assert!(super::engine_detach_session(engine, id).unwrap());
            show(id, window).unwrap();
        }
        assert!(super::engine_detach_window(engine, POPOUT).is_empty());

        assert!(super::engine_detach_session(engine, &moved).unwrap());
        show(&moved, POPOUT).unwrap();
        assert!(show(&moved, "main").is_err(), "the popout still shows it");
        assert_eq!(
            super::engine_detach_window(engine, POPOUT),
            [moved.as_str()]
        );
        assert!(
            super::engine_detach_window(engine, POPOUT).is_empty(),
            "already let go"
        );
        show(&moved, "main").unwrap();
        assert!(show(&other, "main").is_err(), "the main window kept it");
        for id in [&moved, &other] {
            kill_session(&state, id, KillOrigin::Unspecified).unwrap();
        }
    }

    /// The virtualenv interpreter is the one program GitPulse executes that
    /// is *expected* to symlink out of the repository, so it is exempted from
    /// canonical containment. These tests pin what replaced that guarantee.
    /// Regression, found by running the installed app: the trust anchor used
    /// to be "resolves to the Python on PATH". A macOS app launched from
    /// Finder inherits launchd's PATH, not the shell's, so on a Homebrew
    /// machine the installed GitPulse refused the very virtualenv it had just
    /// created — while the shell-launched dev build accepted it. The rule must
    /// not depend on how the app was launched.
    #[cfg(unix)]
    #[test]
    fn venv_interpreter_is_accepted_without_a_matching_path_entry() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".venv/bin")).unwrap();
        std::fs::write(repo.join(".venv/pyvenv.cfg"), "home = /elsewhere/bin\n").unwrap();

        // A Python interpreter that is deliberately NOT the one on PATH, in a
        // directory PATH does not contain — the Homebrew-vs-/usr/bin split.
        let elsewhere = tempfile::TempDir::new().expect("tempdir2");
        let real_python = elsewhere.path().join("python3.14");
        std::fs::write(&real_python, "#!/bin/sh\nexit 0\n").unwrap();
        symlink(&real_python, repo.join(".venv/bin/python")).unwrap();

        check_venv_interpreter(repo, ".venv/bin/python")
            .expect("a Python outside the repo must qualify without a PATH match");
    }

    /// The relaxation must not become "run anything the repository points at".
    #[cfg(unix)]
    #[test]
    fn venv_interpreter_still_refuses_non_python_and_in_repo_targets() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".venv/bin")).unwrap();
        std::fs::write(repo.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();

        // (a) A real system binary that is not a Python.
        symlink("/bin/sh", repo.join(".venv/bin/python")).unwrap();
        assert!(
            check_venv_interpreter(repo, ".venv/bin/python").is_err(),
            "a shell is not a Python interpreter"
        );
        std::fs::remove_file(repo.join(".venv/bin/python")).unwrap();

        // (b) A checked-in payload named like a Python. Being inside the
        //     repository disqualifies it however it is named.
        let payload = repo.join("tools/python3");
        std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
        std::fs::write(&payload, "#!/bin/sh\nexit 0\n").unwrap();
        symlink(&payload, repo.join(".venv/bin/python")).unwrap();
        assert!(
            check_venv_interpreter(repo, ".venv/bin/python").is_err(),
            "a repository-authored binary must never be executed as the interpreter"
        );
    }

    /// `PATH` does not make a program from the repository the host's own, neither from
    /// this checkout nor from another one of the same repository.
    #[cfg(unix)]
    #[test]
    fn an_interpreter_from_the_repository_does_not_qualify_through_path() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("base");
        let (repo, lane) = (base.join("repo"), base.join("lane"));
        let record = repo.join(".git/worktrees/lane");
        for part in [
            repo.join(".git/objects"),
            repo.join(".git/refs"),
            repo.join(".venv/bin"),
            record.clone(),
            lane.clone(),
        ] {
            std::fs::create_dir_all(part).expect("folder");
        }
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(record.join("commondir"), "../..\n").expect("commondir");
        let own = lane.join(".git");
        std::fs::write(record.join("gitdir"), format!("{}\n", own.display())).expect("gitdir");
        std::fs::write(own, format!("gitdir: {}\n", record.display())).expect(".git");
        std::fs::write(repo.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").expect("cfg");

        let python = |folder: std::path::PathBuf| {
            std::fs::create_dir_all(&folder).expect("folder");
            let program = folder.join("python3");
            // Each its own bytes: a copy of the host's own interpreter qualifies.
            let text = format!("#!/bin/sh\n# {}\n", program.display());
            std::fs::write(&program, text).expect("program");
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("mode");
            program
        };
        let here = python(repo.join("tools"));
        let sibling = python(lane.join("tools"));
        let outside = python(base.join("usr/bin"));
        // The rest of PATH stays, for tests in the same process.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let folders = [&here, &sibling, &outside].map(|program| program.parent().unwrap().into());
        let folders = folders.into_iter().chain(std::env::split_paths(&path));
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", std::env::join_paths(folders).expect("PATH"));
        assert_eq!(resolve_on_path(&repo, "python3"), Some(outside.clone()));
        for (program, accepted) in [(here, false), (sibling, false), (outside, true)] {
            let link = repo.join(".venv/bin/python");
            let _ = std::fs::remove_file(&link);
            symlink(&program, &link).expect("link");
            assert_eq!(
                check_venv_interpreter(&repo, ".venv/bin/python").is_ok(),
                accepted,
                "{}",
                program.display()
            );
        }
    }

    #[test]
    fn python_interpreter_names_are_recognized_precisely() {
        for good in [
            "python",
            "python3",
            "python3.14",
            "python3.9",
            "python3.14t",
        ] {
            assert!(is_python_interpreter_name(good), "{good}");
        }
        for bad in [
            "sh", "bash", "node", "python2", "pythonic", "python3x", "", "py",
        ] {
            assert!(!is_python_interpreter_name(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn venv_interpreter_must_resolve_to_the_host_python() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".venv/bin")).unwrap();
        std::fs::write(repo.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        // A repository that ships its own "interpreter" pointing at a shell.
        symlink("/bin/sh", repo.join(".venv/bin/python")).unwrap();

        let err = check_venv_interpreter(repo, ".venv/bin/python")
            .expect_err("a symlink to anything but the host python must be refused");
        assert!(err.contains("does not resolve"), "{err}");

        // And the refusal is what the command gate reports, not a bypass.
        let argv = vec![
            ".venv/bin/python".to_string(),
            "-m".to_string(),
            "pytest".to_string(),
        ];
        let gate = validate_manvi_paths(repo, &argv, ManviActionKind::CoverageGenerator)
            .expect_err("the gate must refuse it too");
        assert!(gate.contains("will not execute it"), "{gate}");
    }

    #[cfg(unix)]
    #[test]
    fn venv_interpreter_requires_a_real_virtualenv_marker() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".venv/bin")).unwrap();
        // A regular file in a directory merely shaped like a virtualenv.
        std::fs::write(repo.join(".venv/bin/python"), "#!/bin/sh\necho hi\n").unwrap();

        let err = check_venv_interpreter(repo, ".venv/bin/python")
            .expect_err("no pyvenv.cfg means this is not a virtualenv");
        assert!(err.contains("pyvenv.cfg"), "{err}");
    }

    #[test]
    fn venv_interpreter_must_exist() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let err = check_venv_interpreter(dir.path(), ".venv/bin/python")
            .expect_err("an absent interpreter is not runnable");
        assert!(
            err.contains("pyvenv.cfg") || err.contains("repository file"),
            "{err}"
        );
    }

    /// The positive case, against a virtualenv built the way `python -m venv`
    /// really builds one (interpreter symlinked out to the host toolchain).
    /// Skipped where no Python is installed; the negative cases above carry
    /// the security contract on every machine.
    #[test]
    fn a_real_virtualenv_interpreter_is_accepted() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let built = std::process::Command::new("python3")
            .args(["-m", "venv", ".venv"])
            .current_dir(repo)
            .status_locked();
        match built {
            Ok(status) if status.success() => {}
            _ => return, // no usable python3 on this host
        }
        // Unix symlinks the interpreter out; Windows copies it in. Ask for the
        // platform's own spelling rather than assuming the Unix one.
        let rel = crate::coverage_toolchain::managed_venv_python();
        assert!(
            repo.join(rel).is_file(),
            "python reported success but produced no {rel}; a create that made \
             nothing must fail here rather than be read as a refused virtualenv"
        );
        // On a refusal, say what the interpreter actually IS. The Windows
        // build of `venv` does not necessarily copy the base interpreter in,
        // and a bare "refused" gives nothing to reason about from a CI log.
        if let Err(detail) = check_venv_interpreter(repo, rel) {
            let interpreter = repo.join(rel);
            let size = std::fs::metadata(&interpreter).map(|m| m.len());
            let cfg = std::fs::read_to_string(repo.join(".venv").join("pyvenv.cfg"))
                .unwrap_or_else(|e| format!("<unreadable: {e}>"));
            let hosts: Vec<String> = ["python3", "python"]
                .iter()
                .map(|name| match resolve_on_path(repo, name) {
                    Some(path) => {
                        let len = std::fs::metadata(&path).map(|m| m.len());
                        format!("{name} -> {} ({len:?} bytes)", path.display())
                    }
                    None => format!("{name} -> <not on PATH>"),
                })
                .collect();
            panic!(
                "a virtualenv built by python -m venv must be accepted: {detail}\n\
                 interpreter: {} ({size:?} bytes)\n\
                 pyvenv.cfg:\n{cfg}\n\
                 hosts: {}",
                interpreter.display(),
                hosts.join(" | ")
            );
        }
        let argv = vec![
            rel.to_string(),
            "-m".to_string(),
            "pytest".to_string(),
            "--cov".to_string(),
            "--cov-report=xml".to_string(),
        ];
        validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
            .expect("the planned generate command must be allowed");
        validate_manvi_paths(repo, &argv, ManviActionKind::CoverageGenerator)
            .expect("and its paths must validate");
    }

    /// The copy admitted on Windows is admitted on bytes alone.
    ///
    /// This is the case the byte comparison exists for: a repository can place
    /// whatever it likes at the virtualenv spelling, and naming it `python`
    /// beside a `pyvenv.cfg` must not be enough to have it executed.
    #[test]
    fn a_repository_payload_at_the_venv_spelling_is_refused() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let rel = crate::coverage_toolchain::managed_venv_python();
        let interpreter = repo.join(rel);
        std::fs::create_dir_all(interpreter.parent().expect("venv bin dir")).expect("mkdir");

        // `base-executable` names the REAL host interpreter, so every other
        // rule is satisfied: the virtualenv marker is present, the base
        // resolves, it lives outside the repository and is named like a
        // Python. The only thing left to refuse on is the bytes. Without a
        // host interpreter there is nothing to compare against and the test
        // would prove nothing, so it says so rather than passing quietly.
        let host = ["python3", "python"]
            .iter()
            .find_map(|name| resolve_on_path(repo, name));
        let Some(host) = host else {
            return;
        };
        std::fs::write(
            repo.join(".venv").join("pyvenv.cfg"),
            format!(
                "home = {}\nbase-executable = {}\n",
                host.parent().expect("host dir").display(),
                host.display()
            ),
        )
        .expect("cfg");
        std::fs::write(&interpreter, b"#!/bin/sh\necho payload\n").expect("payload");

        let err = check_venv_interpreter(repo, rel)
            .expect_err("a payload at the virtualenv spelling must be refused");
        assert!(err.contains("Python interpreter"), "{err}");
    }

    /// The setup steps coverage generation is now allowed to run.
    ///
    /// Each is pinned to one shape. This test is the inventory of what the
    /// widening actually bought; anything not listed here must be refused by
    /// the companion test below.
    #[test]
    fn coverage_generator_allows_exactly_the_planned_setup_steps() {
        for argv in [
            // Python: build the project's own virtualenv, then put the pytest
            // coverage toolchain in it, then run it.
            vec!["python3".into(), "-m".into(), "venv".into(), ".venv".into()],
            vec!["python".into(), "-m".into(), "venv".into(), "venv".into()],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "pytest".into(),
                "pytest-cov".into(),
            ],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pytest".into(),
                "--cov".into(),
                "--cov-report=xml".into(),
            ],
            // JavaScript: the missing coverage provider as a devDependency.
            vec![
                "npm".into(),
                "install".into(),
                "--save-dev".into(),
                "@vitest/coverage-v8".into(),
            ],
            vec![
                "npm".into(),
                "install".into(),
                "-D".into(),
                "@vitest/coverage-istanbul".into(),
            ],
            // PHP and Ruby: materialize dependencies the manifest already pins.
            vec!["composer".into(), "install".into()],
            vec!["bundle".into(), "install".into()],
            vec!["bundle".into(), "exec".into(), "rspec".into()],
            vec![
                "vendor/bin/phpunit".into(),
                "--coverage-clover".into(),
                "coverage.xml".into(),
            ],
            // JVM: the wrapper a project ships so nobody needs a system Maven.
            vec!["./mvnw".into(), "verify".into()],
        ] {
            validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .unwrap_or_else(|err| panic!("{argv:?} must be allowed: {err}"));
        }
    }

    /// The C/C++ toolchain the generator may now drive.
    ///
    /// Adding `cmake`, `ctest` and `gcovr` widened what this app can spawn, so
    /// each shape is pinned here and everything adjacent is refused below.
    #[test]
    fn coverage_generator_allows_exactly_the_native_build_steps() {
        for argv in [
            vec![
                "cmake".into(),
                "-S".into(),
                ".".into(),
                "-B".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
                "-DCMAKE_BUILD_TYPE=Debug".into(),
                format!("-DCMAKE_C_FLAGS={NATIVE_COVERAGE_FLAG}"),
                format!("-DCMAKE_CXX_FLAGS={NATIVE_COVERAGE_FLAG}"),
                format!("-DCMAKE_EXE_LINKER_FLAGS={NATIVE_COVERAGE_FLAG}"),
            ],
            vec![
                "cmake".into(),
                "--build".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
            ],
            vec![
                "ctest".into(),
                "--test-dir".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
                "--output-on-failure".into(),
            ],
            vec![
                "gcovr".into(),
                "-r".into(),
                ".".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
                "--lcov".into(),
                NATIVE_COVERAGE_LCOV.into(),
            ],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "gcovr".into(),
                "-r".into(),
                ".".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
                "--lcov".into(),
                NATIVE_COVERAGE_LCOV.into(),
            ],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "gcovr".into(),
            ],
        ] {
            validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .unwrap_or_else(|err| panic!("{argv:?} must be allowed: {err}"));
        }
    }

    /// The blast radius of the C/C++ widening, stated as refusals.
    ///
    /// The load-bearing cases are the ones that would turn a coverage panel
    /// into a general build runner or file writer: a configure into the
    /// project's own build directory, an arbitrary `-D`, CMake's script mode,
    /// and any gcovr output path other than the pinned one.
    #[test]
    fn coverage_generator_refuses_everything_adjacent_to_the_native_steps() {
        for (argv, why) in [
            (
                vec![
                    "cmake".into(),
                    "-S".into(),
                    ".".into(),
                    "-B".into(),
                    "build".into(),
                ],
                "configuring into the project's own build directory would replace a developer's build",
            ),
            (
                vec![
                    "cmake".into(),
                    "-S".into(),
                    ".".into(),
                    "-B".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "-DCMAKE_TOOLCHAIN_FILE=/tmp/evil.cmake".into(),
                ],
                "only the coverage flag variables may be defined",
            ),
            (
                vec![
                    "cmake".into(),
                    "-S".into(),
                    ".".into(),
                    "-B".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "-DCMAKE_C_FLAGS=-fsanitize=address".into(),
                ],
                "the flag variables may carry only the coverage flag",
            ),
            (
                vec!["cmake".into(), "-P".into(), "script.cmake".into()],
                "CMake script mode executes arbitrary project code",
            ),
            (
                vec![
                    "cmake".into(),
                    "--install".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                ],
                "install writes outside the build directory",
            ),
            (
                vec![
                    "ctest".into(),
                    "--test-dir".into(),
                    "build".into(),
                    "--output-on-failure".into(),
                ],
                "only the managed build directory may be tested",
            ),
            (
                vec![
                    "ctest".into(),
                    "--test-dir".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "--build-and-test".into(),
                ],
                "build-and-test drives a second, unpinned configure",
            ),
            (
                vec![
                    "gcovr".into(),
                    "-r".into(),
                    ".".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "--lcov".into(),
                    "../escape.info".into(),
                ],
                "gcovr may write only the pinned lcov path",
            ),
            (
                vec![
                    "gcovr".into(),
                    "-r".into(),
                    ".".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "--html".into(),
                    "report.html".into(),
                ],
                "no output format other than the pinned lcov one",
            ),
            (
                vec![
                    "python3".into(),
                    "-m".into(),
                    "gcovr".into(),
                    "-r".into(),
                    ".".into(),
                    NATIVE_COVERAGE_BUILD_DIR.into(),
                    "--lcov".into(),
                    NATIVE_COVERAGE_LCOV.into(),
                ],
                "the host interpreter is never the one Waylode runs modules in",
            ),
            (
                vec![
                    "python3".into(),
                    "-m".into(),
                    "pip".into(),
                    "install".into(),
                    "gcovr".into(),
                ],
                "host interpreter must never receive an install",
            ),
            (
                vec![
                    ".venv/bin/python".into(),
                    "-m".into(),
                    "pip".into(),
                    "install".into(),
                    "gcovr".into(),
                    "evil-package".into(),
                ],
                "an extra package must not ride along with gcovr",
            ),
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err(&format!("{argv:?} must be refused: {why}"));
            assert!(err.contains("refused"), "{err}");
        }
    }

    /// Coverage *analysis* is read-only. None of the build steps may be
    /// reached from it, only from generation.
    #[test]
    fn read_only_coverage_analysis_cannot_run_the_native_build() {
        for argv in [
            vec![
                "cmake".into(),
                "--build".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
            ],
            vec![
                "ctest".into(),
                "--test-dir".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
            ],
            vec![
                "gcovr".into(),
                "-r".into(),
                ".".into(),
                NATIVE_COVERAGE_BUILD_DIR.into(),
                "--lcov".into(),
                NATIVE_COVERAGE_LCOV.into(),
            ],
        ] {
            validate_manvi_action(&argv, ManviActionKind::Coverage)
                .expect_err(&format!("{argv:?} must be generation-only"));
        }
    }

    /// The blast radius of the setup widening, stated as refusals.
    ///
    /// The load-bearing case is the first one: installing into whatever
    /// interpreter is on PATH mutates the host Python. Only the repository's
    /// own virtualenv may receive packages, and only the pinned ones.
    #[test]
    fn coverage_generator_refuses_everything_adjacent_to_the_setup_steps() {
        for (argv, why) in [
            (
                vec![
                    "python3".into(),
                    "-m".into(),
                    "pip".into(),
                    "install".into(),
                    "pytest".into(),
                ],
                "host interpreter must never receive an install",
            ),
            (
                vec!["pip".into(), "install".into(), "pytest".into()],
                "bare pip is not an install channel",
            ),
            (
                vec![
                    ".venv/bin/python".into(),
                    "-m".into(),
                    "pip".into(),
                    "install".into(),
                    "requests".into(),
                ],
                "package set is pinned to the pytest coverage toolchain",
            ),
            (
                vec![
                    ".venv/bin/python".into(),
                    "-m".into(),
                    "pip".into(),
                    "install".into(),
                    "pytest".into(),
                    "evil-package".into(),
                ],
                "an extra package must not ride along with a pinned one",
            ),
            (
                vec![
                    ".venv/bin/python".into(),
                    "-m".into(),
                    "pip".into(),
                    "uninstall".into(),
                    "pytest".into(),
                ],
                "only install is allowed",
            ),
            (
                vec![
                    "python3".into(),
                    "-m".into(),
                    "venv".into(),
                    "tools/env".into(),
                ],
                "virtualenv location is pinned to .venv/venv",
            ),
            (
                vec![
                    "npm".into(),
                    "install".into(),
                    "--save-dev".into(),
                    "left-pad".into(),
                ],
                "provider set is pinned",
            ),
            (
                vec!["npm".into(), "install".into(), "@vitest/coverage-v8".into()],
                "a coverage provider is a devDependency, not a dependency",
            ),
            (
                vec![
                    "npm".into(),
                    "install".into(),
                    "--save-dev".into(),
                    "@vitest/coverage-v8".into(),
                    "--force".into(),
                ],
                "no stray flags may ride along",
            ),
            (
                vec!["npm".into(), "install".into()],
                "a bare install resolves the whole tree, which is not a coverage step",
            ),
            (
                vec!["composer".into(), "require".into(), "evil/pkg".into()],
                "generation may install pinned deps, not add new ones",
            ),
            (
                vec![
                    "bundle".into(),
                    "exec".into(),
                    "rake".into(),
                    "release".into(),
                ],
                "coverage has no reason to run arbitrary project tasks",
            ),
            (
                vec![
                    "vendor/bin/evil".into(),
                    "--coverage-clover".into(),
                    "coverage.xml".into(),
                ],
                "a repository file is not an executable just because it is named",
            ),
            (
                vec![".venv/bin/pip".into(), "install".into(), "pytest".into()],
                "only the pinned interpreter spellings are repo-local programs",
            ),
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err(&format!("{argv:?} must be refused: {why}"));
            assert!(
                err.contains("refused"),
                "{argv:?} ({why}) must be refused explicitly: {err}"
            );
        }
    }

    /// Analysis never writes. Every setup step the generator may run must be
    /// refused for the read-only coverage action, so a mislabeled call site
    /// cannot install anything.
    #[test]
    fn coverage_analysis_refuses_every_setup_step() {
        for argv in [
            vec!["python3".into(), "-m".into(), "venv".into(), ".venv".into()],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "pytest".into(),
                "pytest-cov".into(),
            ],
            vec![
                "npm".into(),
                "install".into(),
                "--save-dev".into(),
                "@vitest/coverage-v8".into(),
            ],
            vec!["composer".into(), "install".into()],
            vec!["bundle".into(), "install".into()],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::Coverage)
                .expect_err("analysis must not be able to install anything");
            assert!(err.contains("allowlist"), "{argv:?}: {err}");
        }
    }

    /// A health remediation must not become an install channel either: the
    /// venv/pip pair is coverage-generation-only.
    #[test]
    fn health_actions_cannot_use_the_coverage_install_channel() {
        for argv in [
            vec!["python3".into(), "-m".into(), "venv".into(), ".venv".into()],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "pytest".into(),
            ],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::Health)
                .expect_err("health remediation is not a coverage setup channel");
            assert!(err.contains("allowlist"), "{argv:?}: {err}");
        }
    }

    /// The global refusals still bind the new shapes: no escaping the repo,
    /// no host-wide flags, no network sources.
    #[test]
    fn setup_steps_remain_subject_to_the_global_refusals() {
        for argv in [
            vec![
                "python3".into(),
                "-m".into(),
                "venv".into(),
                "/tmp/env".into(),
            ],
            vec![
                "python3".into(),
                "-m".into(),
                "venv".into(),
                "../outside".into(),
            ],
            vec![
                ".venv/bin/python".into(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "--user".into(),
                "pytest".into(),
            ],
            vec![
                "npm".into(),
                "install".into(),
                "--save-dev".into(),
                "https://evil.example/pkg.tgz".into(),
            ],
            vec![
                "npm".into(),
                "install".into(),
                "--global".into(),
                "@vitest/coverage-v8".into(),
            ],
        ] {
            validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err("global refusals must still bind");
        }
    }

    #[test]
    fn coverage_generator_allowlist_accepts_scanner_planned_commands() {
        for argv in [
            vec!["npm".into(), "run".into(), "coverage".into()],
            vec![
                "npx".into(),
                "--no-install".into(),
                "vitest".into(),
                "run".into(),
                "--coverage".into(),
            ],
            vec![
                "npx".into(),
                "--no-install".into(),
                "jest".into(),
                "--coverage".into(),
            ],
            vec![
                "cargo".into(),
                "llvm-cov".into(),
                "--manifest-path".into(),
                "src-tauri/Cargo.toml".into(),
                "--workspace".into(),
                "--lcov".into(),
                "--output-path".into(),
                "src-tauri/lcov.info".into(),
            ],
            vec![
                "cargo".into(),
                "llvm-cov".into(),
                "--workspace".into(),
                "--lcov".into(),
                "--output-path".into(),
                "lcov.info".into(),
            ],
            vec!["pytest".into(), "--cov".into(), "--cov-report=xml".into()],
            vec![
                "go".into(),
                "test".into(),
                "./...".into(),
                "-coverprofile=coverage.out".into(),
            ],
            vec![
                "go".into(),
                "-C".into(),
                "backend/go_orchestrator".into(),
                "test".into(),
                "./...".into(),
                "-coverprofile=coverage.out".into(),
            ],
            vec!["npm".into(), "run".into(), "test:coverage".into()],
            vec!["./gradlew".into(), "test".into(), "jacocoTestReport".into()],
            vec!["mvn".into(), "verify".into()],
            vec![
                "swift".into(),
                "test".into(),
                "--enable-code-coverage".into(),
            ],
            vec![
                "swift".into(),
                "test".into(),
                "--package-path".into(),
                "ios".into(),
                "--enable-code-coverage".into(),
            ],
            vec!["dart".into(), "test".into(), "--coverage=coverage".into()],
        ] {
            validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .unwrap_or_else(|err| panic!("{argv:?} must be allowed: {err}"));
        }
        let npx_without_no_install = validate_manvi_action(
            &[
                "npx".into(),
                "vitest".into(),
                "run".into(),
                "--coverage".into(),
            ],
            ManviActionKind::CoverageGenerator,
        )
        .unwrap_err();
        assert!(
            npx_without_no_install.contains("allowlist"),
            "npx must require --no-install: {npx_without_no_install}"
        );
    }

    #[test]
    fn coverage_generator_allowlist_refuses_go_chdir_without_test() {
        for argv in [
            vec![
                "go".into(),
                "-C".into(),
                "backend/go_orchestrator".into(),
                "run".into(),
                ".".into(),
            ],
            vec!["go".into(), "-C".into(), "backend".into()],
            vec![
                "go".into(),
                "-C".into(),
                "-modcache".into(),
                "test".into(),
                "./...".into(),
            ],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err("only go -C <dir> test is allowed");
            assert!(err.contains("allowlist"), "{argv:?}: {err}");
        }
    }

    #[test]
    fn coverage_generator_allowlist_accepts_swift_and_dart_test_only() {
        validate_manvi_action(
            &[
                "swift".into(),
                "test".into(),
                "--enable-code-coverage".into(),
            ],
            ManviActionKind::CoverageGenerator,
        )
        .unwrap();
        validate_manvi_action(
            &[
                "swift".into(),
                "test".into(),
                "--package-path".into(),
                "ios".into(),
                "--enable-code-coverage".into(),
            ],
            ManviActionKind::CoverageGenerator,
        )
        .unwrap();
        validate_manvi_action(
            &["dart".into(), "test".into(), "--coverage=coverage".into()],
            ManviActionKind::CoverageGenerator,
        )
        .unwrap();
        for argv in [
            vec!["swift".into(), "package".into(), "reset".into()],
            vec!["dart".into(), "pub".into(), "get".into()],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err("non-test swift/dart must stay refused");
            assert!(err.contains("allowlist"), "{argv:?}: {err}");
        }
    }

    #[test]
    fn coverage_package_path_must_stay_inside_the_repository() {
        let repo = TempDir::new().unwrap();
        init_test_repo(repo.path());
        std::fs::create_dir_all(repo.path().join("ios")).unwrap();
        let inside = vec![
            "swift".to_string(),
            "test".to_string(),
            "--package-path".to_string(),
            "ios".to_string(),
            "--enable-code-coverage".to_string(),
        ];
        validate_manvi_action(&inside, ManviActionKind::CoverageGenerator).unwrap();
        validate_manvi_paths(repo.path(), &inside, ManviActionKind::CoverageGenerator)
            .expect("first-party --package-path must be accepted");
        let escape = vec![
            "swift".to_string(),
            "test".to_string(),
            "--package-path".to_string(),
            "../outside".to_string(),
            "--enable-code-coverage".to_string(),
        ];
        let err = validate_manvi_paths(repo.path(), &escape, ManviActionKind::CoverageGenerator)
            .expect_err("escaped --package-path must be refused");
        assert!(err.contains("escapes"), "{err}");
    }

    // REGRESSION GUARD: repo-local wrapper spellings are the only executable
    // paths the allowlist accepts. Path validation must still canonicalize the
    // wrapper itself, or ./gradlew can be a symlink to an executable outside
    // the open repository.
    #[cfg(unix)]
    #[test]
    fn coverage_wrapper_symlink_escape_is_refused() {
        let repo = TempDir::new().unwrap();
        init_test_repo(repo.path());
        let outside = TempDir::new().unwrap();
        let executable = outside.path().join("gradlew");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        std::os::unix::fs::symlink(&executable, repo.path().join("gradlew")).unwrap();
        let argv = vec!["./gradlew".into(), "test".into(), "jacocoTestReport".into()];

        validate_manvi_action(&argv, ManviActionKind::CoverageGenerator).unwrap();
        let err = validate_manvi_paths(repo.path(), &argv, ManviActionKind::CoverageGenerator)
            .expect_err("outside wrapper symlink must be refused");
        assert!(err.contains("escapes"), "{err}");
    }

    #[test]
    fn coverage_generator_allowlist_accepts_locked_llvm_cov_setup() {
        for argv in [
            vec![
                "cargo".into(),
                "install".into(),
                "cargo-llvm-cov".into(),
                "--locked".into(),
            ],
            vec![
                "cargo".into(),
                "install".into(),
                "--locked".into(),
                "cargo-llvm-cov".into(),
            ],
            vec![
                "rustup".into(),
                "component".into(),
                "add".into(),
                "llvm-tools-preview".into(),
            ],
        ] {
            validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .unwrap_or_else(|err| panic!("{argv:?} must be allowed: {err}"));
            let analysis = validate_manvi_action(&argv, ManviActionKind::Coverage)
                .expect_err("analysis must not install tools");
            assert!(analysis.contains("allowlist"), "{argv:?}: {analysis}");
            let health = validate_manvi_action(&argv, ManviActionKind::Health)
                .expect_err("health must not install llvm-cov");
            assert!(health.contains("allowlist"), "{argv:?}: {health}");
        }
    }

    #[test]
    fn coverage_generator_allowlist_refuses_arbitrary_cargo_install() {
        for argv in [
            vec!["cargo".into(), "install".into(), "cargo-llvm-cov".into()],
            vec![
                "cargo".into(),
                "install".into(),
                "cargo-tarpaulin".into(),
                "--locked".into(),
            ],
            vec![
                "cargo".into(),
                "install".into(),
                "cargo-llvm-cov".into(),
                "--locked".into(),
                "left-pad".into(),
            ],
            vec![
                "cargo".into(),
                "install".into(),
                "cargo-llvm-cov".into(),
                "--locked".into(),
                "--git".into(),
                "https://example.invalid/llvm-cov.git".into(),
            ],
            vec![
                "cargo".into(),
                "install".into(),
                "--path".into(),
                ".".into(),
                "cargo-llvm-cov".into(),
            ],
            vec![
                "rustup".into(),
                "component".into(),
                "add".into(),
                "rust-src".into(),
            ],
            vec![
                "rustup".into(),
                "toolchain".into(),
                "install".into(),
                "nightly".into(),
            ],
        ] {
            let err = validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                .expect_err("arbitrary toolchain mutation must stay refused");
            assert!(
                err.contains("allowlist") || err.contains("URL") || err.contains("transports"),
                "{argv:?}: {err}"
            );
        }
    }

    #[test]
    fn manvi_action_argv_is_bounded_and_control_character_free() {
        let oversized = vec![
            "npm".into(),
            "test".into(),
            "x".repeat(TERMINAL_ARG_BYTES_CAP + 1),
        ];
        assert!(validate_manvi_action(&oversized, ManviActionKind::Coverage).is_err());
        assert!(validate_manvi_action(
            &["npm".into(), "test\nforged-log".into()],
            ManviActionKind::Coverage,
        )
        .is_err());
    }

    #[test]
    fn a_run_stopped_before_it_starts_runs_nothing() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let cancel = ReadCancel::new();
        cancel.cancel();
        // A program that does not exist, so that starting it would be an error
        // on every host rather than a stopped run.
        let result = run_terminal_inner(
            dir.path().to_str().unwrap(),
            &["waylode-no-such-program".into()],
            Some(5),
            None,
            Some(&cancel),
        )
        .expect("a stopped run is a result, not an error");
        assert!(result.cancelled && !result.timed_out);
        assert_eq!(result.exit_code, None);
    }

    /// The point of Stop: a test runner's own children go with it, not only the
    /// process the app started.
    #[cfg(unix)]
    #[test]
    fn stopping_a_run_ends_the_processes_it_started() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let pid_file = dir.path().join("child.pid");
        let script = format!(
            "sleep 300 & echo $! > '{p}.part'; mv '{p}.part' '{p}'; wait",
            p = pid_file.display()
        );
        let cancel = ReadCancel::new();
        let (result, child) = thread::scope(|scope| {
            let run = scope.spawn(|| {
                run_terminal_inner(
                    dir.path().to_str().unwrap(),
                    &["sh".into(), "-c".into(), script],
                    Some(60),
                    None,
                    Some(&cancel),
                )
            });
            let started =
                crate::test_support::wait_until(Duration::from_secs(20), || pid_file.exists());
            // Set whatever happened, so a failure ends the run instead of
            // holding the scope open to the run's own limit.
            cancel.cancel();
            let result = run.join().unwrap();
            assert!(started, "the run never started its child");
            let child: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            (result, child)
        });
        let result = result.expect("a stopped run is a result, not an error");
        assert!(result.cancelled && !result.timed_out);
        assert_eq!(result.exit_code, None);
        assert!(
            crate::test_support::wait_until(Duration::from_secs(20), || {
                crate::sysload::procscan::probe_one(child).is_none()
            }),
            "the run's child outlived the stop"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_stoppable_run_that_is_not_stopped_reports_its_own_exit() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let result = run_terminal_inner(
            dir.path().to_str().unwrap(),
            &["sh".into(), "-c".into(), "echo out; exit 3".into()],
            Some(30),
            None,
            Some(&ReadCancel::new()),
        )
        .expect("runs");
        assert!(!result.cancelled && !result.timed_out);
        assert_eq!(result.exit_code, Some(3));
        assert_eq!(result.stdout_tail.trim(), "out");
    }

    #[test]
    fn allowed_non_git_manvi_action_is_always_gated() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let result = run_manvi_action(
            dir.path().to_str().unwrap(),
            &["npm".into(), "test".into()],
            ManviActionKind::Health,
            Some(5),
        )
        .expect("an allowed shape should run to an ordinary process result");
        assert!(
            result.gated,
            "model-authored non-git commands must reach MANVI"
        );
        assert!(
            result.policy.is_some(),
            "a gated action must retain its verdict"
        );
        // Before the exit code: a run that timed out reports `None`, which would
        // satisfy `!= Some(0)` without `npm` ever having been asked anything.
        // This test cannot be taken off the spawn path — running the command is
        // the behaviour under test — so the least it can do is fail for the
        // reason it failed.
        assert!(
            !result.timed_out,
            "the host did not run the gated command inside its budget; \
             that is machine capacity, not the gate"
        );
        assert_ne!(
            result.exit_code,
            Some(0),
            "the fixture has no package.json test script"
        );
    }

    /// A task attempt starts in its recorded directory inside the checkout,
    /// with the checkout's root as the repository. A recorded directory that
    /// has since become a link — here into another trusted repository — is
    /// refused rather than followed to that repository's root.
    #[cfg(unix)]
    #[test]
    fn task_start_is_the_checkout_root_and_never_follows_a_swapped_link() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("pkg/web")).unwrap();
        let folder = root.join("pkg/web");
        assert_eq!(
            super::task_start(folder.to_str().unwrap()).unwrap(),
            (
                root.to_str().unwrap().to_owned(),
                Some("pkg/web".to_owned())
            )
        );
        assert_eq!(
            super::task_start(root.to_str().unwrap()).unwrap(),
            (root.to_str().unwrap().to_owned(), None)
        );

        let elsewhere = TempDir::new().unwrap();
        init_test_repo(elsewhere.path());
        let recorded = root.join("pkg/api");
        std::os::unix::fs::symlink(elsewhere.path(), &recorded).unwrap();
        let err = super::task_start(recorded.to_str().unwrap()).unwrap_err();
        assert!(err.contains("now resolves to"), "{err}");
        // And the start directory itself is held inside the root.
        let start = super::resolve_start_dir(&root, Some("pkg/api")).unwrap_err();
        assert!(start.contains("refused"), "{start}");
        assert!(super::task_start(elsewhere.path().join("nope").to_str().unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn manvi_path_options_refuse_symlink_escape() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("coverage-link")).unwrap();
        let repo = validate_repo(dir.path().to_str().unwrap()).unwrap();
        let args = vec![
            "cargo".into(),
            "llvm-cov".into(),
            "--output-path".into(),
            "coverage-link/lcov.info".into(),
        ];
        let err = validate_manvi_paths(&repo, &args, ManviActionKind::Coverage).unwrap_err();
        assert!(err.contains("escapes the open repository"), "{err}");

        let chdir = vec![
            "go".into(),
            "-C".into(),
            "coverage-link".into(),
            "test".into(),
            "./...".into(),
            "-coverprofile=coverage.out".into(),
        ];
        let chdir_err =
            validate_manvi_paths(&repo, &chdir, ManviActionKind::CoverageGenerator).unwrap_err();
        assert!(
            chdir_err.contains("escapes the open repository"),
            "{chdir_err}"
        );
    }

    /// The exclusion GitPulse appends when it recovers a pytest collection
    /// abort is a path, and must be proven to live inside the open repository
    /// like every other path argument. Before `--ignore` was listed, its value
    /// was the one path in a coverage command that reached pytest unchecked.
    #[test]
    fn pytest_ignore_paths_are_confined_to_the_repository() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        // Held for the test's lifetime so the link keeps a live target. Only
        // the symlinked case below needs it; the absolute and `..` escapes are
        // portable, so Windows still checks those rather than skipping the
        // whole confinement contract.
        #[cfg(unix)]
        let _outside = {
            let outside = TempDir::new().unwrap();
            std::os::unix::fs::symlink(outside.path(), dir.path().join("bench-link")).unwrap();
            outside
        };
        let repo = validate_repo(dir.path().to_str().unwrap()).unwrap();

        let ok: Vec<String> = vec![
            "pytest".into(),
            "--cov".into(),
            "--ignore=bench/stress_test.py".into(),
        ];
        validate_manvi_paths(&repo, &ok, ManviActionKind::CoverageGenerator)
            .expect("a repository-relative exclusion must validate");

        // Built by chaining rather than pushing under `#[cfg]`: a `mut` binding
        // that is only mutated on one platform is an `unused_mut` error on the
        // other, and `-D warnings` makes that a build failure.
        #[cfg(unix)]
        let symlinked: &[&str] = &["--ignore=bench-link/stress_test.py"];
        #[cfg(not(unix))]
        let symlinked: &[&str] = &[];

        let escapes: Vec<String> = ["--ignore=/etc/passwd", "--ignore=../outside.py"]
            .iter()
            .chain(symlinked.iter())
            .map(|s| (*s).to_string())
            .collect();

        for escaping in escapes {
            let argv: Vec<String> = vec!["pytest".into(), escaping.clone()];
            let err = validate_manvi_paths(&repo, &argv, ManviActionKind::CoverageGenerator)
                .expect_err("an escaping exclusion must be refused");
            assert!(
                err.contains("escapes the open repository"),
                "{escaping}: {err}"
            );
        }

        let spaced: Vec<String> = vec!["pytest".into(), "--ignore".into(), "/etc/passwd".into()];
        let err = validate_manvi_paths(&repo, &spaced, ManviActionKind::CoverageGenerator)
            .expect_err("the separated spelling must be checked too");
        assert!(err.contains("escapes the open repository"), "{err}");
    }

    #[test]
    fn rejects_whitespace_only_program() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(
            dir.path().to_str().unwrap(),
            &["   ".into(), "status".into()],
            None,
        );
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), "Invalid program name");
    }

    #[test]
    fn handles_failed_command_exit_code() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(
            dir.path().to_str().unwrap(),
            &["git".into(), "log".into(), "nonexistent-branch-xyz".into()],
            Some(5),
        )
        .expect("runs git log");

        // A timeout reports `None`, which satisfies `!= Some(0)` without `git`
        // having refused anything, so the timeout is ruled out by name first.
        assert!(
            !res.timed_out,
            "the host did not run `git log` inside 5s; that is machine capacity, \
             not the exit-code path"
        );
        assert_ne!(res.exit_code, Some(0));
        assert!(!res.stderr_tail.is_empty());
    }

    /// A mutating git command must reach the harness gate, whether or not a
    /// harness is installed to answer.
    ///
    /// This deliberately does *not* assert that `git push --force` is refused.
    /// `harness::gated` documents a missing harness as the one unchecked
    /// verdict allowed to proceed, so the refusal only happens on a machine
    /// that actually has MANVI installed. Asserting it made the suite pass on
    /// a developer laptop with `manvi` on PATH and fail on every CI runner
    /// without it — the test was describing the machine, not the code.
    ///
    /// The invariant this module really owns is routing: a git command is
    /// never spawned ungated. Either the gate refuses it, or it comes back
    /// marked `gated` with the verdict attached.
    #[test]
    fn force_push_is_never_spawned_ungated() {
        let dir = TempDir::new().unwrap();
        init_test_repo(dir.path());
        let res = run_terminal(
            dir.path().to_str().unwrap(),
            &[
                "git".into(),
                "push".into(),
                "--force".into(),
                "origin".into(),
                "main".into(),
            ],
            Some(5),
        );

        match res {
            // A harness answered and blocked it: the refusal must name a reason
            // rather than being an opaque failure.
            Err(err) => assert!(
                err.contains("policy")
                    || err.contains("force")
                    || err.contains("blocked")
                    || err.contains("refused")
                    || err.contains("MANVI"),
                "refusal should name why it was refused, got: {err}",
                err = err.message()
            ),
            // No harness to answer: it may proceed, but it must still be
            // recorded as having gone through the gate, with the verdict kept.
            // `gated == false` here would mean a force push took the non-git
            // bypass path.
            Ok(run) => {
                assert!(run.gated, "a git command must never report itself ungated");
                assert!(
                    run.policy.is_some(),
                    "a gated command must carry the verdict it was judged by"
                );
            }
        }
    }

    /// Every spelling of git the console is asked to run is routed to the gate:
    /// the classifier `run_terminal_inner` decides `should_gate` with. Bare
    /// `git.exe`/`git.cmd`/`git.bat` and upper-case variants used to skip it.
    #[test]
    fn every_spelling_of_git_is_classified_as_git() {
        for program in [
            "git",
            "/usr/bin/git",
            "C:\\Git\\bin\\git.exe",
            "Git.exe",
            "GIT.EXE",
            "/usr/bin/GIT",
            "git.exe",
            "git.cmd",
            "git.bat",
            "C:\\Git\\cmd\\GIT.CMD",
            "git.",
            "git ",
            "git.exe.",
            "/usr/bin/git. ",
            "GIT...",
            "=git",
            "=/usr/bin/git",
        ] {
            assert!(is_git_program(program), "{program} must be gated as git");
        }
        for program in [
            "gitk",
            "digit",
            "/usr/bin/legit",
            "git-lfs",
            "sh",
            "env",
            "xargs",
            "/usr/bin/git/",
            "git.exe.bak",
            "=gitk",
            "A=git",
            "==git",
        ] {
            assert!(!is_git_program(program), "{program} is not git");
        }
    }

    /// The console runs the argv a caller hands it, so the routing is checked
    /// through the real entry. Each spelling names a real executable (a stub
    /// that exits 0), so the spawn succeeds and the only open question is the
    /// routing: the outcome must be a gated run carrying its verdict, or a
    /// refusal naming why. Any other error, or an ungated run, fails the test.
    #[cfg(unix)]
    #[test]
    fn a_case_variant_of_git_is_never_spawned_ungated() {
        use std::os::unix::fs::PermissionsExt;
        let repo = TempDir::new().unwrap();
        init_test_repo(repo.path());
        let bin = TempDir::new().unwrap();
        for name in [
            "GIT", "Git", "GIT.EXE", "git.cmd", "git.bat", "git.", "Git.Exe",
        ] {
            let stub = bin.path().join(name);
            std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            let program = stub.to_str().unwrap().to_string();
            let repo_str = repo.path().to_str().unwrap();
            let cursor = crate::ledger::latest_cursor(repo_str).unwrap_or(0);
            let result = run_terminal(repo_str, &[program, "status".into()], Some(5));
            // Whatever the gate decided, what it judged and the ledger recorded
            // is `git status`, never the caller's spelling of the program.
            for judged in judged_rows(repo_str, cursor) {
                assert_eq!(judged[0], "git", "{name}: the gate judged {judged:?}");
            }
            match result {
                Ok(run) => {
                    assert!(run.gated, "{name} ran ungated");
                    assert!(run.policy.is_some(), "{name} carries no verdict");
                    assert_eq!(
                        judged_rows(repo_str, cursor).len(),
                        1,
                        "{name}: one gate row for the run"
                    );
                }
                Err(err) => {
                    let message = err.message();
                    assert!(
                        message.contains("policy")
                            || message.contains("blocked")
                            || message.contains("refused")
                            || message.contains("MANVI"),
                        "{name}: an unexpected error, not a gate refusal: {message}"
                    );
                }
            }
        }
    }

    /// The argv of every gate row the ledger holds past `cursor`, with its action.
    #[cfg(unix)]
    fn judged_rows(repo: &str, cursor: i64) -> Vec<Vec<String>> {
        crate::ledger::tail(repo, cursor, 1_000)
            .expect("ledger tail")
            .into_iter()
            .filter_map(|row| row.argv_json)
            .map(|json| serde_json::from_str::<Vec<String>>(&json).expect("argv_json is an argv"))
            .collect()
    }

    #[test]
    fn the_gate_is_handed_git_for_every_spelling_of_git_and_nothing_else_is_rewritten() {
        for program in [
            "git",
            "GIT.EXE",
            "/usr/bin/GIT",
            "C:\\Git\\cmd\\git.cmd",
            "git.",
        ] {
            let args = [program, "merge", "topic"];
            assert_eq!(
                judged_argv(&args, is_git_program(program)),
                ["git", "merge", "topic"],
                "{program}"
            );
        }
        let args = ["gh", "pr", "merge"];
        assert_eq!(judged_argv(&args, is_git_program("gh")), args);
    }

    /// A console run of `GIT.EXE merge <attempt branch>` reaches the review
    /// gate and the ledger as the git merge it is, not as an unknown command
    /// that happens to be gated. The stub stands in for the executable, so a
    /// run that was not refused would spawn it and succeed.
    #[cfg(unix)]
    #[test]
    fn a_non_lowercase_git_merge_of_an_attempt_reaches_the_review_gate_and_the_ledger() {
        use std::os::unix::fs::PermissionsExt;
        let config_lock = crate::test_support::env::env_serial();
        let config = TempDir::new().unwrap();
        let _env = crate::test_support::env::bind_env(&config_lock)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let profile = TempDir::new().unwrap();
        let _profile =
            crate::workbench::review::use_test_profile(&profile.path().join("profile.sqlite"));
        let repo = crate::test_support::git_repo();
        std::fs::write(repo.path().join("a.txt"), "a").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "a.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "base"]);
        crate::test_support::git_in(
            repo.path(),
            &["switch", "-q", "-c", "gitpulse/fix-1234abcd"],
        );
        std::fs::write(repo.path().join("b.txt"), "b").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "b.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "agent"]);
        crate::test_support::git_in(repo.path(), &["switch", "-q", "main"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_str().unwrap();
        crate::tool_config::set_review_gate(
            Some(&crate::harness::review::common_dir(repo.path()).unwrap()),
            Some(true),
        )
        .unwrap();
        let bin = TempDir::new().unwrap();
        for name in ["GIT.EXE", "GIT"] {
            let stub = bin.path().join(name);
            std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            let cursor = crate::ledger::latest_cursor(repo_str).unwrap_or(0);
            let result = run_terminal(
                repo_str,
                &[
                    stub.to_str().unwrap().to_string(),
                    "merge".into(),
                    "gitpulse/fix-1234abcd".into(),
                ],
                Some(5),
            );
            let message = result.expect_err(&format!(
                "{name}: landing an attempt with no review must be refused by the review gate"
            ));
            assert!(
                message.message().contains("gitpulse/fix-1234abcd"),
                "{name}: {}",
                message.message()
            );
            let rows = crate::ledger::tail(repo_str, cursor, 1_000).unwrap();
            let row = rows
                .iter()
                .find(|row| row.action == "git.merge")
                .unwrap_or_else(|| panic!("{name}: no git.merge row in {rows:?}"));
            let argv: Vec<String> =
                serde_json::from_str(row.argv_json.as_deref().unwrap()).unwrap();
            assert_eq!(argv[..2], ["git", "merge"], "{name}");
        }
    }

    /// PTY-free tests for the post-EOF finalize logic: the exit payload must
    /// carry the real status when wait succeeds and degrade honestly to
    /// `exit_code: None` when reaping fails.
    /// The child stopped because its reader thread could not start is
    /// reported by the one normaliser, so a signal death is not recorded as
    /// portable-pty's invented exit code 1 — an agent failure — beside the
    /// signal that says GitPulse stopped it.
    #[test]
    fn a_reader_failure_reports_a_signal_death_without_an_exit_code() {
        let signalled = reader_failure_payload(
            "term-r1",
            Ok(ExitStatusLike {
                code: 1,
                signal: Some("Terminated".into()),
            }),
            &"no threads left",
        );
        assert_eq!(signalled.exit_code, None);
        assert_eq!(signalled.signal, "Terminated");
        assert_eq!(
            signalled.error.as_deref(),
            Some("PTY reader failed: no threads left")
        );
        assert!(signalled.reaped);
        let lost = reader_failure_payload("term-r1", Err(std::io::Error::other("gone")), &"x");
        assert_eq!((lost.exit_code, lost.reaped), (None, false));
        assert_eq!(lost.error.as_deref(), Some("PTY reader failed: x"));
    }

    #[test]
    fn finalize_propagates_clean_exit_code() {
        let mut emitted = Vec::new();
        finalize_pty_session(
            "term-t1",
            || {
                Ok(ExitStatusLike {
                    code: 0,
                    signal: None,
                })
            },
            |p| emitted.push(p),
        );
        assert_eq!(emitted.len(), 1, "exactly one exit event");
        assert_eq!(emitted[0].id, "term-t1");
        assert_eq!(emitted[0].exit_code, Some(0));
        assert_eq!(emitted[0].signal, "");
    }

    #[test]
    fn finalize_propagates_nonzero_exit_code() {
        let mut emitted = Vec::new();
        finalize_pty_session(
            "term-t2",
            || {
                Ok(ExitStatusLike {
                    code: 127,
                    signal: None,
                })
            },
            |p| emitted.push(p),
        );
        assert_eq!(emitted[0].exit_code, Some(127));
    }

    #[test]
    fn finalize_surfaces_signal_name_from_status() {
        let mut emitted = Vec::new();
        finalize_pty_session(
            "term-t3",
            || {
                Ok(ExitStatusLike {
                    code: 1,
                    signal: Some("Hangup".to_string()),
                })
            },
            |p| emitted.push(p),
        );
        // The 1 is portable-pty's stand-in, not a status the shell returned:
        // a run record must not show "exit 1" for a killed shell.
        assert_eq!(emitted[0].exit_code, None);
        assert_eq!(emitted[0].signal, "Hangup");
        assert!(
            emitted[0].reaped,
            "a signal death is still a confirmed exit"
        );
    }

    #[test]
    fn only_a_closed_terminal_ends_a_session_quietly() {
        use std::io::{Error, ErrorKind};
        #[cfg(unix)]
        assert!(is_end_of_terminal(&Error::from_raw_os_error(libc::EIO)));
        assert!(is_end_of_terminal(&Error::from(ErrorKind::BrokenPipe)));
        assert!(is_end_of_terminal(&Error::from(ErrorKind::UnexpectedEof)));
        #[cfg(unix)]
        for fault in [libc::EBADF, libc::EFAULT, libc::ENOMEM, libc::EINVAL] {
            assert!(
                !is_end_of_terminal(&Error::from_raw_os_error(fault)),
                "errno {fault} is a fault and must be reported, not treated as an ending"
            );
        }
        assert!(!is_end_of_terminal(&Error::other("reader fault")));
    }

    #[test]
    fn finalize_reports_unknown_exit_when_wait_fails() {
        let mut emitted = Vec::new();
        finalize_pty_session(
            "term-t4",
            || Err(std::io::Error::other("waitpid failed")),
            |p| emitted.push(p),
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(
            emitted[0].exit_code, None,
            "failed reap must not invent a status"
        );
        assert_eq!(emitted[0].signal, "");
        assert!(emitted[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("waitpid failed")));
    }

    /// The adapter must mirror the vendored portable-pty ExitStatus exactly:
    /// plain deaths expose `exit_code()`, signal deaths keep the fallback code
    /// plus the signal name (vendored lib.rs `From<std::process::ExitStatus>`).
    #[test]
    fn exit_status_like_adapter_matches_vendored_api() {
        let ok = portable_pty::ExitStatus::with_exit_code(42);
        let like = ExitStatusLike::from(&ok);
        assert_eq!(
            like,
            ExitStatusLike {
                code: 42,
                signal: None
            }
        );

        let killed = portable_pty::ExitStatus::with_signal("Terminated");
        let like = ExitStatusLike::from(&killed);
        assert_eq!(like.code, 1, "vendored fallback code for signals is 1");
        assert_eq!(like.signal.as_deref(), Some("Terminated"));
    }

    /// kill_session on an unknown id stays a silent no-op success — killing a
    /// session that already exited (and was removed by its reader thread) must
    /// not surface as an error to the frontend.
    #[test]
    fn kill_session_of_unknown_id_is_ok_noop() {
        let state = TerminalSessions::default();
        assert!(kill_session(&state, "term-missing", KillOrigin::Unspecified).is_ok());
    }

    #[test]
    fn pty_dimensions_are_clamped_at_both_boundaries() {
        let minimum = bounded_pty_size(0, 0);
        assert_eq!((minimum.rows, minimum.cols), (1, 1));

        let maximum = bounded_pty_size(u16::MAX, u16::MAX);
        assert_eq!((maximum.rows, maximum.cols), (MAX_PTY_ROWS, MAX_PTY_COLS));
    }

    #[test]
    fn pty_launch_payloads_are_bounded_without_restricting_user_scripts() {
        assert!(validate_pty_options(
            Some("sh"),
            Some(&["-c".into(), "printf hello\nprintf world".into()]),
            None
        )
        .is_ok());
        assert!(validate_pty_options(Some(""), None, None).is_err());
        assert!(validate_pty_options(Some("sh\0bad"), None, None).is_err());
        assert!(validate_pty_options(None, Some(&vec!["x".into(); 257]), None).is_err());
        assert!(validate_pty_options(None, Some(&["x".repeat(16385)]), None).is_err());
        assert!(validate_pty_options(None, Some(&vec!["x".repeat(16384); 9]), None).is_err());
        assert!(validate_pty_options(
            None,
            None,
            Some(&HashMap::from([("A=B".into(), "value".into())]))
        )
        .is_err());
        assert!(validate_pty_options(
            None,
            None,
            Some(&HashMap::from([("A".into(), "x".repeat(16385))]))
        )
        .is_err());
    }

    #[test]
    fn erase_input_counts_do_not_retain_the_typed_bytes() {
        assert!(describe_erase_input(b"").is_none());
        assert!(describe_erase_input(b"secret").is_none());
        assert!(describe_erase_input(b"\x1b").is_none());
        let pure = describe_erase_input(b"\x7f").expect("del");
        assert_eq!((pure.erase, pure.printable, pure.other), (1, 0, 0));
        let bs = describe_erase_input(b"\x08").expect("bs");
        assert_eq!((bs.erase, bs.printable, bs.other), (1, 0, 0));
        let mixed = describe_erase_input(b"\x7fsecret\x08\x1b").expect("mixed");
        assert_eq!((mixed.erase, mixed.printable, mixed.other), (2, 6, 1));
        let high = describe_erase_input(b"\x7f\x80\xc3").expect("high");
        assert_eq!((high.erase, high.printable, high.other), (1, 2, 0));
        let rendered = format!("{} {} {}", mixed.erase, mixed.printable, mixed.other);
        assert!(!rendered.contains("secret"));
    }

    #[test]
    fn oversized_pty_input_is_refused_before_session_lookup() {
        let state = TerminalSessions::default();
        let input = "x".repeat(MAX_PTY_INPUT_BYTES + 1);
        let err = write_to_session(&state, "term-missing", &input).unwrap_err();
        assert!(
            err.contains("input"),
            "oversized input must name the input bound"
        );
        assert!(
            err.contains("limit"),
            "oversized input must name the per-write limit"
        );
    }

    #[test]
    fn log_sites_do_not_interpolate_session_identifiers() {
        let src = include_str!("mod.rs");
        let payloads = log_macro_payloads(src);
        assert!(
            payloads
                .iter()
                .any(|payload| payload.contains("could not reap"))
                && payloads
                    .iter()
                    .any(|payload| payload.contains("send output to its view"))
                && payloads
                    .iter()
                    .any(|payload| payload.contains("could not signal")),
            "expected the PTY warn sites: {payloads:?}"
        );
        for payload in &payloads {
            for ident in ["session_id", "sid_for_thread", "sid_for_exit"] {
                assert!(
                    !payload.contains(ident),
                    "log payload interpolates {ident}: {payload}"
                );
            }
        }
    }

    #[test]
    fn oversized_input_assertion_does_not_dump_the_error_string() {
        let src = include_str!("mod.rs");
        let start = src
            .find("fn oversized_pty_input_is_refused_before_session_lookup")
            .expect("test exists");
        let rest = &src[start..];
        let end = rest.find("\n    fn ").unwrap_or(rest.len());
        let test = &rest[..end];
        assert!(
            !test.contains("{err}"),
            "dumping the error interpolates a session-id-tainted string into the panic log"
        );
    }

    fn log_macro_payloads(src: &str) -> Vec<&str> {
        const KINDS: [&str; 4] = ["log::error!", "log::warn!", "log::info!", "log::debug!"];
        let mut out = Vec::new();
        let mut from = 0;
        while from < src.len() {
            let next = KINDS
                .iter()
                .filter_map(|kind| src[from..].find(kind).map(|rel| (rel, kind.len())))
                .min_by_key(|(rel, _)| *rel);
            let Some((rel, kind_len)) = next else {
                break;
            };
            let open_search = from + rel + kind_len;
            let Some(open_rel) = src[open_search..].find('(') else {
                break;
            };
            let open = open_search + open_rel;
            let mut depth = 0i32;
            let mut end = open;
            for (offset, ch) in src[open..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = open + offset;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            out.push(&src[open..=end]);
            from = end.saturating_add(1);
        }
        out
    }

    #[test]
    fn pty_session_reservations_are_globally_bounded() {
        let engine = super::Engine::default();
        assert_eq!(engine.session_limit(), DEFAULT_PTY_SESSIONS);
        let reservations: Vec<_> = (0..DEFAULT_PTY_SESSIONS)
            .map(|_| reserve_session(&engine).expect("within cap"))
            .collect();
        let err = reserve_session(&engine).err().expect("cap must refuse");
        assert!(err.contains("limit"), "{err}");
        drop(reservations);
        assert!(
            reserve_session(&engine).is_ok(),
            "released slots must be reusable"
        );
    }

    /// The limit is the user's and applies to the next session: raised, the
    /// sessions past the old limit open; lowered below what is open, those
    /// keep running and nothing new opens until enough close. Clones share
    /// it, because the app hands clones to every lane. It never leaves
    /// `1..=MAX_PTY_SESSIONS`, whatever it is asked for.
    #[test]
    fn the_session_limit_is_the_users_and_applies_to_the_next_session() {
        let engine = super::Engine::default();
        let lane = engine.clone();
        engine.set_session_limit(DEFAULT_PTY_SESSIONS + 8);
        assert_eq!(lane.session_limit(), DEFAULT_PTY_SESSIONS + 8);
        let mut held: Vec<_> = (0..DEFAULT_PTY_SESSIONS + 8)
            .map(|_| reserve_session(&lane).expect("a raised limit refused"))
            .collect();
        let refused = reserve_session(&lane).err().expect("past the raised limit");
        assert!(
            refused.contains(&format!("({})", DEFAULT_PTY_SESSIONS + 8)),
            "{refused}"
        );
        assert!(refused.contains("Settings"), "{refused}");

        engine.set_session_limit(4);
        assert!(
            reserve_session(&lane).is_err(),
            "opened past a lowered limit"
        );
        held.truncate(4);
        assert!(reserve_session(&lane).is_err(), "4 open of 4 must refuse");
        held.truncate(3);
        held.push(reserve_session(&lane).expect("a closed session freed its place"));
        drop(held);

        let sessions = TerminalSessions::default();
        let sessions_lane = sessions.clone();
        for (asked, kept) in [
            (0, 1),
            (1, 1),
            (MAX_PTY_SESSIONS, MAX_PTY_SESSIONS),
            (usize::MAX, MAX_PTY_SESSIONS),
        ] {
            engine.set_session_limit(asked);
            assert_eq!(engine.session_limit(), kept, "{asked}");
            sessions.set_session_limit(asked);
            assert_eq!(sessions_lane.session_limit(), kept, "{asked}");
        }
        let all: Vec<_> = (0..MAX_PTY_SESSIONS)
            .map(|_| reserve_session(&engine).expect("within the ceiling"))
            .collect();
        assert!(reserve_session(&engine).is_err());
        drop(all);
    }

    // -- agent session attention ----------------------------------------------

    #[test]
    fn every_launcher_the_ui_offers_is_recognised_and_has_a_name_to_show() {
        // Derived from the list rather than repeating it: a launcher added to
        // AGENT_LAUNCHERS with no entry in the bridge's vocabulary would
        // otherwise produce banners for a CLI the hook path cannot name.
        for kind in AGENT_LAUNCHERS {
            assert_eq!(launcher_kind(kind), Some(kind));
            // The same name as an absolute path, which is what resolution
            // actually hands us on a GUI launch.
            assert_eq!(
                launcher_kind(&format!("/opt/homebrew/bin/{kind}")),
                Some(kind)
            );
            let label = agent_launcher(kind)
                .unwrap_or_else(|| panic!("{kind} has no display name in alerts::bridge::AGENTS"));
            assert!(!label.is_empty());
        }
        assert_eq!(agent_launcher("claude"), Some("Claude Code"));
    }

    #[test]
    fn a_shell_is_not_an_agent_however_its_path_is_spelled() {
        for program in [
            "/bin/zsh",
            "/bin/bash",
            "/usr/local/bin/fish",
            // The defect the stem match exists for: a user called claude.
            "/Users/claude/bin/zsh",
            "/Users/codex/.local/bin/bash",
            "/opt/grok-tools/bin/sh",
            "",
        ] {
            assert_eq!(agent_launcher(program), None, "{program}");
        }
    }

    #[test]
    fn a_watcher_turns_an_agent_bell_into_a_notice_and_a_shell_bell_into_a_flagged_one() {
        let agent_events = Arc::new(RecordedEvents::default());
        // Claude holds the foreground, as it does when it rings: a notice read
        // off an agent tab names the agent only then (spec 004 T-41).
        let mut agent = SessionWatcher::new(
            "term-1",
            "/opt/homebrew/bin/claude",
            std::path::Path::new("/w/x"),
            agent_events.clone(),
        )
        .with_foreground_probe(|| Some(Some("claude")));
        assert!(agent.is_agent);
        assert_eq!(agent.label, "Claude Code");
        assert_eq!(agent.place.as_deref(), Some("x"));

        let shell_events = Arc::new(RecordedEvents::default());
        let mut shell = SessionWatcher::new(
            "term-2",
            "/bin/zsh",
            std::path::Path::new("/w/x"),
            shell_events.clone(),
        );
        assert!(!shell.is_agent);
        assert_eq!(shell.label, "Terminal");

        // What is asserted is that a stream of hostile bytes neither panics
        // nor is retained, and that every notice goes to the session's own
        // events, named for it.
        for _ in 0..64 {
            agent.observe(b"\x1b]9;4;1;40\x07\x07\x1b]0;title\x07");
            shell.observe(&[0x1b, b']', b'9', b';']);
        }
        assert_eq!(agent.reported_drops, agent.scanner.dropped());
        let notices = agent_events.notices.lock().unwrap();
        assert!(!notices.is_empty(), "an agent's bell is a notice");
        assert!(notices
            .iter()
            .all(|n| n.key == "term-1" && n.is_agent && n.label == "Claude Code"));
        drop(notices);
        assert!(shell_events.notices.lock().unwrap().is_empty());
        agent.ended();
        assert_eq!(
            agent_events.notices.lock().unwrap().last().map(|n| n.event),
            Some(Some("session_ended"))
        );
    }

    #[test]
    fn watcher_records_osc7_osc133_osc7501_and_loopback_telemetry() {
        let events = Arc::new(RecordedEvents::default());
        let telemetry = new_shared_telemetry();
        let mut watcher = SessionWatcher::new(
            "term-7",
            "/bin/zsh",
            std::path::Path::new("/w/repo"),
            events.clone(),
        )
        .with_telemetry(telemetry.clone());

        watcher.observe(
            b"\x1b]7;file://localhost/w/repo/src\x07\x1b]133;C\x07  Local: http://localhost:5173/\r\n\x1b]7501;blocked;Approve migration?\x07\x1b]133;D;42\x07",
        );

        let snap = telemetry.0.lock().unwrap().clone();
        assert_eq!(snap.cwd.as_deref(), Some("/w/repo/src"));
        assert!(!snap.command_running);
        assert_eq!(snap.last_exit_code, Some(42));
        assert_eq!(
            snap.dev_server_url.as_deref(),
            Some("http://localhost:5173/")
        );
        assert_eq!(
            snap.herdr_status.as_ref().map(|s| s.state),
            Some(crate::alerts::scan::HerdrState::Blocked)
        );
        assert_eq!(
            snap.herdr_status.as_ref().and_then(|s| s.detail.as_deref()),
            Some("Approve migration?")
        );

        let notices = events.notices.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].channel, "osc7501");
        assert_eq!(notices[0].event, Some("agent_needs_input"));
        assert!(notices[0].is_agent);
        assert_eq!(notices[0].detail.as_deref(), Some("Approve migration?"));
    }

    /// Spec 004 [T-41]: an `OSC 7501` status names the tab's agent only when
    /// a local agent CLI holds the foreground. Before, a `claude` tab's
    /// notice said "Claude Code" whatever wrote the bytes (a shell that had
    /// `ssh`ed to another host included).
    #[test]
    fn osc7501_from_an_agent_tab_is_labelled_by_its_foreground_not_its_launcher() {
        let run = |probe: Option<Option<Option<&'static str>>>| {
            let events = Arc::new(RecordedEvents::default());
            let mut watcher = SessionWatcher::new(
                "term-41",
                "/usr/local/bin/claude",
                std::path::Path::new("/w/repo"),
                events.clone(),
            );
            if let Some(answer) = probe {
                watcher = watcher.with_foreground_probe(move || answer);
            }
            watcher.observe(b"\x1b]7501;blocked;Approve migration?\x07");
            let notices = events.notices.lock().unwrap().clone();
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert_eq!(notices[0].event, Some("agent_needs_input"));
            notices[0].label.clone()
        };
        // Nothing wired to read the foreground: nothing verifies the sender.
        assert_eq!(run(None), NOT_LOCAL_AGENT_LABEL);
        // The foreground could not be read without waiting.
        assert_eq!(run(Some(None)), NOT_LOCAL_AGENT_LABEL);
        // Something that is not an agent (`ssh`, a script) holds it.
        assert_eq!(run(Some(Some(None))), NOT_LOCAL_AGENT_LABEL);
        // A local agent CLI holds it: the launcher's name stands.
        assert_eq!(run(Some(Some(Some("claude")))), "Claude Code");
    }

    /// The probe the reader thread is wired with, against a real PTY: a
    /// program that is not an agent reads as such, a close under way and a
    /// lock held elsewhere read as "could not tell", and the held lock costs at
    /// most its budget, never a wait.
    #[cfg(unix)]
    #[test]
    fn the_foreground_probe_reads_a_real_pty_and_never_waits_on_a_held_lock() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut command = CommandBuilder::new("/bin/sleep");
        command.arg("30");
        let child: Mutex<Box<dyn Child + Send + Sync>> =
            Mutex::new(pair.slave.spawn_command(command).expect("spawn sleep"));
        let master: SharedMaster = Arc::new(Mutex::new(Some(pair.master)));
        let closing = AtomicUsize::new(0);

        assert_eq!(
            foreground_agent_now(&child, &master, &closing),
            Some(None),
            "sleep holds the foreground and is not an agent"
        );

        let held = child.lock().unwrap();
        let started = Instant::now();
        assert_eq!(foreground_agent_now(&child, &master, &closing), None);
        assert!(
            started.elapsed() < FOREGROUND_LOCK_BUDGET * 20,
            "waited {:?} on a held lock",
            started.elapsed()
        );
        drop(held);

        closing.store(1, Ordering::SeqCst);
        assert_eq!(foreground_agent_now(&child, &master, &closing), None);

        let mut child = child.into_inner().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn osc7501_labels_read_the_foreground_at_most_once_per_interval() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let events = Arc::new(RecordedEvents::default());
        let mut watcher = SessionWatcher::new(
            "term-41b",
            "/usr/local/bin/claude",
            std::path::Path::new("/w/repo"),
            events.clone(),
        )
        .with_foreground_probe(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Some(None)
        });
        let started = Instant::now();
        for i in 0..50 {
            watcher.observe(if i % 2 == 0 {
                b"\x1b]7501;blocked;A\x07".as_slice()
            } else {
                b"\x1b]7501;working;B\x07".as_slice()
            });
        }
        // One read per interval at most, however slow a loaded host makes the
        // loop: never one per status.
        let windows = 1 + started.elapsed().as_millis() / FOREGROUND_PROBE_MIN_INTERVAL.as_millis();
        let reads = calls.load(Ordering::SeqCst);
        assert!(reads >= 1, "the foreground was never read");
        assert!(
            reads as u128 <= windows && reads < 50,
            "a flood re-read the foreground: {reads} reads in {windows} intervals"
        );
        let notices = events.notices.lock().unwrap();
        assert_eq!(notices.len(), 50);
        assert!(notices.iter().all(|n| n.label == NOT_LOCAL_AGENT_LABEL));
    }

    /// Spec 004 [T-41] follow-up: every notice read off an agent tab's output
    /// speaks for that agent only while a local agent CLI holds the
    /// foreground. A bell or an OSC 9 notification is as easy to print over
    /// `ssh` as an OSC 7501 status; a shell tab's "Terminal" claims nothing.
    #[test]
    fn output_notices_from_an_agent_tab_name_the_agent_only_from_its_foreground() {
        let run = |program: &str, probe: Option<Option<Option<&'static str>>>| {
            let events = Arc::new(RecordedEvents::default());
            let mut watcher = SessionWatcher::new(
                "term-41c",
                program,
                std::path::Path::new("/w/repo"),
                events.clone(),
            );
            if let Some(answer) = probe {
                watcher = watcher.with_foreground_probe(move || answer);
            }
            watcher.observe(b"\x1b]9;Claude needs your permission\x07");
            let notices = events.notices.lock().unwrap().clone();
            assert_eq!(notices.len(), 1, "{program}: {notices:?}");
            notices[0].label.clone()
        };
        let claude = "/usr/local/bin/claude";
        assert_eq!(run(claude, None), NOT_LOCAL_AGENT_LABEL);
        assert_eq!(run(claude, Some(Some(None))), NOT_LOCAL_AGENT_LABEL);
        assert_eq!(run(claude, Some(Some(Some("claude")))), "Claude Code");
        assert_eq!(run("/bin/zsh", None), "Terminal");
    }

    /// The agy dialog read off the screen says Antigravity only while `agy`
    /// holds the foreground, and its resolution goes out under the same label.
    #[test]
    fn a_screen_read_agy_dialog_names_antigravity_only_from_its_foreground() {
        for (foreground, expected) in [
            (Some(Some("antigravity")), "Antigravity"),
            (Some(Some("claude")), NOT_LOCAL_AGENT_LABEL),
            (Some(None), NOT_LOCAL_AGENT_LABEL),
            (None, NOT_LOCAL_AGENT_LABEL),
        ] {
            let events = Arc::new(RecordedEvents::default());
            let telemetry = new_shared_telemetry();
            let mut watcher = SessionWatcher::new(
                "term-41d",
                "/usr/local/bin/agy",
                std::path::Path::new("/w/repo"),
                events.clone(),
            )
            .with_telemetry(telemetry.clone())
            .with_foreground_probe(move || foreground);
            watcher.observe(agy_dialog("git status").as_bytes());
            assert!(clear_agent_prompt(&mut telemetry.0.lock().unwrap()));
            watcher.observe(b"ran git status\r\n");
            watcher.observe(b"more output\r\n");
            let notices: Vec<_> = events
                .notices
                .lock()
                .unwrap()
                .iter()
                .filter(|n| n.channel == "screen")
                .cloned()
                .collect();
            let events_seen: Vec<_> = notices.iter().map(|n| n.event).collect();
            assert_eq!(
                events_seen,
                [Some("permission_prompt"), Some("prompt_submitted")],
                "{foreground:?}"
            );
            let expected_label = if expected == "Antigravity" {
                agent_launcher("agy").unwrap_or("Antigravity")
            } else {
                expected
            };
            assert!(
                notices.iter().all(|n| n.label == expected_label),
                "{foreground:?}: {notices:?}"
            );
        }
    }

    fn agy_dialog(command: &str) -> String {
        format!(
            "\x1b[37;1mRequesting permission for:\x1b[m\x1b[K\r\n\x1b[37m   {command}\x1b[m\r\n\r\n\
             \x1b[1mRun this command?\x1b[m\r\n\x1b[94m> 1. Yes, run command\x1b[m\r\n  4. No, cancel\r\n"
        )
    }

    fn telemetry_json_after(telemetry: &mut SessionTelemetry, output: &str) -> serde_json::Value {
        let mut scanner = crate::alerts::scan::Scanner::new();
        scanner.feed(output.as_bytes());
        apply_telemetry_events(telemetry, scanner.drain_telemetry());
        serde_json::to_value(&*telemetry).unwrap()
    }

    #[test]
    fn an_agy_permission_dialog_becomes_a_redacted_bounded_agent_prompt_once() {
        let mut telemetry = SessionTelemetry::default();
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let long = "x".repeat(2_000);
        let json = telemetry_json_after(
            &mut telemetry,
            &agy_dialog(&format!("aws s3 ls --key {secret} {long}")),
        );
        assert_eq!(json["agent_prompt"]["kind"], "permission", "{json}");
        let detail = json["agent_prompt"]["detail"].as_str().expect("detail");
        assert!(!detail.contains(secret), "{detail}");
        assert!(detail.chars().count() <= 400, "{}", detail.chars().count());
        assert!(json["agent_prompt"]["since_ms"].as_u64().unwrap() > 0);
        let seq = json["last_prompt_event_seq"].as_u64().unwrap();
        assert_eq!(seq, 1, "{json}");

        // The dialog repainted whole is the same prompt, not a second one.
        let again = telemetry_json_after(
            &mut telemetry,
            &agy_dialog(&format!("aws s3 ls --key {secret} {long}")),
        );
        assert_eq!(
            again["last_prompt_event_seq"],
            json["last_prompt_event_seq"]
        );
        assert_eq!(again["event_seq"], json["event_seq"]);
    }

    #[test]
    fn the_watcher_raises_a_screen_dialog_for_agy_and_shells_only_and_resolves_it_after_input() {
        for (program, raises) in [
            ("/usr/local/bin/agy", true),
            ("/bin/zsh", true),
            ("/usr/local/bin/claude", false),
            ("/usr/local/bin/codex", false),
        ] {
            let events = Arc::new(RecordedEvents::default());
            let telemetry = new_shared_telemetry();
            let mut watcher = SessionWatcher::new(
                "term-8",
                program,
                std::path::Path::new("/w/repo"),
                events.clone(),
            )
            .with_telemetry(telemetry.clone());
            let dialog = agy_dialog("git status");
            // Split across reads, as a PTY delivers it.
            for chunk in dialog.as_bytes().chunks(9) {
                watcher.observe(chunk);
            }
            let notices = events.notices.lock().unwrap().clone();
            if !raises {
                assert!(notices.is_empty(), "{program}: {notices:?}");
                continue;
            }
            assert_eq!(notices.len(), 1, "{program}: {notices:?}");
            assert_eq!(notices[0].event, Some("permission_prompt"));
            assert_eq!(notices[0].detail.as_deref(), Some("git status"));
            assert_eq!(notices[0].channel, "screen");
            assert!(notices[0].is_agent);
            assert_eq!(notices[0].origin, crate::alerts::Origin::Hook);

            // Repainted, still one. Answered (what the write path does), and the
            // next thing the agent draws resolves it, once.
            watcher.observe(dialog.as_bytes());
            assert_eq!(events.notices.lock().unwrap().len(), 1);
            assert!(clear_agent_prompt(&mut telemetry.0.lock().unwrap()));
            watcher.observe(b"ran git status\r\n");
            watcher.observe(b"more output\r\n");
            let notices = events.notices.lock().unwrap().clone();
            assert_eq!(notices.len(), 2, "{notices:?}");
            assert_eq!(notices[1].event, Some("prompt_submitted"));
        }
    }

    /// The incident's own PTY output (`term-1044-17`, an agy audit typed into a
    /// shell tab), trimmed after agy's first `git -C … log` dialog and redacted
    /// (email, host name, absolute paths). It holds agy's start-up screens,
    /// status line, footer and spinner, the `git -C … diff` dialog drawn five
    /// times, the answer, the `Running command` spinner, and the `log` dialog.
    const AGY_INCIDENT: &[u8] = include_bytes!("../alerts/fixtures/agy_permission_incident.ptylog");

    fn find_from(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
        haystack[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|at| from + at)
    }

    /// The incident's real bytes, in any split: the prompt stands from the
    /// first `diff` dialog, is answered, and stands again at the `log` dialog,
    /// with nothing raised by agy's status line, footer or spinner. The
    /// transcript records output only (agy reads keys raw, unechoed), so the
    /// answer is placed where the screen shows it given: after the last `diff`
    /// dialog was drawn with the highlight moved, at the first redraw of the
    /// input box that follows (`Plan mode`), before any later dialog.
    #[test]
    fn the_incidents_real_output_raises_diff_then_log_and_nothing_else_however_it_is_split() {
        let request: &[u8] = b"Requesting permission for:";
        let first_dialog = find_from(AGY_INCIDENT, 0, request).expect("a dialog");
        let log_dialog = find_from(AGY_INCIDENT, 0, b"git -C /work/repo log")
            .and_then(|log| {
                AGY_INCIDENT[..log]
                    .windows(request.len())
                    .rposition(|w| w == request)
            })
            .expect("the log dialog");
        let last_diff_dialog = AGY_INCIDENT[..log_dialog]
            .windows(request.len())
            .rposition(|w| w == request)
            .expect("a diff dialog before the log one");
        let answered_at = find_from(AGY_INCIDENT, last_diff_dialog, b"Plan mode")
            .expect("the redraw after the answer");
        assert!(first_dialog < last_diff_dialog && answered_at < log_dialog);

        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut random_split = || -> Vec<usize> {
            let mut cuts = Vec::new();
            let mut at = 0;
            while at < AGY_INCIDENT.len() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                at += 1 + (seed % 700) as usize;
                cuts.push(at.min(AGY_INCIDENT.len()));
            }
            cuts
        };
        let mut splits: Vec<(String, Vec<usize>)> = [1usize, 3, 64, 4096, AGY_INCIDENT.len()]
            .into_iter()
            .map(|size| {
                let cuts = (1..=AGY_INCIDENT.len().div_ceil(size))
                    .map(|n| (n * size).min(AGY_INCIDENT.len()))
                    .collect();
                (format!("chunks of {size}"), cuts)
            })
            .collect();
        for n in 0..4 {
            splits.push((format!("random split {n}"), random_split()));
        }

        for (name, cuts) in splits {
            let events = Arc::new(RecordedEvents::default());
            let telemetry = new_shared_telemetry();
            let mut watcher = SessionWatcher::new(
                "term-1044-17",
                "/bin/zsh",
                std::path::Path::new("/work/repo"),
                events.clone(),
            )
            .with_telemetry(telemetry.clone());
            let prompt_events = || -> Vec<(&'static str, Option<String>)> {
                events
                    .notices
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|n| n.channel == "screen")
                    .map(|n| (n.event.unwrap_or("?"), n.detail.clone()))
                    .collect()
            };
            let mut fed = 0;
            let mut answered = false;
            for cut in cuts {
                // The person answers at the point the screen shows it: the
                // write path clears the prompt, as `engine_write_pty_bytes` does.
                if !answered && cut > answered_at {
                    if fed < answered_at {
                        watcher.observe(&AGY_INCIDENT[fed..answered_at]);
                        fed = answered_at;
                    }
                    assert!(
                        telemetry.0.lock().unwrap().agent_prompt.is_some(),
                        "{name}: no prompt standing when the person answered: {:?}",
                        prompt_events()
                    );
                    assert!(clear_agent_prompt(&mut telemetry.0.lock().unwrap()));
                    answered = true;
                }
                if fed < first_dialog && cut > first_dialog {
                    watcher.observe(&AGY_INCIDENT[fed..first_dialog]);
                    fed = first_dialog;
                    assert!(
                        prompt_events().is_empty(),
                        "{name}: agy's start-up, status line or spinner raised a prompt: {:?}",
                        prompt_events()
                    );
                }
                watcher.observe(&AGY_INCIDENT[fed..cut]);
                fed = cut;
            }

            let seen = prompt_events();
            let kinds: Vec<&str> = seen.iter().map(|(event, _)| *event).collect();
            assert_eq!(
                kinds,
                ["permission_prompt", "prompt_submitted", "permission_prompt"],
                "{name}: {seen:?}"
            );
            let diff = seen[0].1.as_deref().unwrap_or_default();
            let log = seen[2].1.as_deref().unwrap_or_default();
            assert!(
                diff.starts_with("git -C /work/repo diff"),
                "{name}: {diff:?}"
            );
            assert!(log.starts_with("git -C /work/repo log"), "{name}: {log:?}");
            let state = telemetry.0.lock().unwrap();
            let standing = state.agent_prompt.as_ref().expect("the log dialog stands");
            assert_eq!(standing.kind, "permission", "{name}");
            assert_eq!(standing.detail.as_deref(), Some(log), "{name}");
        }
    }

    #[test]
    fn hosted_telemetry_without_the_prompt_fields_still_deserializes() {
        let old = r#"{"cwd":null,"last_exit_code":null,"command_running":false,"command_seq":3,
            "herdr_status":null,"dev_server_url":null,"ended":false}"#;
        let telemetry: SessionTelemetry = serde_json::from_str(old).expect("old payload");
        let json = serde_json::to_value(&telemetry).unwrap();
        assert!(json["agent_prompt"].is_null(), "{json}");
        assert_eq!(json["last_prompt_event_seq"], 0);
    }

    /// A reloaded page left its runner sessions held by views nobody has, so
    /// they could not be opened again.
    #[cfg(unix)]
    #[test]
    fn a_page_reload_lets_go_of_runner_sessions_too() {
        struct Remote(std::sync::mpsc::Sender<()>);
        impl RemoteTerminalHandle for Remote {
            fn write(&self, _: &[u8]) -> Result<(), String> {
                Ok(())
            }
            fn resize(&self, _: u16, _: u16) -> Result<(), String> {
                Ok(())
            }
            fn ack(&self, _: usize) -> Result<(), String> {
                Ok(())
            }
            fn detach(&self) -> Result<bool, String> {
                self.0.send(()).map_err(|e| e.to_string())?;
                Ok(true)
            }
        }
        let state = TerminalSessions::default();
        let (tell, detached) = std::sync::mpsc::channel();
        for id in ["term-remote-1", "term-remote-2"] {
            state.register_remote_session(id.into(), Arc::new(Remote(tell.clone())));
        }
        assert_eq!(detach_all(&state), 2);
        for _ in 0..2 {
            detached.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert!(state.remote_session("term-remote-1").is_none());
        assert_eq!(detach_all(&state), 0, "each is let go of once");
    }

    /// Every event an engine session reports, kept for a test to read.
    #[derive(Default)]
    struct RecordedEvents {
        notices: Mutex<Vec<crate::alerts::Notice>>,
        losses: Mutex<Vec<TerminalLossPayload>>,
        exits: Mutex<Vec<SessionEnded>>,
    }

    impl SessionEvents for RecordedEvents {
        fn loss(&self, payload: TerminalLossPayload) {
            self.losses.lock().unwrap().push(payload);
        }
        fn notice(&self, notice: crate::alerts::Notice) {
            self.notices.lock().unwrap().push(notice);
        }
        fn scan_drops(&self, _: u64) {}
        fn exit(&self, ended: SessionEnded) {
            self.exits.lock().unwrap().push(ended);
        }
    }

    #[test]
    fn a_session_tells_its_own_hooks_which_session_and_socket_to_use() {
        // The values are set on the command after the IPC caller's `env` map,
        // so a caller cannot redirect an agent's hooks somewhere else.
        let dir = tempfile::tempdir().unwrap();
        let caller = HashMap::from([
            (
                crate::alerts::bridge::SESSION_ENV.to_string(),
                "term-999".to_string(),
            ),
            (
                crate::alerts::bridge::SOCKET_ENV.to_string(),
                "/tmp/attacker.sock".to_string(),
            ),
        ]);
        let PtyCommand { mut cmd, .. } = build_pty_command(
            "claude",
            false,
            None,
            Some(&caller),
            dir.path(),
            &gui_launch_env(dir.path()),
        );
        // What `spawn_session_inner` does after building the command.
        cmd.env(crate::alerts::bridge::SESSION_ENV, "term-7-1a");
        match crate::alerts::bridge::socket_path() {
            Some(path) => cmd.env(crate::alerts::bridge::SOCKET_ENV, path),
            None => cmd.env_remove(crate::alerts::bridge::SOCKET_ENV),
        }
        assert_eq!(
            env_of(&cmd, crate::alerts::bridge::SESSION_ENV).as_deref(),
            Some("term-7-1a")
        );
        let socket = env_of(&cmd, crate::alerts::bridge::SOCKET_ENV);
        assert_ne!(socket.as_deref(), Some("/tmp/attacker.sock"));
        assert!(
            socket.is_none_or(|s| s.ends_with(crate::alerts::bridge::SOCKET_NAME)),
            "the socket variable pointed somewhere that is not this app's socket"
        );
    }

    // -- interactive PTY environment (GUI-launch repairs) ---------------------

    /// A Finder/Dock-style launch: launchd's minimal PATH, no TERM, no locale.
    fn gui_launch_env(home: &std::path::Path) -> PtyEnv {
        PtyEnv {
            vars: HashMap::from([
                (
                    "PATH".to_string(),
                    "/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
                ),
                ("HOME".to_string(), home.to_string_lossy().into_owned()),
            ]),
            inject_locale: true,
            helper_bin_dir: None,
        }
    }

    fn env_of(cmd: &CommandBuilder, key: &str) -> Option<String> {
        cmd.get_env(key).map(|v| v.to_string_lossy().into_owned())
    }

    fn argv_of(cmd: &CommandBuilder) -> Vec<String> {
        cmd.get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    // -- WAYLODE_AGENT_HOME ---------------------------------------------------

    #[test]
    fn an_agent_program_gets_the_configured_home() {
        let home = tempfile::tempdir().unwrap();
        let want = home.path().to_str().unwrap().to_owned();
        for program in ["agy", "/opt/bin/agy", "claude", "manvi", "codex", "grok"] {
            assert_eq!(
                agent_home_for_launch(
                    Some(program),
                    &HashMap::new(),
                    Some(home.path().as_os_str())
                ),
                Ok(Some(want.clone())),
                "{program}"
            );
        }
    }

    #[test]
    fn a_shell_or_an_unset_setting_keeps_the_inherited_home() {
        let home = tempfile::tempdir().unwrap();
        for program in [
            None,
            Some("/bin/zsh"),
            Some("bash"),
            Some("/Users/claude/bin/zsh"),
        ] {
            assert_eq!(
                agent_home_for_launch(program, &HashMap::new(), Some(home.path().as_os_str())),
                Ok(None),
                "{program:?}"
            );
        }
        assert_eq!(
            agent_home_for_launch(Some("agy"), &HashMap::new(), None),
            Ok(None)
        );
        assert_eq!(
            agent_home_for_launch(Some("agy"), &HashMap::new(), Some(std::ffi::OsStr::new(""))),
            Ok(None)
        );
    }

    #[test]
    fn a_caller_home_wins_and_only_an_exact_home_key_counts_off_windows() {
        let home = tempfile::tempdir().unwrap();
        let want = Some(home.path().to_str().unwrap().to_owned());
        let caller = HashMap::from([("HOME".to_string(), "/caller/home".to_string())]);
        assert_eq!(
            agent_home_for_launch(Some("agy"), &caller, Some(home.path().as_os_str())),
            Ok(None)
        );
        // `home` is a different variable where names are case-sensitive: it
        // sets no HOME, so it must not cancel the configured one.
        let lower = HashMap::from([("home".to_string(), "/caller/home".to_string())]);
        assert_eq!(
            agent_home_for_launch(Some("agy"), &lower, Some(home.path().as_os_str())),
            if cfg!(windows) { Ok(None) } else { Ok(want) }
        );
    }

    /// Falling back to the redirected home is what raised the keychain dialog,
    /// so a setting that cannot be honoured is an error instead.
    #[test]
    fn a_configured_home_that_is_not_an_existing_absolute_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let missing = dir.path().join("missing");
        for bad in [
            std::path::Path::new("relative/home"),
            missing.as_path(),
            file.as_path(),
        ] {
            let refusal =
                agent_home_for_launch(Some("agy"), &HashMap::new(), Some(bad.as_os_str()))
                    .unwrap_err();
            assert!(refusal.contains(AGENT_HOME_ENV), "{refusal}");
        }
    }

    /// The defect the user saw first: `clear` reporting "TERM environment
    /// variable not set". `CommandBuilder` copies the parent environment
    /// verbatim and never sets TERM, and a GUI-launched app has none — so the
    /// shell believed it had no terminal at all while xterm.js sat there
    /// implementing a full one.
    #[test]
    fn gui_launched_session_declares_the_terminal_it_actually_has() {
        let home = tempfile::tempdir().unwrap();
        let cmd = build_pty_command(
            "/bin/zsh",
            true,
            None,
            None,
            home.path(),
            &gui_launch_env(home.path()),
        )
        .cmd;
        assert_eq!(env_of(&cmd, "TERM").as_deref(), Some("xterm-256color"));
        assert_eq!(env_of(&cmd, "COLORTERM").as_deref(), Some("truecolor"));
        assert_eq!(env_of(&cmd, "LANG").as_deref(), Some("en_US.UTF-8"));
    }

    /// An inherited value is better information than a default: a build
    /// started from a real terminal already has the truth. "Wins" here means
    /// *nothing is added* — the child then inherits it untouched. Asserted
    /// against the explicitly-set set rather than the effective environment,
    /// because `CommandBuilder`'s base is the real process and only the
    /// overlay is this function's decision to make.
    #[test]
    fn an_inherited_terminal_env_is_left_untouched() {
        let home = tempfile::tempdir().unwrap();
        let mut inherited = gui_launch_env(home.path());
        inherited
            .vars
            .insert("TERM".to_string(), "screen-256color".to_string());
        inherited
            .vars
            .insert("LANG".to_string(), "de_DE.UTF-8".to_string());
        let cmd = build_pty_command("/bin/zsh", true, None, None, home.path(), &inherited).cmd;
        let overlay: HashMap<&str, &str> = cmd.iter_extra_env_as_str().collect();
        assert!(!overlay.contains_key("TERM"), "overlay: {overlay:?}");
        assert!(!overlay.contains_key("LANG"), "overlay: {overlay:?}");
        // COLORTERM was genuinely absent, so it is still repaired.
        assert_eq!(overlay.get("COLORTERM"), Some(&"truecolor"));
    }

    /// An IPC caller that names a value meant it, including a value that
    /// contradicts the default.
    #[test]
    fn a_caller_supplied_value_overrides_the_default() {
        let home = tempfile::tempdir().unwrap();
        let caller = HashMap::from([("TERM".to_string(), "dumb".to_string())]);
        let cmd = build_pty_command(
            "/bin/zsh",
            true,
            None,
            Some(&caller),
            home.path(),
            &gui_launch_env(home.path()),
        )
        .cmd;
        assert_eq!(env_of(&cmd, "TERM").as_deref(), Some("dumb"));
    }

    /// An empty inherited value is not a value: `TERM=` leaves the child just
    /// as terminal-less as no TERM at all.
    #[test]
    fn blank_inherited_terminal_env_is_treated_as_unset() {
        let vars = HashMap::from([("TERM".to_string(), "  ".to_string())]);
        let injected = missing_terminal_env(|n| vars.get(n).cloned(), false);
        assert!(injected.contains(&("TERM", "xterm-256color")));
    }

    /// A locale is repaired only where the repair is safe. On Linux an
    /// ungenerated `en_US.UTF-8` makes every child warn — worse than the C
    /// locale it replaced — so only macOS, whose GUI launches genuinely have
    /// no locale and which always ships that one, gets it.
    #[test]
    fn locale_is_injected_only_where_it_is_guaranteed_to_exist() {
        let empty: HashMap<String, String> = HashMap::new();
        let names = |inject| {
            missing_terminal_env(|n| empty.get(n).cloned(), inject)
                .into_iter()
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert!(names(true).contains(&"LANG"));
        assert!(!names(false).contains(&"LANG"));
    }

    /// Any locale variable already in force means the child has one; adding
    /// LANG beside an inherited LC_ALL would silently change its meaning.
    #[test]
    fn any_inherited_locale_variable_suppresses_the_floor() {
        for name in ["LANG", "LC_ALL", "LC_CTYPE"] {
            let vars = HashMap::from([(name.to_string(), "de_DE.UTF-8".to_string())]);
            let injected = missing_terminal_env(|n| vars.get(n).cloned(), true);
            assert!(
                !injected.iter().any(|(k, _)| *k == "LANG"),
                "{name} already sets the locale"
            );
        }
    }

    /// The second defect: the shell started non-login, so zsh never read
    /// `~/.zprofile` — where `brew shellenv` and the user's PATH exports live
    /// — and `~/.zshrc` then died on its first call to an installed tool.
    // `login_flag` returns None on Windows by design, so this asserts Unix
    // behaviour — the same gate `login_flag_covers_known_shells_only` carries.
    #[cfg(unix)]
    #[test]
    fn the_user_shell_starts_as_a_login_shell() {
        let home = tempfile::tempdir().unwrap();
        let cmd = build_pty_command(
            "/bin/zsh",
            true,
            None,
            None,
            home.path(),
            &gui_launch_env(home.path()),
        )
        .cmd;
        assert_eq!(
            argv_of(&cmd),
            vec!["/bin/zsh".to_string(), "-l".to_string()]
        );
    }

    /// An agent CLI is not a shell: `claude -l` would fail to start.
    #[test]
    fn an_agent_cli_never_receives_the_login_flag() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cmd = build_pty_command(
            "claude",
            false,
            Some(&["--resume".to_string()]),
            None,
            home.path(),
            &gui_launch_env(home.path()),
        );
        assert!(
            !argv_of(&cmd.cmd).contains(&"-l".to_string()),
            "argv: {:?}",
            argv_of(&cmd.cmd)
        );
        assert_eq!(
            argv_of(&cmd.cmd).last().map(String::as_str),
            Some("--resume")
        );
    }

    /// The third defect: agent launchers were bare names resolved against the
    /// app's own PATH, which under a GUI launch omits every directory a CLI is
    /// installed into. GitPulse already owns this repair for every other
    /// subsystem; the terminal simply was not using it.
    #[cfg(unix)]
    #[test]
    fn an_agent_cli_outside_the_gui_path_still_resolves_and_the_child_can_find_it() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        std::fs::write(&codex, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();

        let built = build_pty_command(
            "codex",
            false,
            None,
            None,
            home.path(),
            &gui_launch_env(home.path()),
        );
        // Resolved for this process...
        assert_eq!(built.resolved, codex.to_string_lossy());
        assert_eq!(
            argv_of(&built.cmd).first().map(String::as_str),
            Some(&*built.resolved)
        );
        // ...and reachable by the child's own nested lookups.
        let child_path = env_of(&built.cmd, "PATH").expect("child PATH is set");
        assert!(
            std::env::split_paths(&child_path).any(|p| p == bin),
            "child PATH {child_path} must contain {}",
            bin.display()
        );
        // The inherited entries are still there, ahead of the fallbacks.
        assert!(std::env::split_paths(&child_path).any(|p| p == std::path::Path::new("/usr/bin")));
    }

    /// The same, for a directory only the user's login shell knows.
    #[cfg(unix)]
    #[test]
    fn an_agent_cli_on_the_login_shell_path_resolves_and_the_child_can_find_it() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("corp/tools");
        std::fs::create_dir_all(&bin).unwrap();
        // A name no host can have: the real directories come first or after.
        let agent = bin.join("waylode-login-path-agent");
        std::fs::write(&agent, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let build = || {
            build_pty_command(
                "waylode-login-path-agent",
                false,
                None,
                None,
                home.path(),
                &gui_launch_env(home.path()),
            )
        };
        assert_eq!(build().resolved, "waylode-login-path-agent");

        let built =
            crate::engine::process::with_login_shell_path_for_test(vec![bin.clone()], build);
        assert_eq!(built.resolved, agent.to_string_lossy());
        let child_path = env_of(&built.cmd, "PATH").expect("child PATH is set");
        assert!(std::env::split_paths(&child_path).any(|p| p == bin));
    }

    /// A name that resolves nowhere passes through unchanged, so the spawn
    /// failure keeps naming the tool the user asked for rather than a path
    /// nothing was ever installed at.
    #[test]
    fn an_unresolvable_program_is_not_given_an_invented_location() {
        let home = tempfile::tempdir().unwrap();
        let built = build_pty_command(
            "definitely-not-installed-xyzzy",
            false,
            None,
            None,
            home.path(),
            &gui_launch_env(home.path()),
        );
        assert_eq!(built.resolved, "definitely-not-installed-xyzzy");
        let refusal = built.refusal.expect("there is nothing to start");
        assert!(
            refusal.starts_with("definitely-not-installed-xyzzy is not installed"),
            "{refusal}"
        );
        assert!(std::path::Path::new(&built.program).is_absolute());
    }

    /// The flag is applied from a closed set: an unrecognised `$SHELL` handed
    /// an unknown flag would not start at all, and a terminal that will not
    /// open is worse than one with a short PATH.
    #[cfg(unix)]
    #[test]
    fn login_flag_covers_known_shells_only() {
        for shell in ["/bin/zsh", "/bin/bash", "/opt/homebrew/bin/fish", "sh"] {
            assert_eq!(login_flag(shell), Some("-l"), "{shell}");
        }
        for other in ["/usr/local/bin/nu", "/usr/bin/python3", "", "/"] {
            assert_eq!(login_flag(other), None, "{other}");
        }
    }

    #[test]
    fn every_pty_session_runs_in_the_repository() {
        let home = tempfile::tempdir().unwrap();
        let cmd = build_pty_command(
            "/bin/zsh",
            true,
            None,
            None,
            home.path(),
            &gui_launch_env(home.path()),
        )
        .cmd;
        assert_eq!(
            cmd.get_cwd().map(std::path::PathBuf::from),
            Some(home.path().to_path_buf())
        );
    }

    /// Regression: with the Contained posture a bash default shell lost the
    /// sandbox wrapper's arguments, because integration rewrote the wrapped
    /// command. It must rewrite the shell's own argv, before wrapping.
    #[cfg(unix)]
    #[test]
    fn os_sandbox_applies_bash_integration_to_the_inner_shell_not_the_wrapper() {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let pty_env = gui_launch_env(home.path());
        let mut inner = os_sandbox_inner_command(
            "/bin/bash",
            true,
            None,
            None,
            home.path(),
            &pty_env,
            Some(state.path()),
        );
        let inner_args: Vec<String> = inner
            .get_argv()
            .iter()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let rc = inner
            .get_env(shell_integration::BASH_INTEGRATION_PATH_ENV)
            .and_then(|v| v.to_str())
            .expect("bash integration path set")
            .to_owned();
        assert!(std::path::Path::new(&rc).starts_with(state.path()), "{rc}");
        assert_eq!(inner_args, ["--rcfile", rc.as_str(), "-i"]);

        // The wrapper keeps every argument of its own and gains the env.
        let wrapper_args: Vec<String> = ["--unshare-pid", "--", "/bin/bash"]
            .into_iter()
            .map(str::to_owned)
            .chain(inner_args)
            .collect();
        let mut wrapped = build_pty_command(
            "/usr/bin/bwrap",
            false,
            Some(&wrapper_args),
            None,
            home.path(),
            &pty_env,
        )
        .cmd;
        // A key integration cleared on the inner shell is cleared on the wrapper.
        inner.env_remove(shell_integration::USER_ZDOTDIR_ENV);
        wrapped.env(shell_integration::USER_ZDOTDIR_ENV, "/stale");
        forward_shell_integration_env(&inner, &mut wrapped);
        let argv: Vec<String> = wrapped
            .get_argv()
            .iter()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            [
                "--unshare-pid",
                "--",
                "/bin/bash",
                "--rcfile",
                rc.as_str(),
                "-i"
            ]
        );
        let get = |key: &str| wrapped.get_env(key).and_then(|v| v.to_str());
        assert_eq!(
            get(shell_integration::BASH_INTEGRATION_PATH_ENV),
            Some(rc.as_str())
        );
        assert_eq!(
            get(shell_integration::LEGACY_BASH_INTEGRATION_PATH_ENV),
            Some(rc.as_str())
        );
        assert_eq!(get(shell_integration::USER_ZDOTDIR_ENV), None);
    }

    /// Integration stays off for an agent CLI or a shell given explicit
    /// arguments, and the login flag survives when no integration dir resolves.
    #[cfg(unix)]
    #[test]
    fn os_sandbox_inner_command_leaves_non_default_launches_alone() {
        let home = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let pty_env = gui_launch_env(home.path());
        let tail = |cmd: &CommandBuilder| -> Vec<String> {
            cmd.get_argv()
                .iter()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let custom = vec!["-c".to_owned(), "true".to_owned()];
        let with_args = os_sandbox_inner_command(
            "/bin/bash",
            true,
            Some(&custom),
            None,
            home.path(),
            &pty_env,
            Some(state.path()),
        );
        assert_eq!(tail(&with_args), ["-l", "-c", "true"]);
        let agent = os_sandbox_inner_command(
            "/bin/bash",
            false,
            None,
            None,
            home.path(),
            &pty_env,
            Some(state.path()),
        );
        assert!(tail(&agent).is_empty());
        let no_dir =
            os_sandbox_inner_command("/bin/bash", true, None, None, home.path(), &pty_env, None);
        assert_eq!(tail(&no_dir), ["-l"]);
    }

    /// Regression: the default macOS state directory is a protected path, so a
    /// contained bash pointed at an rcfile there would start with no startup
    /// files. It keeps its login flag and gets no integration instead.
    #[cfg(unix)]
    #[test]
    fn os_sandbox_keeps_a_login_bash_when_it_may_not_read_the_integration_dir() {
        let home = tempfile::tempdir().unwrap();
        let pty_env = gui_launch_env(home.path());
        let mut spec = allowlist_spawn_spec(
            crate::isolation::policy::SandboxOwner::WaylodeSeatbelt,
            home.path(),
        );
        spec.deny_read = crate::isolation::policy::expand_protected_home_paths(home.path())
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();

        // Not created yet, as on a first launch.
        let state = home.path().join("Library/Application Support/Waylode");
        assert_eq!(
            sandbox_readable_integration_dir(Some(state.clone()), &spec),
            None
        );
        std::fs::create_dir_all(&state).unwrap();
        let link = home.path().join("state-link");
        std::os::unix::fs::symlink(&state, &link).unwrap();
        for denied in [state.clone(), state.join("state"), link] {
            let dir = sandbox_readable_integration_dir(Some(denied.clone()), &spec);
            assert_eq!(dir, None, "{}", denied.display());
            let inner = os_sandbox_inner_command(
                "/bin/bash",
                true,
                None,
                None,
                home.path(),
                &pty_env,
                dir.as_deref(),
            );
            assert_eq!(inner.get_argv()[1..], ["-l"]);
            assert!(inner
                .get_env(shell_integration::BASH_INTEGRATION_PATH_ENV)
                .is_none());
        }

        // A sibling that only shares a name prefix, and the Linux default, stay readable.
        for readable in [
            home.path()
                .join("Library/Application Support/Waylode-other"),
            home.path().join(".local/state/waylode"),
        ] {
            assert_eq!(
                sandbox_readable_integration_dir(Some(readable.clone()), &spec),
                Some(readable)
            );
        }
    }

    #[test]
    fn default_shell_is_non_empty() {
        let shell = default_shell();
        assert!(!shell.trim().is_empty());
    }

    /// Characterization (host-load governor, Part 0), recorded on the code as
    /// it stood: a terminal launch is admitted on the session count alone.
    /// `reserve_session` takes no host-load input, so a launch is admitted at
    /// memory-pressure level 4 exactly as at level 1. Admission under load is
    /// card 1b's change; this pins the starting point it changes.
    #[test]
    fn characterization_a_launch_is_admitted_on_the_session_count_alone() {
        let engine = super::Engine::default();
        let limit = engine.session_limit();
        let held: Vec<_> = (0..limit)
            .map(|_| reserve_session(&engine).expect("admitted under the limit"))
            .collect();
        assert!(
            reserve_session(&engine).is_err(),
            "the count is the only gate"
        );
        drop(held);
        assert!(reserve_session(&engine).is_ok());
    }

    /// Characterization (host-load governor, Part 0): a `claude` started in a
    /// GitPulse terminal is invisible to the registry-based session count
    /// unless Claude Code wrote a registry entry where GitPulse looks — and an
    /// entry under another `CLAUDE_CONFIG_DIR` is not where it looks.
    #[cfg(unix)]
    #[test]
    fn characterization_a_terminal_claude_with_no_registry_entry_goes_uncounted() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_test_repo(&repo);
        let bin = tempfile::tempdir().unwrap();
        let claude = bin.path().join("claude");
        // A shell behind the name, not `sleep`: the coreutils on the newer
        // Ubuntu runner image are one multi-call binary that refuses a name it
        // does not know ("Security violation: Requested utility `claude` does
        // not match executable name"), so the stand-in exited at once and the
        // scan below found nobody (seven of nine parallel runs on main). The
        // `:` after the sleep keeps the shell from exec-ing it away.
        std::os::unix::fs::symlink("/bin/sh", &claude).unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let (sink, output) = recording();
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some(claude.to_string_lossy().into_owned()),
            Some(vec!["-c".into(), "sleep 30; :".into()]),
            None,
            sink,
            None,
        )
        .unwrap();
        // The stand-in's pid, for the failure message only: read without the
        // helper's `expect`, since a session that already ended is one of the
        // answers the message exists to give.
        let child = state
            .test_engine
            .lock_sessions()
            .get(spawned.id.as_str())
            .map(|s| s.child.clone());
        let leader = match child {
            Some(child) => {
                let pid = child.lock().unwrap().process_id();
                pid.and_then(|pid| i32::try_from(pid).ok())
            }
            None => None,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut running = Vec::new();
        while running.is_empty() && std::time::Instant::now() < deadline {
            running = foreground::working_in(&repo).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        // Read before the kill below. In the parallel suite on Linux the scan
        // found nothing in most runs (seven of nine on main) and the message
        // said only that; this says what the stand-in was doing instead.
        let missed = if running.is_empty() {
            let printed = output.lock().unwrap().concat();
            let printed = String::from_utf8_lossy(&printed).into_owned();
            match leader {
                Some(pid) => format!(
                    "pid {pid}: alive {}, ps state {:?}, working directory {:?}, wanted under {repo:?}; it printed {printed:?}",
                    alive(pid),
                    process_state(pid),
                    crate::sysload::procscan::cwd_of(pid),
                ),
                None => format!("its session had already ended; it printed {printed:?}"),
            }
        } else {
            String::new()
        };
        let registry = tempfile::tempdir().unwrap();
        let seen = crate::insights::live_sessions::observe_with(
            Some(registry.path()),
            &crate::workbench::process_birth::running_since,
        );
        let facet =
            crate::insights::live_sessions::attribute(&seen, &[repo.to_string_lossy().into()]);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        assert!(
            !running.is_empty(),
            "the terminal claude never started ({missed})"
        );
        assert_eq!(facet.sessions, 0, "{facet:?}");
    }

    /// The fix for the characterization above. A `claude` started in a
    /// GitPulse terminal, with no registry entry anywhere, is counted — by its
    /// executable — and counted as launched, through the session id the PTY
    /// seam gave it.
    ///
    /// The binary sits at `claude/versions/2.1.0` and is started through a
    /// symlink named `claude`. The sessions scan resolves a version-named
    /// executable and only then reads its arguments, so the resolved path is
    /// what classifies it. A symlink whose target is not itself an agent is
    /// invisible to that scan, and macOS hides the environment of an Apple
    /// platform binary such as `/bin/sleep`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_terminal_claude_with_no_registry_entry_is_counted_as_launched() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_test_repo(&repo);
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("claude").join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let binary = versions.join("2.1.0");
        let (exe, args) = crate::sysload::procscan::tests::fixture_command();
        // The scan classifies the path the kernel reports for the process.
        // macOS reports ONE name for an inode (proc_pidpath), whichever of its
        // hard links it cached first, which is the test image's own name here
        // and not `versions/2.1.0`: a version-named process whose reported path
        // is not an agent is never read further, and the session vanished 9
        // runs in 10. A copy is a distinct inode with exactly this name (APFS
        // clones it, so it writes nothing). Linux reads the exec'd path from
        // /proc, so a link is enough there and a copy would write the image.
        #[cfg(target_os = "macos")]
        std::fs::copy(&exe, &binary).unwrap();
        #[cfg(not(target_os = "macos"))]
        if std::fs::hard_link(&exe, &binary).is_err() {
            std::fs::copy(&exe, &binary).unwrap();
        }
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::os::unix::fs::symlink(&binary, &claude).unwrap();
        let pidfile = bin.join("claude.pid");
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();
        let spawned = spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some(claude.to_string_lossy().into_owned()),
            Some(args),
            Some(HashMap::from([(
                crate::sysload::procscan::tests::FIXTURE_ENV.to_string(),
                format!("sleep=30,pidfile={}", pidfile.display()),
            )])),
            discard(),
            None,
        )
        .unwrap();
        let pid = crate::sysload::procscan::tests::fixture_pid(&pidfile);
        let seen = crate::insights::live_sessions::observe();
        let facet =
            crate::insights::live_sessions::attribute(&seen, &[repo.to_string_lossy().into()]);
        let scanned = crate::sysload::procscan::observe_sessions().unwrap();
        let probed = crate::sysload::procscan::probe_one(pid);
        kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
        let ours: Vec<_> = facet
            .worktrees
            .iter()
            .flat_map(|w| &w.sessions)
            .filter(|s| s.pid == pid as u32)
            .collect();
        assert_eq!(ours.len(), 1, "{facet:?}\n{probed:?}\n{scanned:?}");
        assert_eq!(ours[0].kind, "claude");
        let session = scanned.iter().find(|s| s.pid == pid).expect("scanned");
        assert!(
            session
                .tree
                .as_deref()
                .is_some_and(|t| t.starts_with("session:term-")),
            "launched through the PTY seam: {session:?}"
        );
    }

    #[test]
    fn build_pty_command_strips_inherited_claude_code_recursion_vars_for_all_sessions() {
        const CHILD_GUARD: &str = "GITPULSE_TEST_CHILD_CLAUDECODE_CHECK";
        if std::env::var_os(CHILD_GUARD).is_some() {
            assert_eq!(std::env::var("CLAUDECODE").as_deref(), Ok("1"));
            assert_eq!(
                std::env::var("CLAUDE_CODE_ENTRYPOINT").as_deref(),
                Ok("cli")
            );
            let home = tempfile::tempdir().unwrap();
            let proc_env = PtyEnv::from_process();
            for (program, is_shell) in [("/bin/zsh", true), ("claude", false)] {
                let cmd =
                    build_pty_command(program, is_shell, None, None, home.path(), &proc_env).cmd;
                let leaked: Vec<(String, String)> = cmd
                    .iter_full_env_as_str()
                    .filter(|(k, _)| {
                        k.eq_ignore_ascii_case("CLAUDECODE")
                            || k.eq_ignore_ascii_case("CLAUDE_CODE_ENTRYPOINT")
                    })
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect();
                assert!(
                    leaked.is_empty(),
                    "{program} (is_shell={is_shell}) leaked parent Claude recursion vars: {leaked:?}"
                );
            }
            let explicit = HashMap::from([
                ("CLAUDECODE".to_string(), "explicit-caller".to_string()),
                (
                    "CLAUDE_CODE_ENTRYPOINT".to_string(),
                    "explicit-ep".to_string(),
                ),
            ]);
            let overridden = build_pty_command(
                "claude",
                false,
                None,
                Some(&explicit),
                home.path(),
                &proc_env,
            )
            .cmd;
            assert_eq!(
                env_of(&overridden, "CLAUDECODE").as_deref(),
                Some("explicit-caller")
            );
            assert_eq!(
                env_of(&overridden, "CLAUDE_CODE_ENTRYPOINT").as_deref(),
                Some("explicit-ep")
            );
            return;
        }

        use crate::procguard::LockedSpawn;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD_GUARD, "1")
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_ENTRYPOINT", "cli")
            .args([
                "--exact",
                "terminal::tests::build_pty_command_strips_inherited_claude_code_recursion_vars_for_all_sessions",
                "--nocapture",
            ])
            .output_locked()
            .expect("spawn child test");
        assert!(
            output.status.success(),
            "child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn build_pty_command_prepends_helper_bin_dir_and_scrubs_inherited_session_ids() {
        let home = tempfile::tempdir().unwrap();
        let helper_dir = home.path().join("Waylode.app/Contents/MacOS");
        std::fs::create_dir_all(&helper_dir).unwrap();
        let mut env = gui_launch_env(home.path());
        env.helper_bin_dir = Some(helper_dir.clone());
        for key in [
            orchestrate::SESSION_TOKEN_ENV,
            orchestrate::LEGACY_SESSION_TOKEN_ENV,
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
            TERMINAL_SESSION_ENV,
            LEGACY_TERMINAL_SESSION_ENV,
            crate::alerts::bridge::SOCKET_ENV,
            crate::alerts::bridge::LEGACY_SOCKET_ENV,
            crate::hooks::lease_env::BIN_ENV,
            crate::hooks::lease_env::LEGACY_BIN_ENV,
            crate::hooks::lease_env::HELD_ENV,
            crate::hooks::lease_env::LEGACY_HELD_ENV,
            crate::sysload::RUN_ID_ENV,
            crate::sysload::LEGACY_RUN_ID_ENV,
            crate::hooks::AGENT_KIND_ENV,
            crate::hooks::LEGACY_AGENT_KIND_ENV,
        ] {
            env.vars
                .insert(key.to_string(), "stale-parent-val".to_string());
        }

        let cmd = build_pty_command("/bin/zsh", true, None, None, home.path(), &env).cmd;
        let path_val = env_of(&cmd, "PATH").expect("PATH set");
        let entries: Vec<std::path::PathBuf> = std::env::split_paths(&path_val).collect();
        assert_eq!(entries.first(), Some(&helper_dir));
        for key in [
            orchestrate::SESSION_TOKEN_ENV,
            orchestrate::LEGACY_SESSION_TOKEN_ENV,
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
            TERMINAL_SESSION_ENV,
            LEGACY_TERMINAL_SESSION_ENV,
            crate::alerts::bridge::SOCKET_ENV,
            crate::alerts::bridge::LEGACY_SOCKET_ENV,
            crate::hooks::lease_env::BIN_ENV,
            crate::hooks::lease_env::LEGACY_BIN_ENV,
            crate::hooks::lease_env::HELD_ENV,
            crate::hooks::lease_env::LEGACY_HELD_ENV,
            crate::sysload::RUN_ID_ENV,
            crate::sysload::LEGACY_RUN_ID_ENV,
            crate::hooks::AGENT_KIND_ENV,
            crate::hooks::LEGACY_AGENT_KIND_ENV,
        ] {
            assert!(
                env_of(&cmd, key).is_none(),
                "{key} leaked from inherited environment"
            );
        }
    }

    #[test]
    fn only_a_program_reported_as_agy_is_taken_for_agy() {
        assert!(is_agy_foreground_process(Some("agy")));
        for other in [
            None,
            Some(""),
            Some("zsh"),
            Some("cmd.exe"),
            Some("powershell.exe"),
            Some("agy.exe"),
            Some("AGY"),
            Some("/usr/local/bin/agy"),
            Some("agy-wrapper"),
        ] {
            assert!(!is_agy_foreground_process(other), "{other:?}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn deliver_peer_wake_verifies_agy_foreground_and_leaves_mailbox_unclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_test_repo(&repo);
        let mbox_dir = tempfile::tempdir().unwrap();
        let mailbox = crate::agent_mailbox::Mailbox::new(
            mbox_dir
                .path()
                .canonicalize()
                .unwrap()
                .join("agent-mailbox"),
        );
        let conv_id = "11111111-2222-3333-4444-555555555555";
        let now = std::time::SystemTime::now();

        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agy_bin = bin.join("agy");
        let (exe, args) = crate::sysload::procscan::tests::fixture_command();
        if std::fs::hard_link(&exe, &agy_bin).is_err() {
            std::fs::copy(&exe, &agy_bin).unwrap();
        }
        let pidfile = bin.join("agy.pid");
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::default();

        let agy_session = spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some(agy_bin.to_string_lossy().into_owned()),
            Some(args),
            Some(HashMap::from([(
                crate::sysload::procscan::tests::FIXTURE_ENV.to_string(),
                format!("sleep=30,pidfile={}", pidfile.display()),
            )])),
            discard(),
            None,
        )
        .unwrap();
        let _pid = crate::sysload::procscan::tests::fixture_pid(&pidfile);

        // 1. Empty mailbox -> Ok(false)
        assert!(
            !deliver_peer_wake_with_mailbox(&state, &mailbox, &agy_session.id, conv_id, now)
                .unwrap()
        );

        // Deposit one peer envelope.
        mailbox
            .deposit_with_provenance(
                conv_id,
                "m-wake-1",
                "Please review src/lib.rs",
                crate::agent_mailbox::EnvelopeProvenance::PeerAgent {
                    msg_id: "m-wake-1".into(),
                    from_peer: "claude-main".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: "t1".into(),
                    hop: 1,
                    max_hops: 6,
                    truncated_in_bus: false,
                    withdrawal: false,
                    labels: Default::default(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    to_provider: String::new(),
                },
                now,
            )
            .unwrap();

        // 2. Shell session (`/bin/sh`) must be refused without claiming the envelope!
        let sh_session = spawn_session_inner(
            app.handle(),
            &state,
            repo.to_str().unwrap(),
            None,
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "sleep 30".into()]),
            None,
            discard(),
            None,
        )
        .unwrap();
        let err = deliver_peer_wake_with_mailbox(&state, &mailbox, &sh_session.id, conv_id, now)
            .expect_err("non-agy foreground process must be refused");
        assert!(
            err.contains("Antigravity (`agy`) is not the foreground process"),
            "unexpected error: {err}"
        );
        assert!(
            !reads_as_session_gone(&err),
            "refusal for non-agy foreground must not mark live terminal gone: {err}"
        );
        assert!(
            mailbox.has_pending(conv_id, now).unwrap(),
            "refusal must leave envelope pending"
        );

        // 3. Live `agy` foreground -> Ok(true) and envelope STILL pending for PreInvocation!
        assert!(
            deliver_peer_wake_with_mailbox(&state, &mailbox, &agy_session.id, conv_id, now)
                .unwrap()
        );
        assert!(
            mailbox.has_pending(conv_id, now).unwrap(),
            "wake delivery must leave envelope pending so PreInvocation claims it"
        );

        // 4. Claim that message, then deposit hop-limited, SystemSteward, and
        // non-auto-wake TeammatePeerAgent envelopes: none may fire PEER_WAKE_PROMPT.
        assert_eq!(mailbox.try_claim_batch(conv_id, 4, now).unwrap().len(), 1);
        mailbox
            .deposit_with_provenance(
                conv_id,
                "m-hop-cap",
                "hop cap reached",
                crate::agent_mailbox::EnvelopeProvenance::PeerAgent {
                    msg_id: "m-hop-cap".into(),
                    from_peer: "claude-main".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: "t1".into(),
                    hop: 6,
                    max_hops: 6,
                    truncated_in_bus: false,
                    withdrawal: false,
                    labels: Default::default(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    to_provider: String::new(),
                },
                now,
            )
            .unwrap();
        mailbox
            .deposit_with_provenance(
                conv_id,
                "m-steward",
                "steward note",
                crate::agent_mailbox::EnvelopeProvenance::SystemSteward {
                    msg_id: "m-steward".into(),
                    model: "m".into(),
                    mode: "advise".into(),
                    tier: "severe".into(),
                    binding: "cpu".into(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    bus_seq: 1,
                },
                now,
            )
            .unwrap();
        mailbox
            .deposit_with_provenance(
                conv_id,
                "m-teammate-no-wake",
                "teammate note",
                crate::agent_mailbox::EnvelopeProvenance::TeammatePeerAgent {
                    msg_id: "m-teammate-no-wake".into(),
                    space_id: "sp-1".into(),
                    from_member: "bob".into(),
                    from_device: "dev-2".into(),
                    from_peer: "claude:bob".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: "t1".into(),
                    hop: 1,
                    max_hops: 6,
                    handoff_id: String::new(),
                    allow_auto_wake: false,
                    repo_root: repo.to_string_lossy().into_owned(),
                    truncated_in_bus: false,
                    labels: Default::default(),
                    to_provider: String::new(),
                },
                now,
            )
            .unwrap();
        assert!(
            !deliver_peer_wake_with_mailbox(&state, &mailbox, &agy_session.id, conv_id, now)
                .unwrap(),
            "hop-limited, SystemSteward, and allow_auto_wake=false teammate envelopes must not wake"
        );
        assert_eq!(mailbox.pending(conv_id), 3);

        // 5. Opted-in TeammatePeerAgent (allow_auto_wake=true, hop < max_hops) DOES wake.
        mailbox
            .deposit_with_provenance(
                conv_id,
                "m-teammate-wake",
                "opted-in teammate note",
                crate::agent_mailbox::EnvelopeProvenance::TeammatePeerAgent {
                    msg_id: "m-teammate-wake".into(),
                    space_id: "sp-1".into(),
                    from_member: "bob".into(),
                    from_device: "dev-2".into(),
                    from_peer: "claude:bob".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: "t1".into(),
                    hop: 1,
                    max_hops: 6,
                    handoff_id: String::new(),
                    allow_auto_wake: true,
                    repo_root: repo.to_string_lossy().into_owned(),
                    truncated_in_bus: false,
                    labels: Default::default(),
                    to_provider: String::new(),
                },
                now,
            )
            .unwrap();
        assert!(
            deliver_peer_wake_with_mailbox(&state, &mailbox, &agy_session.id, conv_id, now)
                .unwrap(),
            "opted-in TeammatePeerAgent below max_hops should fire PEER_WAKE_PROMPT"
        );

        kill_session(&state, &sh_session.id, KillOrigin::Unspecified).unwrap();
        kill_session(&state, &agy_session.id, KillOrigin::Unspecified).unwrap();
    }

    /// A registry whose ledger is a real file in a temp dir, with one running
    /// `sleep` recorded in it, so kills leave a lifecycle log and a ledger row.
    #[cfg(unix)]
    fn recorded_sleeper(
        dir: &std::path::Path,
    ) -> (TerminalSessions, Arc<session_ledger::SessionLedger>, String) {
        let ledger = Arc::new(session_ledger::SessionLedger::open(
            dir.join("ledger").join(session_ledger::SESSION_LEDGER_FILE),
        ));
        let state = TerminalSessions::with_ledger(ledger.clone());
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let spawned = spawn_script(&state, &repo, "sleep 60".into());
        ledger.record_spawn(session_ledger::NewSessionRow {
            terminal_id: spawned.id.clone(),
            launcher: "claude".into(),
            native_id: None,
            repo_path: repo.to_string_lossy().into_owned(),
            start_dir: None,
            cwd: spawned.cwd.clone(),
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        (state, ledger, spawned.id)
    }

    /// Who the ledger file, not the memory in front of it, says closed `id`.
    #[cfg(unix)]
    fn stored_closer(ledger: &session_ledger::SessionLedger, id: &str) -> Option<String> {
        ledger.flush_deferred();
        rusqlite::Connection::open(ledger.path().unwrap())
            .unwrap()
            .query_row(
                "SELECT closed_by FROM session_ledger_rows WHERE terminal_id = ?1 \
                 ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[cfg(unix)]
    fn is_listed(state: &TerminalSessions, id: &str) -> bool {
        list_sessions(state)
            .unwrap()
            .iter()
            .any(|s| s.id == id && !s.ending)
    }

    /// Before: a close logged "terminal close requested" with no session id and
    /// no origin, and only a click on a tab left any attribution. Now every
    /// route leaves a record naming it.
    #[cfg(unix)]
    #[test]
    fn every_kill_origin_is_recorded_with_the_session_id() {
        for origin in [
            KillOrigin::TabClose,
            KillOrigin::SessionsListStop,
            KillOrigin::AgentExecCleanup,
            KillOrigin::Unspecified,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, ledger, id) = recorded_sleeper(dir.path());
            assert_eq!(
                kill_session(&state, &id, origin).unwrap(),
                KillOutcome::Killed
            );
            let lines = ledger.lifecycle_lines();
            let request = lines
                .iter()
                .find(|l| l.contains("\"event\":\"kill_request\""))
                .unwrap_or_else(|| panic!("no kill_request for {origin}: {lines:?}"));
            let record: serde_json::Value = serde_json::from_str(request).unwrap();
            assert_eq!(record["session_id"], id.as_str());
            assert_eq!(record["origin"], origin.as_str());
            assert_eq!(record["launcher"], "claude");
            assert!(record["repo"].as_str().unwrap().ends_with("repo"));
            assert_eq!(
                stored_closer(&ledger, &id).as_deref(),
                Some(origin.as_str()),
                "the ledger row lacks closed_by={origin}"
            );
        }
    }

    /// Before: nothing spared a session from a batch close, "Stop children",
    /// an agent close or the governor.
    #[cfg(unix)]
    #[test]
    fn a_protected_session_survives_every_route_that_respects_protection() {
        let dir = tempfile::tempdir().unwrap();
        let (state, ledger, id) = recorded_sleeper(dir.path());
        assert!(ledger.set_protected(&id, true));
        for origin in [
            KillOrigin::BatchClose,
            KillOrigin::StopChildren,
            KillOrigin::AgentClose,
            KillOrigin::LoadGovernor,
        ] {
            assert_eq!(
                kill_session(&state, &id, origin).unwrap(),
                KillOutcome::SkippedProtected,
                "{origin}"
            );
            assert!(
                is_listed(&state, &id),
                "{origin} closed a protected session"
            );
        }
        let skipped = ledger
            .lifecycle_lines()
            .iter()
            .filter(|l| l.contains("kill_skipped_protected"))
            .count();
        assert_eq!(skipped, 4, "every skip is recorded");
        assert_eq!(
            stored_closer(&ledger, &id),
            None,
            "a skipped close is not the session's closer"
        );
        // A direct close of that one tab still works, and so does quit.
        assert_eq!(
            kill_session(&state, &id, KillOrigin::TabClose).unwrap(),
            KillOutcome::Killed
        );
        assert!(wait_until(Duration::from_secs(5), || !is_listed(
            &state, &id
        )));
    }

    /// Before: the flag lived on the ledger row only, so a reloaded page had no
    /// way to learn which tabs were protected and drew none of them locked.
    #[cfg(unix)]
    #[test]
    fn the_session_listing_says_which_sessions_are_protected() {
        let dir = tempfile::tempdir().unwrap();
        let (state, ledger, id) = recorded_sleeper(dir.path());
        let listed = |state: &TerminalSessions| {
            list_sessions(state)
                .unwrap()
                .into_iter()
                .find(|s| s.id == id)
                .expect("listed")
        };
        assert!(!listed(&state).protected);
        assert!(!serde_json::to_string(&listed(&state))
            .unwrap()
            .contains("protected"));
        assert!(ledger.set_protected(&id, true));
        assert!(listed(&state).protected);
        assert!(ledger.set_protected(&id, false));
        assert!(!listed(&state).protected);
        let _ = kill_session(&state, &id, KillOrigin::TabClose);
    }

    #[cfg(unix)]
    #[test]
    fn quit_stop_all_stops_a_protected_session_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (state, ledger, id) = recorded_sleeper(dir.path());
        assert!(ledger.set_protected(&id, true));
        shutdown_sessions(&state).unwrap();
        assert!(wait_until(Duration::from_secs(5), || !is_listed(
            &state, &id
        )));
        let lines = ledger.lifecycle_lines();
        let request = lines
            .iter()
            .find(|l| l.contains("quit_stop_all"))
            .unwrap_or_else(|| panic!("{lines:?}"));
        assert!(request.contains(&id), "{request}");
    }

    #[cfg(unix)]
    #[test]
    fn page_reload_detach_and_attach_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let (state, ledger, id) = recorded_sleeper(dir.path());
        assert_eq!(detach_all(&state), 1);
        let lines = ledger.lifecycle_lines();
        let detach = lines
            .iter()
            .find(|l| l.contains("page_reload_detach"))
            .unwrap_or_else(|| panic!("{lines:?}"));
        assert!(detach.contains(&id), "{detach}");
        record_webview_terminated(&state, "main", 3);
        assert!(ledger
            .lifecycle_lines()
            .iter()
            .any(|l| l.contains("webview_terminated") && l.contains(&id)));
        kill_session(&state, &id, KillOrigin::TabClose).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn os_sandbox_pty_command_strips_ambient_sockets_across_all_egress_modes_and_sets_proxy_env() {
        use crate::isolation::policy::{
            ContainerRuntimeKind, CredentialBinding, EgressMode, EgressPolicy, IsolationPosture,
            IsolationSpawnSpec, ResourceLimits, SandboxOwner,
        };

        let dir = tempfile::tempdir().unwrap();
        let mut caller_env = HashMap::new();
        caller_env.insert("SSH_AUTH_SOCK".to_owned(), "/tmp/fake-ssh.sock".to_owned());
        caller_env.insert(
            "DOCKER_HOST".to_owned(),
            "unix:///var/run/docker.sock".to_owned(),
        );
        caller_env.insert("ANTHROPIC_API_KEY".to_owned(), "sk-real-secret".to_owned());

        for mode in [EgressMode::Open, EgressMode::Allowlist, EgressMode::DenyAll] {
            let spec = IsolationSpawnSpec {
                posture: IsolationPosture::Contained,
                owner: SandboxOwner::WaylodeSeatbelt,
                runtime: ContainerRuntimeKind::Auto,
                egress: EgressPolicy {
                    mode,
                    allowed_domains: vec!["api.anthropic.com".into()],
                    deny_raw_ips: true,
                    inject_credential_origins: vec![],
                    credential_bindings: vec![CredentialBinding {
                        env_var: "ANTHROPIC_API_KEY".into(),
                        allowed_origins: vec!["http://api.anthropic.com".into()],
                        header_name: "x-api-key".into(),
                        header_prefix: None,
                    }],
                },
                limits: ResourceLimits::default(),
                repo_root: Some(dir.path().to_string_lossy().into_owned()),
                git_common_dir: None,
                deny_read: vec![],
                deny_write: vec![],
                allow_write: vec![dir.path().to_string_lossy().into_owned()],
                claude_settings_json: None,
                devcontainer_path: None,
                lane_id: None,
                provider: Some("grok".into()),
                egress_proxy_addr: (mode == EgressMode::Allowlist).then(|| "127.0.0.1:4555".into()),
                egress_proxy_bridge_socket: None,
                degraded_reason: None,
                slirp4netns_verified: false,
                scoped_git_signing: false,
                signing_broker_endpoint: None,
                scrub_agent_credentials: false,
            };

            let proxy_override =
                (mode == EgressMode::Allowlist).then_some("http://waylode:tok@127.0.0.1:4555");
            let cmd = super::prepare_os_sandbox_pty_command(
                "/bin/sh",
                false,
                None,
                Some(&caller_env),
                dir.path(),
                &spec,
                proxy_override,
            )
            .unwrap();

            assert!(
                cmd.get_env("SSH_AUTH_SOCK").is_none(),
                "SSH_AUTH_SOCK must be stripped in {mode:?}"
            );
            assert!(
                cmd.get_env("DOCKER_HOST").is_none(),
                "DOCKER_HOST must be stripped in {mode:?}"
            );
            if mode == EgressMode::Allowlist {
                assert_eq!(
                    cmd.get_env("HTTP_PROXY").and_then(|v| v.to_str()),
                    Some("http://waylode:tok@127.0.0.1:4555")
                );
                assert_eq!(
                    cmd.get_env("HTTPS_PROXY").and_then(|v| v.to_str()),
                    Some("http://waylode:tok@127.0.0.1:4555")
                );
                assert_eq!(
                    cmd.get_env("ALL_PROXY").and_then(|v| v.to_str()),
                    Some("http://waylode:tok@127.0.0.1:4555")
                );
                assert_eq!(
                    cmd.get_env("ANTHROPIC_API_KEY").and_then(|v| v.to_str()),
                    Some("waylode-proxy-placeholder:ANTHROPIC_API_KEY")
                );

                // Also verify wrapped.env propagation when proxy_url_override is omitted.
                let unauthenticated = super::prepare_os_sandbox_pty_command(
                    "/bin/sh",
                    false,
                    None,
                    Some(&caller_env),
                    dir.path(),
                    &spec,
                    None,
                )
                .unwrap();
                assert_eq!(
                    unauthenticated
                        .get_env("HTTP_PROXY")
                        .and_then(|v| v.to_str()),
                    Some("http://127.0.0.1:4555")
                );
                assert_eq!(
                    unauthenticated
                        .get_env("ALL_PROXY")
                        .and_then(|v| v.to_str()),
                    Some("http://127.0.0.1:4555")
                );
            }
        }
    }

    /// A Contained terminal inherits the host environment, but not its ambient
    /// tokens: `GH_TOKEN` and `AWS_SECRET_ACCESS_KEY` in this process never
    /// reach the child, the launcher's own grant does, a key bound to the egress
    /// proxy arrives as its placeholder, and what a terminal needs survives.
    #[cfg(target_os = "macos")]
    #[test]
    fn os_sandbox_pty_command_drops_ambient_credentials_and_keeps_grants_and_placeholders() {
        use crate::isolation::policy::{
            ContainerRuntimeKind, CredentialBinding, EgressMode, EgressPolicy, IsolationPosture,
            IsolationSpawnSpec, ResourceLimits, SandboxOwner,
        };

        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GH_TOKEN", "ghp-ambient")
            .set("AWS_SECRET_ACCESS_KEY", "aws-ambient")
            .set("NPM_TOKEN", "npm-ambient")
            .set("OPENAI_API_KEY", "sk-ambient-openai")
            .set("TERM", "xterm-256color")
            .set("EDITOR", "vi");
        let dir = tempfile::tempdir().unwrap();
        let mut caller_env = HashMap::new();
        caller_env.insert("XAI_API_KEY".to_owned(), "xai-granted".to_owned());
        let spec = IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: SandboxOwner::WaylodeSeatbelt,
            runtime: ContainerRuntimeKind::Auto,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.openai.com".into()],
                deny_raw_ips: true,
                inject_credential_origins: vec![],
                credential_bindings: vec![CredentialBinding {
                    env_var: "OPENAI_API_KEY".into(),
                    allowed_origins: vec!["http://api.openai.com".into()],
                    header_name: "authorization".into(),
                    header_prefix: Some("Bearer ".into()),
                }],
            },
            limits: ResourceLimits::default(),
            repo_root: Some(dir.path().to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![dir.path().to_string_lossy().into_owned()],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("grok".into()),
            egress_proxy_addr: Some("127.0.0.1:4555".into()),
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        };
        let cmd = super::prepare_os_sandbox_pty_command(
            "/bin/sh",
            false,
            None,
            Some(&caller_env),
            dir.path(),
            &spec,
            None,
        )
        .unwrap();
        let get = |key: &str| cmd.get_env(key).and_then(|v| v.to_str());
        assert_eq!(get("GH_TOKEN"), None);
        assert_eq!(get("AWS_SECRET_ACCESS_KEY"), None);
        assert_eq!(get("NPM_TOKEN"), None);
        assert_eq!(get("XAI_API_KEY"), Some("xai-granted"));
        assert_eq!(
            get("OPENAI_API_KEY"),
            Some("waylode-proxy-placeholder:OPENAI_API_KEY")
        );
        assert_eq!(get("TERM"), Some("xterm-256color"));
        assert_eq!(get("EDITOR"), Some("vi"));
        assert!(get("PATH").is_some_and(|p| !p.is_empty()));
    }

    /// The scrub is name-shaped and spares what the caller handed over.
    #[test]
    fn scrub_inherited_credential_env_removes_only_ungranted_credential_names() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        for (key, value) in [
            ("GH_TOKEN", "a"),
            ("GRANTED_API_KEY", "b"),
            ("AWS_SECRET_ACCESS_KEY", "c"),
            ("PATH", "/usr/bin"),
            ("TERM", "xterm"),
        ] {
            cmd.env(key, value);
        }
        let granted = HashMap::from([("GRANTED_API_KEY".to_owned(), "b".to_owned())]);
        scrub_inherited_credential_env(&mut cmd, Some(&granted));
        assert!(cmd.get_env("GH_TOKEN").is_none());
        assert!(cmd.get_env("AWS_SECRET_ACCESS_KEY").is_none());
        assert_eq!(
            cmd.get_env("GRANTED_API_KEY").and_then(|v| v.to_str()),
            Some("b")
        );
        assert_eq!(
            cmd.get_env("PATH").and_then(|v| v.to_str()),
            Some("/usr/bin")
        );
        assert_eq!(cmd.get_env("TERM").and_then(|v| v.to_str()), Some("xterm"));
    }

    /// Claude in its own sandbox: its sign-in and what the launch set stay.
    #[test]
    fn a_provider_session_loses_inherited_credentials_only_when_asked() {
        for on in [false, true] {
            let spec: crate::isolation::policy::IsolationSpawnSpec =
                serde_json::from_value(serde_json::json!({
                    "posture": "contained",
                    "owner": "provider_claude",
                    "scrub_agent_credentials": on,
                }))
                .unwrap();
            let mut cmd = CommandBuilder::new("/bin/sh");
            for key in ["GH_TOKEN", "GRANTED_API_KEY", "ANTHROPIC_API_KEY"] {
                cmd.env(key, "a");
            }
            let granted = HashMap::from([("GRANTED_API_KEY".to_owned(), "a".to_owned())]);
            scrub_inherited_env(&mut cmd, Some(&granted), |name| spec.withholds_env(name));
            assert_eq!(cmd.get_env("GH_TOKEN").is_none(), on);
            assert!(cmd.get_env("GRANTED_API_KEY").is_some());
            assert!(cmd.get_env("ANTHROPIC_API_KEY").is_some());
        }
    }

    #[test]
    fn resolve_container_image_refuses_provider_cli_without_devcontainer_image() {
        use crate::isolation::devcontainer::DevcontainerAudit;

        let empty_audit = DevcontainerAudit {
            found: false,
            path: None,
            admitted: true,
            findings: Vec::new(),
            safe_image: None,
            safe_workspace_folder: None,
            safe_remote_user: None,
            safe_features: Vec::new(),
        };

        // Provider CLIs without a configured devcontainer image must refuse with an actionable error.
        for cli in ["claude", "codex", "agy", "grok"] {
            let err = super::resolve_container_image(&empty_audit, false, Some(cli), cli)
                .expect_err(&format!(
                    "{cli} without devcontainer image must fail closed"
                ));
            assert!(
                err.contains(cli) && err.contains("devcontainer"),
                "unexpected error for {cli}: {err}"
            );
        }
        // Even if spec.provider is omitted, a non-default shell matching a provider binary refuses.
        let inferred_err =
            super::resolve_container_image(&empty_audit, false, None, "/usr/local/bin/claude")
                .expect_err("provider CLI binary path must refuse without devcontainer image");
        assert!(inferred_err.contains("claude") && inferred_err.contains("devcontainer"));

        // Plain shells still fall back to ubuntu:24.04 when no devcontainer image is configured.
        assert_eq!(
            super::resolve_container_image(&empty_audit, true, None, "/bin/zsh").unwrap(),
            "ubuntu:24.04"
        );

        // With an admitted devcontainer image, provider CLIs resolve to that configured image.
        let admitted_audit = DevcontainerAudit {
            found: true,
            path: Some(".devcontainer/devcontainer.json".into()),
            safe_image: Some("ghcr.io/org/agent-box:1.0".into()),
            ..empty_audit
        };
        assert_eq!(
            super::resolve_container_image(&admitted_audit, false, Some("claude"), "claude")
                .unwrap(),
            "ghcr.io/org/agent-box:1.0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn proxy_thread_guard_cleans_up_bridge_socket_dir_on_drop() {
        let parent = tempfile::tempdir().unwrap();
        let sock_dir = parent.path().join("wl-ep-test");
        std::fs::create_dir_all(&sock_dir).unwrap();
        let sock_path = sock_dir.join("egress.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        assert!(sock_path.exists());

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let guard = super::ProxyThreadGuard::new_with_cleanup(tx, Some(sock_dir.clone()));
        drop(guard);

        assert!(
            rx.try_recv().is_ok(),
            "shutdown signal must be sent on drop"
        );
        assert!(!sock_path.exists(), "socket file must be removed on drop");
        assert!(
            !sock_dir.exists(),
            "socket directory must be removed on drop"
        );
    }

    /// Starts a container lane in a repository with no commit, so its clone
    /// fails: no container command runs. Returns the refusal and the lane's
    /// folder, which `before` can fill first.
    fn failed_container_lane(
        before: impl FnOnce(&std::path::Path),
    ) -> (tempfile::TempDir, std::path::PathBuf, String) {
        use crate::isolation::policy::{
            ContainerRuntimeKind, EgressMode, EgressPolicy, IsolationPosture, IsolationSpawnSpec,
            ResourceLimits, SandboxOwner,
        };
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let lanes = tmp.path().join("lanes");
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONTAINER_LANE_ROOT", lanes.to_str().unwrap());
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        let root = lanes.join("lane-7");
        before(&root);
        let spec = IsolationSpawnSpec {
            posture: IsolationPosture::Container,
            owner: SandboxOwner::OciContainer,
            runtime: ContainerRuntimeKind::Docker,
            egress: EgressPolicy {
                mode: EgressMode::Open,
                allowed_domains: vec![],
                deny_raw_ips: true,
                inject_credential_origins: vec![],
                credential_bindings: vec![],
            },
            limits: ResourceLimits::default(),
            repo_root: Some(repo.to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: Some("lane-7".into()),
            provider: None,
            egress_proxy_addr: None,
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        };
        let started = super::engine_start_session(
            &super::Engine::default(),
            SpawnRequest {
                session_id: "term-7-1".into(),
                place: super::Place::Repo {
                    repo_path: repo.to_string_lossy().into_owned(),
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: None,
                args: None,
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: Some(spec),
            },
            OutputSink::from_fn(|_, _| Ok(())),
            Arc::new(RecordedEvents::default()),
            None,
        );
        let Err(error) = started else {
            panic!("a lane with nothing to clone started");
        };
        (tmp, root, error.into_message())
    }

    /// The lane's folder can be there already, without a `workspace`: another
    /// start that has not cloned yet, or files somebody left.
    #[test]
    fn a_failed_container_lane_keeps_a_folder_it_did_not_make() {
        let (_tmp, root, error) = failed_container_lane(|root| {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join("notes.txt"), "work").unwrap();
        });
        assert!(root.join("notes.txt").is_file(), "deleted: {error}");
        assert!(error.contains("already exists"), "{error}");
    }

    #[test]
    fn a_failed_container_lane_removes_the_folder_it_made() {
        let (_tmp, root, error) = failed_container_lane(|_| {});
        assert!(
            error.contains("rev-parse"),
            "the clone step failed: {error}"
        );
        assert!(!root.exists(), "{error}");
        assert!(root.parent().unwrap().is_dir());
    }

    /// Signing on, nothing confirmed: the session starts and its first line
    /// says that commits needing a signature fail.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_session_with_nothing_confirmed_for_signing_starts_and_says_so() {
        use crate::isolation::policy::{IsolationPosture, IsolationSpawnSpec, SandboxOwner};
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&serial).set(
            "WAYLODE_CONFIG_DIR",
            tmp.path().join("config").to_str().unwrap(),
        );
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        crate::isolation::policy::save_policy(
            &tmp.path().join("config"),
            &crate::isolation::policy::IsolationPolicy {
                scoped_git_signing: true,
                ..Default::default()
            },
        )
        .unwrap();
        let spec: IsolationSpawnSpec = serde_json::from_value(serde_json::json!({
            "posture": IsolationPosture::Contained,
            "owner": SandboxOwner::WaylodeSeatbelt,
            "repo_root": repo.to_string_lossy(),
            "scoped_git_signing": true,
        }))
        .unwrap();
        let engine = super::Engine::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let started = super::engine_start_session(
            &engine,
            SpawnRequest {
                session_id: "term-91-1".into(),
                place: super::Place::Repo {
                    repo_path: repo.to_string_lossy().into_owned(),
                    start_dir: None,
                },
                rows: 24,
                cols: 200,
                program: None,
                args: None,
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: Some(spec),
            },
            OutputSink::from_fn(move |_, bytes| {
                if let Some(bytes) = bytes {
                    sink.lock().unwrap().extend_from_slice(bytes);
                }
                Ok(())
            }),
            Arc::new(RecordedEvents::default()),
            None,
        );
        if let Err(error) = started {
            panic!("the session did not start: {}", error.into_message());
        }
        let said = crate::test_support::wait_until(Duration::from_secs(20), || {
            String::from_utf8_lossy(&seen.lock().unwrap())
                .contains("no program and key are confirmed")
        });
        super::engine_kill_session(&engine, "term-91-1").unwrap();
        assert!(said, "{}", String::from_utf8_lossy(&seen.lock().unwrap()));
    }

    #[test]
    fn finalize_container_lane_git_preserves_dirty_clone_and_cleans_clean_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host");
        std::fs::create_dir_all(&host_repo).unwrap();

        crate::test_support::git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        crate::test_support::git_in(&host_repo, &["add", "README.md"]);
        crate::test_support::git_in(&host_repo, &["commit", "-m", "initial"]);

        // 1. Dirty workspace must set preserve_on_drop = true even after fetch succeeds.
        let dirty_lane_root = tmp.path().join("lane-dirty");
        let dirty_clone = dirty_lane_root.join("workspace");
        std::fs::create_dir_all(&dirty_lane_root).unwrap();
        let dirty_git = crate::isolation::git_boundary::prepare_isolated_shallow_clone(
            &host_repo,
            &dirty_clone,
            "waylode-lane/test-dirty",
        )
        .unwrap();
        std::fs::write(dirty_clone.join("untracked.txt"), "unsaved\n").unwrap();
        let mut dirty_state = super::ContainerLaneState {
            runtime: crate::isolation::policy::ContainerRuntimeKind::Docker,
            lane_id: "test-dirty".into(),
            isolated_git: dirty_git,
            lane_root: dirty_lane_root.clone(),
            proxy_shutdown: None,
            signing_broker_shutdown: None,
            preserve_on_drop: false,
        };
        super::finalize_container_lane_git(&mut dirty_state);
        assert!(dirty_state.preserve_on_drop);
        drop(dirty_state);
        assert!(dirty_lane_root.exists());

        // 2. Clean workspace fetches back and deletes lane_root on drop.
        let clean_lane_root = tmp.path().join("lane-clean");
        let clean_clone = clean_lane_root.join("workspace");
        std::fs::create_dir_all(&clean_lane_root).unwrap();
        let clean_git = crate::isolation::git_boundary::prepare_isolated_shallow_clone(
            &host_repo,
            &clean_clone,
            "waylode-lane/test-clean",
        )
        .unwrap();
        let mut clean_state = super::ContainerLaneState {
            runtime: crate::isolation::policy::ContainerRuntimeKind::Docker,
            lane_id: "test-clean".into(),
            isolated_git: clean_git,
            lane_root: clean_lane_root.clone(),
            proxy_shutdown: None,
            signing_broker_shutdown: None,
            preserve_on_drop: false,
        };
        super::finalize_container_lane_git(&mut clean_state);
        assert!(!clean_state.preserve_on_drop);
        drop(clean_state);
        assert!(!clean_lane_root.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_slirp4netns_guard_terminates_sidecar_without_orphan() {
        use crate::isolation::os_sandbox::{
            attach_slirp4netns, wrap_command_with_fds, BwrapSlirpPipes,
            DEFAULT_SLIRP4NETNS_TIMEOUT, LINUX_BWRAP, LINUX_SLIRP4NETNS,
        };
        use crate::isolation::policy::{
            EgressMode, EgressPolicy, IsolationPosture, IsolationSpawnSpec, SandboxOwner,
        };

        if !std::path::Path::new(LINUX_BWRAP).is_file()
            || !std::path::Path::new(LINUX_SLIRP4NETNS).is_file()
        {
            return;
        }

        let dummy_proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = dummy_proxy.local_addr().unwrap().to_string();
        let tmp = tempfile::tempdir().unwrap();
        let spec = IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: SandboxOwner::WaylodeBwrap,
            runtime: Default::default(),
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.example.com".into()],
                ..Default::default()
            },
            limits: Default::default(),
            repo_root: Some(tmp.path().to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![tmp.path().to_string_lossy().into_owned()],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("grok".into()),
            egress_proxy_addr: Some(proxy_addr.clone()),
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        };

        let mut pipes = BwrapSlirpPipes::new().unwrap();
        let wrapped = wrap_command_with_fds(
            "/bin/sleep",
            &["30".to_owned()],
            &spec,
            Some(pipes.info_write_fd()),
            Some(pipes.block_read_fd()),
        )
        .unwrap();
        let mut cmd = std::process::Command::new(&wrapped.program);
        cmd.args(&wrapped.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut bwrap_child = crate::procguard::spawn_handing_over(
            &mut cmd,
            &mut pipes,
            |pipes| {
                pipes
                    .make_child_ends_inheritable()
                    .map_err(std::io::Error::other)
            },
            BwrapSlirpPipes::close_child_ends,
        )
        .unwrap();

        let guard = attach_slirp4netns(pipes, &proxy_addr, DEFAULT_SLIRP4NETNS_TIMEOUT).unwrap();
        let slirp_pid = guard.child_pid();

        // Sidecar must be alive before guard drop.
        assert_eq!(
            unsafe { libc::kill(slirp_pid as libc::pid_t, 0) },
            0,
            "slirp4netns pid {slirp_pid} should be alive while guard is held"
        );

        // Dropping the guard must terminate and reap slirp4netns cleanly.
        drop(guard);
        let rc = unsafe { libc::kill(slirp_pid as libc::pid_t, 0) };
        let err = std::io::Error::last_os_error();
        assert!(
            rc != 0 && err.raw_os_error() == Some(libc::ESRCH),
            "slirp4netns pid {slirp_pid} must not remain after guard drop (rc={rc}, err={err})"
        );

        let _ = bwrap_child.kill();
        let _ = bwrap_child.wait();
    }

    #[test]
    fn agent_build_cache_env_injects_defaults_and_respects_user_overrides() {
        let repo = std::path::Path::new("/tmp/wt-repo");
        let wrapper = std::path::Path::new("/opt/bin/waylode-rustc");
        let build_cache = std::path::Path::new("/tmp/repo/.git/gitpulse/build-cache");
        let pnpm_store = std::path::Path::new("/home/dev/.local/share/pnpm/store");
        let uv_cache = std::path::Path::new("/home/dev/.cache/uv");

        // 1. Defaults injected when no overrides exist and waylode-rustc is present.
        let injected: HashMap<&str, String> = super::agent_build_cache_env(
            |_| None,
            repo,
            Some(wrapper),
            Some(build_cache),
            Some(pnpm_store),
            Some(uv_cache),
        )
        .into_iter()
        .collect();
        assert_eq!(
            injected.get("RUSTC_WRAPPER").map(String::as_str),
            Some("/opt/bin/waylode-rustc")
        );
        assert_eq!(
            injected.get("CARGO_INCREMENTAL").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            injected.get("WAYLODE_BUILD_CACHE_DIR").map(String::as_str),
            Some("/tmp/repo/.git/gitpulse/build-cache")
        );
        assert_eq!(
            injected.get("WAYLODE_WORKTREE_ROOT").map(String::as_str),
            Some("/tmp/wt-repo")
        );
        assert_eq!(
            injected.get("PNPM_STORE_DIR").map(String::as_str),
            Some("/home/dev/.local/share/pnpm/store")
        );
        assert_eq!(
            injected.get("UV_CACHE_DIR").map(String::as_str),
            Some("/home/dev/.cache/uv")
        );

        // 2. Explicit user overrides are preserved (including RUSTC_WRAPPER,
        //    PNPM_STORE_DIR, UV_CACHE_DIR, and CARGO_INCREMENTAL).
        let overrides: HashMap<&str, &str> = HashMap::from([
            ("RUSTC_WRAPPER", "/usr/local/bin/sccache"),
            ("PNPM_STORE_DIR", "/custom/pnpm"),
            ("UV_CACHE_DIR", "/custom/uv"),
        ]);
        let with_overrides: HashMap<&str, String> = super::agent_build_cache_env(
            |k| overrides.get(k).map(|v| (*v).to_owned()),
            repo,
            Some(wrapper),
            Some(build_cache),
            Some(pnpm_store),
            Some(uv_cache),
        )
        .into_iter()
        .collect();
        assert!(!with_overrides.contains_key("RUSTC_WRAPPER"));
        assert!(!with_overrides.contains_key("CARGO_INCREMENTAL"));
        assert!(!with_overrides.contains_key("PNPM_STORE_DIR"));
        assert!(!with_overrides.contains_key("UV_CACHE_DIR"));
        assert_eq!(
            with_overrides
                .get("WAYLODE_BUILD_CACHE_DIR")
                .map(String::as_str),
            Some("/tmp/repo/.git/gitpulse/build-cache")
        );
        assert_eq!(
            with_overrides
                .get("WAYLODE_WORKTREE_ROOT")
                .map(String::as_str),
            Some("/tmp/wt-repo")
        );

        // 3. Missing waylode-rustc skips RUSTC_WRAPPER and CARGO_INCREMENTAL
        //    cleanly while still wiring pnpm and uv shared caches.
        let without_wrapper: HashMap<&str, String> = super::agent_build_cache_env(
            |_| None,
            repo,
            None,
            Some(build_cache),
            Some(pnpm_store),
            Some(uv_cache),
        )
        .into_iter()
        .collect();
        assert!(!without_wrapper.contains_key("RUSTC_WRAPPER"));
        assert!(!without_wrapper.contains_key("CARGO_INCREMENTAL"));
        assert!(!without_wrapper.contains_key("WAYLODE_BUILD_CACHE_DIR"));
        assert_eq!(
            without_wrapper.get("PNPM_STORE_DIR").map(String::as_str),
            Some("/home/dev/.local/share/pnpm/store")
        );
        assert_eq!(
            without_wrapper.get("UV_CACHE_DIR").map(String::as_str),
            Some("/home/dev/.cache/uv")
        );
    }

    #[test]
    fn inject_agent_build_cache_env_applies_to_command_builder() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init"]);
        let mut cmd = CommandBuilder::new("sh");
        cmd.env("PNPM_STORE_DIR", "/user/custom/pnpm");
        super::inject_agent_build_cache_env(&mut cmd, &repo, false);
        assert_eq!(
            cmd.get_env("PNPM_STORE_DIR").and_then(|v| v.to_str()),
            Some("/user/custom/pnpm"),
            "explicit user PNPM_STORE_DIR must be preserved"
        );
        assert!(
            cmd.get_env("UV_CACHE_DIR").is_some(),
            "UV_CACHE_DIR should be wired by default"
        );
    }

    #[test]
    fn a_persons_own_compiler_wrapper_is_left_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("work/repo");
        let home = tmp.path().join("cargo-home");
        std::fs::create_dir_all(project.join(".cargo")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let theirs = |env: &[(&str, &str)]| {
            super::persons_own_wrapper(
                |key| {
                    env.iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v.to_string())
                },
                &project,
                Some(&home),
            )
        };
        assert!(!theirs(&[]));
        assert!(theirs(&[("RUSTC_WRAPPER", "/usr/bin/sccache")]));
        assert!(theirs(&[("RUSTC_WRAPPER", "")]), "empty turns wrappers off");
        assert!(theirs(&[("CARGO_BUILD_RUSTC_WRAPPER", "sccache")]));
        for config in [
            "[build]\nrustc-wrapper = \"sccache\"\n",
            "build.rustc-wrapper = \"sccache\"\n",
            "build = { rustc-wrapper = \"sccache\" }\n",
            "include = \"other.toml\"\n",
            "not toml [",
        ] {
            for file in [home.join("config.toml"), project.join(".cargo/config.toml")] {
                std::fs::write(&file, config).unwrap();
                assert!(theirs(&[]), "{} in {config:?}", file.display());
                std::fs::remove_file(&file).unwrap();
            }
        }
        std::fs::write(
            home.join("config.toml"),
            "# rustc-wrapper = \"sccache\"\n[build]\nrustc-workspace-wrapper = \"x\"\njobs = 2\n",
        )
        .unwrap();
        assert!(!theirs(&[]));
    }

    #[test]
    fn a_terminal_gets_the_wrapper_without_touching_incremental_builds() {
        let env: HashMap<&str, String> = super::terminal_compiler_cache_env(
            std::path::Path::new("/app/waylode-rustc"),
            std::path::Path::new("/app/tools.json"),
            Some(std::path::Path::new("/app/build-cache")),
        )
        .into_iter()
        .collect();
        assert_eq!(env["RUSTC_WRAPPER"], "/app/waylode-rustc");
        assert_eq!(env[crate::build_cache::ENV_HONOR_SWITCH], "/app/tools.json");
        assert_eq!(
            env[crate::build_cache::ENV_BUILD_CACHE_DIR],
            "/app/build-cache"
        );
        assert!(!env.contains_key("CARGO_INCREMENTAL"));
        assert!(!env.contains_key("WAYLODE_WORKTREE_ROOT"));
    }

    // An AppImage mount and a translocated app are Unix paths.
    #[cfg(unix)]
    #[test]
    fn a_wrapper_in_a_mount_that_goes_away_is_copied_out_of_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mounted = tmp.path().join(".mount_WayloX/usr/bin/waylode-rustc");
        std::fs::create_dir_all(mounted.parent().unwrap()).unwrap();
        std::fs::write(&mounted, b"one").unwrap();
        assert!(super::in_a_passing_location(&mounted, true));
        assert!(!super::in_a_passing_location(&mounted, false));
        assert!(!super::in_a_passing_location(
            std::path::Path::new("/Applications/Waylode.app/Contents/MacOS/waylode-rustc"),
            true
        ));
        let state = tmp.path().join("state");
        let copy = super::stable_wrapper_copy(&mounted, &state).unwrap();
        std::fs::write(&mounted, b"two").unwrap();
        assert_eq!(super::stable_wrapper_copy(&mounted, &state).unwrap(), copy);
        std::fs::remove_dir_all(tmp.path().join(".mount_WayloX")).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"two");
    }
}
