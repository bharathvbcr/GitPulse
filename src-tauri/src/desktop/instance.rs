//! One GitPulse per profile on macOS, whichever copy of the app was launched.
//!
//! LaunchServices does not guarantee one instance of a bundle identifier. It
//! guarantees one instance of a bundle *path*: a machine with
//! `/Applications/GitPulse.app`, a build under `target/release/bundle`, and a
//! mounted disk image has three apps that are each happy to start. A banner
//! click is routed to whichever copy LaunchServices prefers, which need not be
//! the copy that is running — and once the running copy's bundle has been
//! deleted by a clean build it never can be. Each such click started a whole
//! second GitPulse: another window, another set of watchers and another
//! code-intelligence build over the same repositories and the same profile.
//!
//! So ownership is decided by the profile, not by LaunchServices:
//!
//! - `flock` on [`LOCK_FILE`] in the profile directory picks the owner. The
//!   kernel releases it when the owner dies however it dies, and two launches
//!   racing for it cannot both win — unlike "is the socket there", which two
//!   launches can both answer "no" to.
//! - A unix socket beside it is the owner's mailbox. A launch that loses the
//!   lock hands the owner what it was started to do and exits without ever
//!   building a window.
//!
//! The owner holding the lock is not by itself proof it is answering, and a
//! lock file can be deleted from under its holder. So a launch that *wins* the
//! lock still asks the mailbox first, and defers to a live answer there; and a
//! launch that *loses* it waits, bounded, for the mailbox — the owner may be
//! starting (lock taken, socket not yet bound) or quitting (socket gone, lock
//! not yet released). Neither wait ends in a second instance: an owner that
//! never answers is reported as [`Claim::Blocked`] and the launch gives up.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const LOCK_FILE: &str = "instance.lock";
pub const SOCKET_FILE: &str = "instance.sock";

/// Bumped on any incompatible change to the frames below. A launch that meets
/// an owner speaking another version still never starts a second instance.
const PROTOCOL: u32 = 1;
/// How long a hook waits for the app's answer to [`Request::RecordGitOp`], and
/// so how long the app has, from the moment it receives that request, before
/// its asker has stopped waiting. The one budget both sides read: the hook
/// waits on it, and the app refuses to capture state once it has passed. Not a
/// request field, so the wire shape is unchanged.
pub const OP_RECORD_DEADLINE: Duration = Duration::from_secs(2);
/// Every frame is one JSON line no longer than this: room for [`MAX_PATHS`]
/// paths of [`MAX_PATH_BYTES`] even when every byte is a control character
/// JSON spells as six (`\u0001`). `forward` checks the encoded size anyway,
/// so a request this cannot carry fails at the sender.
const MAX_FRAME: usize = 128 * 1024;
const MAX_PATHS: usize = 16;
/// `PATH_MAX` on macOS.
const MAX_PATH_BYTES: usize = 1024;
/// The longest command line a hook may ask the app to judge. A longer one is
/// judged by the hook's own path, which has no frame to fit in.
const MAX_GATE_COMMAND_BYTES: usize = 48 * 1024;
/// The longest label a turn-checkpoint request may carry.
const MAX_CHECKPOINT_LABEL_BYTES: usize = 4 * 1024;
/// Native notification identifiers are well under this; see
/// `alerts::native_session_key` and `workbench::notifications::owned`, which
/// validate them properly on the owner's side.
const MAX_NATIVE_ID: usize = 256;
/// Connections answered at once. A connection past this is closed unanswered
/// and its sender retries until its own deadline.
const MAX_HANDLERS: usize = 8;
/// Hook verdicts in flight at once, counted on top of [`MAX_HANDLERS`] so a
/// burst of agent hooks can never use up the handlers a relaunch needs. One
/// past this is answered "busy" and its hook judges the command itself.
const MAX_GATE_HANDLERS: usize = 16;
/// Insights reads in flight at once: a share of [`MAX_GATE_HANDLERS`], not on
/// top of it. A snapshot's reads are heavier than a verdict or one file's
/// collision scan, and every agent session has an MCP process that may ask.
const MAX_INSIGHTS_HANDLERS: usize = 4;
/// Terminal orchestration requests (`Wait`, `Spawn`, `Read`, `Send`) in flight
/// at once, counted in their own budget so blocking `Wait` calls can neither
/// starve hooks nor block app relaunches.
const MAX_ORCHESTRATE_HANDLERS: usize = 8;
/// Agent A2A deliveries/kickoffs in flight at once: a share of
/// [`MAX_GATE_HANDLERS`], bounded inside [`HANDLER_TIMEOUT`].
const MAX_DELIVER_HANDLERS: usize = 4;
/// Turn checkpoint captures in flight at once: a share of
/// [`MAX_GATE_HANDLERS`], so the 14 slots left are always a verdict's. A capture
/// outlives its hook's 1 s wait (scan bound plus git calls of up to 90 s each)
/// and is asked at both boundaries of every turn, so it must not be able to
/// hold more than a sliver. Two lets one worktree's start and another's end
/// overlap; a third request is answered "busy" and its hook reports "not
/// captured". Captures of one worktree already coalesce in the engine.
const MAX_CHECKPOINT_HANDLERS: usize = 2;
/// Longest prompt text an unattended `gitpulse_kickoff_agent` spawn may pass.
const MAX_KICKOFF_PROMPT_BYTES: usize = 16 * 1024;
/// Requests held for an owner whose window is not up yet.
const MAX_QUEUED: usize = 32;
/// How long the owner gives one connection end to end. Longer than the
/// launch-intent capture on the sending side (`launch::capture`), which holds
/// its connection open while it learns what it was launched for.
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a sender waits for the owner's greeting on one attempt.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a launch that lost the lock keeps trying to reach the owner. Long
/// enough to outlast an owner's startup, a quit in progress, and a mailbox
/// saturated for one [`HANDLER_TIMEOUT`].
pub const CLAIM_DEADLINE: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_millis(50);

/// What a launch that found GitPulse already running asks of it.
///
/// `TerminalOrchestrate` carries a whole [`OrchestrateCall`](crate::terminal::orchestrate::OrchestrateCall),
/// which makes the enum large. A request is decoded once, handed to the owner's
/// mailbox and consumed, so boxing it would only add an allocation per request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum Request {
    /// Open these repositories (Finder's "Open with", a dropped folder, a path
    /// on the command line), revealing the window on the way.
    Open { paths: Vec<String> },
    /// Come to the front: someone launched the app that is already running.
    Reveal,
    /// A banner was clicked, or its Snooze pressed, and macOS delivered the
    /// response to the launch rather than to the owner.
    Notification { id: String, snooze: bool },
    /// An agent hook asking for a verdict on a command it is about to let run.
    /// Answered on the connection, by whatever [`Primary::attach_gate`] put
    /// there, rather than handed to the window: see [`GateSink`].
    GateCommand {
        /// Echoed in the answer, so a reply that belongs to another request is
        /// refused by the hook rather than believed.
        id: String,
        cwd: String,
        command: String,
    },
    /// An agent hook asking which other worktrees hold `path` dirty before it
    /// lets an edit of it run. Answered on the connection like
    /// [`Request::GateCommand`], by the sink [`Primary::attach_collision`] put
    /// there: the app remembers the scan for a few seconds, so a burst of
    /// edits costs one set of `git status` reads instead of one each.
    CollisionScan {
        /// Echoed in the answer, as for [`Request::GateCommand`].
        id: String,
        /// The worktree the edit is in (absolute).
        repo: String,
        /// The edited file, relative to `repo`.
        path: String,
    },
    /// An agent asking for a browser session on a local dev server in the
    /// terminal dock of repository `repo` (`gitpulse_browser_open`). One-way,
    /// like [`Request::Open`]: the window opens the repository and the tab.
    Browse {
        /// The repository (absolute) whose dock gets the session.
        repo: String,
        /// A loopback `http`/`https` URL (`browser::policy`).
        url: String,
    },
    /// A `gitpulse-mcp` process asking for the git facets of
    /// `gitpulse_insights` (`worktrees`, `changes`, `collisions`) of `repo`,
    /// read-only. Answered on the connection like [`Request::CollisionScan`],
    /// by the sink [`Primary::attach_insights`] put there. An owner that
    /// predates this request refuses the unknown `kind` and the asker scans
    /// for itself; the protocol version is deliberately not bumped for it.
    InsightsRead {
        /// Echoed in the answer, as for [`Request::GateCommand`].
        id: String,
        /// The repository to read (absolute). The owner re-checks trust in it.
        repo: String,
    },
    /// An agent `SessionStart` hook running inside a GitPulse PTY reporting its
    /// authoritative host conversation id and optional artifact directory
    /// (such as Antigravity's `conversationId` and `artifactDirectoryPath`).
    AgentSessionMeta {
        terminal_id: String,
        agent: String,
        conversation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact_dir: Option<String>,
    },
    /// Reports a file or plan artifact an agent just modified inside a GitPulse PTY
    /// (`PostToolUse` -> `gitpulse-hook notify tool_finished`) so "Follow Agent"
    /// split panes live-open or refresh the active file/diff without polling.
    AgentTouchedFile {
        terminal_id: String,
        repo: String,
        path: String,
        artifact: bool,
    },
    /// An authenticated parent session orchestrating a scoped child terminal or
    /// requesting a terminal split file pane (`gitpulse_terminal_*` / `gitpulse-hook term`).
    TerminalOrchestrate {
        id: String,
        call: crate::terminal::orchestrate::OrchestrateCall,
    },
    /// A `gitpulse-mcp` process asking the running desktop owner to wake an
    /// idle hosted agent tab (`TerminalSession.svelte`), forward a peer turn to
    /// a Managed run (`managed_run::follow_up_with`), or spawn an unattended
    /// kickoff session (`gitpulse_kickoff_agent`). Answered on its connection
    /// within [`HANDLER_TIMEOUT`] under [`MAX_DELIVER_HANDLERS`].
    AgentDeliver {
        /// Echoed in the answer, as for [`Request::GateCommand`].
        id: String,
        /// The repository checkout (absolute). The owner re-checks trust in it.
        repo: String,
        /// Target peer identifier (or `"kickoff"` when `spawn` is set).
        peer_id: String,
        /// Persisted `agent_bus` message id (or kickoff request id).
        msg_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Asks the app owner to snapshot `refs/heads`, `refs/tags`, and
    /// `git stash create` under `refs/gitpulse/ops/<n>` before a gated agent
    /// git write proceeds; answered synchronously on the connection.
    ///
    /// The asker waits [`OP_RECORD_DEADLINE`] and then lets the write run; the
    /// app measures that budget from receipt and captures nothing after it.
    /// The fields below are the wire contract with every installed app: the
    /// enum refuses unknown fields, so a field added here would make a newer
    /// hook's request fail against an older app. See
    /// `the_record_git_op_request_keeps_the_fields_it_has_always_had`.
    RecordGitOp {
        id: String,
        cwd: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Asks the app owner to take a turn checkpoint of the worktree at `cwd`
    /// (`refs/gitpulse/turns/<key>/<stamp>`) at an agent turn boundary;
    /// answered synchronously on the connection like [`Request::RecordGitOp`].
    /// `event` is `turn_start` or `turn_end`. An owner that predates this
    /// request refuses the unknown `kind` and the hook reports "not captured";
    /// the protocol version is deliberately not bumped for it (see
    /// [`Request::InsightsRead`]), and an old hook never sends it.
    RecordTurnCheckpoint {
        id: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        event: String,
        /// A one-line label (what the turn ended on); redacted by the owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Reads the live Keep Awake snapshot (`AwakeSnapshot`) from the running app owner.
    AwakeStatus { id: String },
    /// Controls (`start` | `extend` | `end`) the running app owner's Keep Awake session.
    AwakeSession {
        id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_agents: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screen_awake: Option<bool>,
    },
}

impl Request {
    /// The id an answer must echo, for the requests that are answered on their
    /// own connection.
    fn answered_id(&self) -> Option<&str> {
        match self {
            Request::GateCommand { id, .. }
            | Request::CollisionScan { id, .. }
            | Request::InsightsRead { id, .. }
            | Request::TerminalOrchestrate { id, .. }
            | Request::AgentDeliver { id, .. }
            | Request::RecordGitOp { id, .. }
            | Request::RecordTurnCheckpoint { id, .. }
            | Request::AwakeStatus { id }
            | Request::AwakeSession { id, .. } => Some(id),
            _ => None,
        }
    }

    /// Bounds a frame from another process before anything acts on it. The
    /// sender is this user's own GitPulse, but a socket is a socket.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Request::Open { paths } => {
                if paths.is_empty() || paths.len() > MAX_PATHS {
                    return Err(format!(
                        "open names {} paths; 1..={MAX_PATHS} allowed",
                        paths.len()
                    ));
                }
                for path in paths {
                    if path.is_empty() || path.len() > MAX_PATH_BYTES {
                        return Err("open path is empty or too long".into());
                    }
                    if path.contains('\0') || !Path::new(path).is_absolute() {
                        return Err("open path must be absolute".into());
                    }
                }
                Ok(())
            }
            Request::Reveal => Ok(()),
            Request::Notification { id, .. } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("notification identity is empty, too long or not printable".into());
                }
                Ok(())
            }
            Request::GateCommand { id, cwd, command } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("gate request id is empty, too long or not printable".into());
                }
                if cwd.is_empty()
                    || cwd.len() > MAX_PATH_BYTES
                    || cwd.contains('\0')
                    || !Path::new(cwd).is_absolute()
                {
                    return Err("gate cwd must be an absolute path".into());
                }
                if command.is_empty() || command.len() > MAX_GATE_COMMAND_BYTES {
                    return Err("gate command is empty or too long".into());
                }
                Ok(())
            }
            Request::CollisionScan { id, repo, path } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("scan request id is empty, too long or not printable".into());
                }
                if repo.is_empty()
                    || repo.len() > MAX_PATH_BYTES
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("scan repository must be an absolute path".into());
                }
                if path.is_empty()
                    || path.len() > MAX_PATH_BYTES
                    || path.contains('\0')
                    || Path::new(path).is_absolute()
                {
                    return Err("scan path must be relative to its repository".into());
                }
                Ok(())
            }
            Request::Browse { repo, url } => {
                if repo.is_empty()
                    || repo.len() > MAX_PATH_BYTES
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("browse repository must be an absolute path".into());
                }
                if url.len() > crate::browser::MAX_URL_CHARS {
                    return Err("browse URL is too long".into());
                }
                crate::browser::policy::check_loopback(url)
                    .map(|_| ())
                    .map_err(|why| format!("browse URL refused: {why}"))
            }
            Request::InsightsRead { id, repo } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("insights request id is empty, too long or not printable".into());
                }
                if repo.is_empty()
                    || repo.len() > MAX_PATH_BYTES
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("insights repository must be an absolute path".into());
                }
                Ok(())
            }
            Request::AgentSessionMeta {
                terminal_id,
                agent,
                conversation_id,
                artifact_dir,
            } => {
                if !crate::alerts::bridge::valid_key(terminal_id) {
                    return Err("agent session terminal_id is invalid".into());
                }
                if !matches!(agent.as_str(), "agy" | "claude") {
                    return Err("agent session kind must be agy or claude".into());
                }
                if !crate::workbench::terminal_command::is_canonical_uuid(conversation_id) {
                    return Err("agent session conversation_id must be a canonical UUID".into());
                }
                if let Some(dir) = artifact_dir {
                    if dir.is_empty()
                        || dir.len() > MAX_PATH_BYTES
                        || dir.contains('\0')
                        || !Path::new(dir).is_absolute()
                    {
                        return Err("agent session artifact_dir must be an absolute path".into());
                    }
                }
                Ok(())
            }
            Request::AgentTouchedFile {
                terminal_id,
                repo,
                path,
                ..
            } => {
                if !crate::alerts::bridge::valid_key(terminal_id) {
                    return Err("touched-file terminal_id is invalid".into());
                }
                if repo.is_empty()
                    || repo.len() > MAX_PATH_BYTES
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("touched-file repository must be an absolute path".into());
                }
                if path.is_empty()
                    || path.len() > MAX_PATH_BYTES
                    || path.contains('\0')
                    || Path::new(path).is_absolute()
                {
                    return Err("touched-file path must be relative".into());
                }
                for component in Path::new(path).components() {
                    if !matches!(component, std::path::Component::Normal(_)) {
                        return Err(
                            "touched-file path must contain only normal relative segments".into(),
                        );
                    }
                }
                Ok(())
            }
            Request::TerminalOrchestrate { id, call } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("orchestrate request id is empty, too long or not printable".into());
                }
                call.validate()
            }
            Request::AgentDeliver {
                id,
                repo,
                peer_id,
                msg_id,
                spawn,
                provider,
                branch,
                prompt,
                task_id,
            } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("deliver request id is empty, too long or not printable".into());
                }
                if repo.is_empty()
                    || repo.len() > MAX_PATH_BYTES
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("deliver repository must be an absolute path".into());
                }
                if peer_id.is_empty()
                    || peer_id.len() > MAX_NATIVE_ID
                    || peer_id.chars().any(char::is_control)
                {
                    return Err("deliver peer_id is empty, too long or not printable".into());
                }
                if msg_id.is_empty()
                    || msg_id.len() > MAX_NATIVE_ID
                    || msg_id.chars().any(char::is_control)
                {
                    return Err("deliver msg_id is empty, too long or not printable".into());
                }
                if let Some(mode) = spawn.as_deref() {
                    if !matches!(mode, "terminal" | "managed") {
                        return Err("deliver spawn must be 'terminal' or 'managed'".into());
                    }
                }
                if let Some(p) = provider.as_deref() {
                    if !matches!(p, "claude" | "agy" | "codex") {
                        return Err("deliver provider must be claude, agy or codex".into());
                    }
                }
                if let Some(b) = branch.as_deref() {
                    if b.is_empty() || b.len() > MAX_NATIVE_ID || b.chars().any(char::is_control) {
                        return Err("deliver branch is empty, too long or not printable".into());
                    }
                }
                if let Some(p) = prompt.as_deref() {
                    if p.trim().is_empty() || p.len() > MAX_KICKOFF_PROMPT_BYTES || p.contains('\0')
                    {
                        return Err(
                            "deliver prompt is empty, contains NUL or exceeds 16 KiB".into()
                        );
                    }
                }
                if let Some(tid) = task_id.as_deref() {
                    if tid.is_empty()
                        || tid.len() > MAX_NATIVE_ID
                        || tid.chars().any(char::is_control)
                    {
                        return Err("deliver task_id is empty, too long or not printable".into());
                    }
                }
                Ok(())
            }
            Request::RecordGitOp {
                id,
                cwd,
                command,
                session_id,
                task_id,
            } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("op-record request id is empty, too long or not printable".into());
                }
                if cwd.is_empty()
                    || cwd.len() > MAX_PATH_BYTES
                    || cwd.contains('\0')
                    || !Path::new(cwd).is_absolute()
                {
                    return Err("op-record cwd must be an absolute path".into());
                }
                if command.is_empty() || command.len() > MAX_GATE_COMMAND_BYTES {
                    return Err("op-record command is empty or too long".into());
                }
                if let Some(sid) = session_id.as_deref() {
                    if sid.len() > MAX_NATIVE_ID || sid.chars().any(char::is_control) {
                        return Err("op-record session_id is too long or not printable".into());
                    }
                }
                if let Some(tid) = task_id.as_deref() {
                    if tid.len() > MAX_NATIVE_ID || tid.chars().any(char::is_control) {
                        return Err("op-record task_id is too long or not printable".into());
                    }
                }
                Ok(())
            }
            Request::RecordTurnCheckpoint {
                id,
                cwd,
                session_id,
                event,
                label,
            } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err("checkpoint request id is empty, too long or not printable".into());
                }
                if cwd.is_empty()
                    || cwd.len() > MAX_PATH_BYTES
                    || cwd.contains('\0')
                    || !Path::new(cwd).is_absolute()
                {
                    return Err("checkpoint cwd must be an absolute path".into());
                }
                if !matches!(event.as_str(), "turn_start" | "turn_end") {
                    return Err("checkpoint event must be turn_start or turn_end".into());
                }
                if let Some(sid) = session_id.as_deref() {
                    if sid.len() > MAX_NATIVE_ID || sid.chars().any(char::is_control) {
                        return Err("checkpoint session_id is too long or not printable".into());
                    }
                }
                if label
                    .as_deref()
                    .is_some_and(|l| l.len() > MAX_CHECKPOINT_LABEL_BYTES)
                {
                    return Err("checkpoint label is too long".into());
                }
                Ok(())
            }
            Request::AwakeStatus { id } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err(
                        "awake status request id is empty, too long or not printable".into(),
                    );
                }
                Ok(())
            }
            Request::AwakeSession {
                id,
                action,
                duration_secs,
                ..
            } => {
                if id.is_empty() || id.len() > MAX_NATIVE_ID || id.chars().any(char::is_control) {
                    return Err(
                        "awake session request id is empty, too long or not printable".into(),
                    );
                }
                if !matches!(action.as_str(), "start" | "extend" | "end") {
                    return Err("awake session action must be start, extend, or end".into());
                }
                if let Some(secs) = duration_secs {
                    if !(super::awake::model::MIN_DURATION_SECS
                        ..=super::awake::model::MAX_DURATION_SECS)
                        .contains(secs)
                    {
                        return Err(format!(
                            "awake duration_secs must be between {} and {}",
                            super::awake::model::MIN_DURATION_SECS,
                            super::awake::model::MAX_DURATION_SECS
                        ));
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    v: u32,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    v: u32,
    request: Request,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// The request's `id` and the verdict, for the one request that has an
    /// answer beyond "accepted".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply: Option<serde_json::Value>,
}

impl Ack {
    fn accepted() -> Self {
        Self {
            accepted: true,
            reason: None,
            id: None,
            reply: None,
        }
    }

    fn refused(reason: String) -> Self {
        Self {
            accepted: false,
            reason: Some(reason),
            id: None,
            reply: None,
        }
    }
}

/// Where the lock and the mailbox live for a profile directory.
#[derive(Debug, Clone)]
pub struct Paths {
    pub lock: PathBuf,
    pub socket: PathBuf,
}

impl Paths {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            lock: dir.join(LOCK_FILE),
            socket: dir.join(SOCKET_FILE),
        }
    }

    /// A socket path the kernel would truncate cannot be bound or reached. The
    /// lock still decides ownership; only forwarding is lost.
    fn socket_fits(&self) -> bool {
        transport::endpoint_fits(&self.socket)
    }
}

/// The outcome of [`claim`].
pub enum Claim {
    /// This process owns the profile. Keep it alive for the process lifetime:
    /// dropping it releases the lock.
    Primary(Primary),
    /// Another GitPulse owns the profile and is answering. Hand it the
    /// request with [`Secondary::forward`] and exit.
    Secondary(Secondary),
    /// Another GitPulse holds the lock but never answered within the deadline.
    /// Starting anyway is exactly the harm this module exists to prevent, so
    /// the launch gives up; `pid` is the holder's, for the log and for
    /// bringing it forward.
    Blocked { pid: Option<u32>, reason: String },
    /// The guard could not run at all (the profile directory is unwritable,
    /// say). Reported distinctly from `Primary` so that "unchecked" is never
    /// logged as "checked and alone".
    Unavailable(String),
}

/// Decides whether this process is the profile's GitPulse.
///
/// Returns within `deadline` plus one handshake in every case.
pub fn claim(dir: &Path, deadline: Duration) -> Claim {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Claim::Unavailable(format!("cannot create {}: {error}", dir.display()));
    }
    // Every launch must name the same socket, and the socket is bound only on
    // a path with no symlink in it (`local_socket`). Resolving the directory
    // once gives both, even when `$HOME` itself passes through a symlink.
    let dir = match dir.canonicalize() {
        Ok(dir) => dir,
        Err(error) => {
            return Claim::Unavailable(format!("cannot resolve {}: {error}", dir.display()))
        }
    };
    let paths = Paths::in_dir(&dir);
    let started = Instant::now();
    loop {
        let file = match open_lock(&paths.lock) {
            Ok(file) => file,
            Err(error) => {
                return Claim::Unavailable(format!("cannot open {}: {error}", paths.lock.display()))
            }
        };
        match try_lock(&file) {
            Ok(true) => {
                // The path may have been replaced between our open and our
                // lock; a lock on an inode nobody else can find decides nothing.
                if !same_file(&file, &paths.lock) {
                    if started.elapsed() >= deadline {
                        return Claim::Unavailable(format!(
                            "{} kept being replaced while it was locked",
                            paths.lock.display()
                        ));
                    }
                    continue;
                }
                // Holding the lock is one signal. A live answer on the mailbox
                // is the other, and it wins: it means the owner's lock file was
                // deleted from under it and we locked a fresh one.
                if paths.socket_fits() {
                    match Secondary::connect(&paths.socket) {
                        Ok(secondary) => return Claim::Secondary(secondary),
                        Err(Reach::Incompatible { pid, reason }) => {
                            return Claim::Blocked {
                                pid: Some(pid),
                                reason,
                            }
                        }
                        Err(Reach::Unreachable(_)) => {}
                    }
                }
                return Claim::Primary(Primary::start(file, paths));
            }
            Ok(false) => {
                if !paths.socket_fits() {
                    return Claim::Blocked {
                        pid: read_pid(&paths.lock),
                        reason: format!(
                            "the mailbox path {} is too long to reach",
                            paths.socket.display()
                        ),
                    };
                }
                match Secondary::connect(&paths.socket) {
                    Ok(secondary) => return Claim::Secondary(secondary),
                    Err(Reach::Incompatible { pid, reason }) => {
                        return Claim::Blocked {
                            pid: Some(pid),
                            reason,
                        }
                    }
                    Err(Reach::Unreachable(reason)) => {
                        if started.elapsed() >= deadline {
                            return Claim::Blocked {
                                pid: read_pid(&paths.lock),
                                reason,
                            };
                        }
                    }
                }
            }
            Err(error) => {
                return Claim::Unavailable(format!("cannot lock {}: {error}", paths.lock.display()))
            }
        }
        std::thread::sleep(RETRY);
    }
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    transport::open_lock(path)
}

/// `Ok(true)` locked, `Ok(false)` held elsewhere.
fn try_lock(file: &File) -> std::io::Result<bool> {
    transport::try_lock(file)
}

fn same_file(file: &File, path: &Path) -> bool {
    transport::same_file(file, path)
}

fn read_pid(lock: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(lock)
        .ok()?
        .take(32)
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok()
}

/// Reads one newline-terminated frame of at most [`MAX_FRAME`] bytes.
fn read_frame(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    let read = reader
        .take(MAX_FRAME as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|error| format!("read: {error}"))?;
    if read == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(if line.len() > MAX_FRAME {
            "frame exceeds its size limit".into()
        } else {
            "frame ended without a newline".into()
        });
    }
    line.pop();
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| "frame is not UTF-8".into())
}

fn write_frame(stream: &mut transport::Stream, value: &impl Serialize) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    stream
        .write_all(&bytes)
        .and_then(|()| stream.flush())
        .map_err(|error| format!("write: {error}"))
}

/// Whether an owner's refusal says it is busy (every slot it gives this kind of
/// request is taken) rather than unable: a busy owner is alive and answering,
/// so an asker falls back for this call and asks again on the next.
pub fn is_busy_refusal(reason: &str) -> bool {
    reason.ends_with(" is busy")
}

/// Only this user's processes may hand the owner work. The profile directory
/// is already private to the user; this holds if it is not. A peer whose uid
/// could not be read is refused.
pub fn peer_allowed(peer_uid: Option<u32>, own_uid: u32) -> bool {
    peer_uid == Some(own_uid)
}

/// Why [`Secondary::connect`] did not produce a usable connection.
enum Reach {
    /// Nobody answered: no owner yet, one starting, or one leaving.
    Unreachable(String),
    /// An owner answered, in a protocol this build cannot speak.
    Incompatible { pid: u32, reason: String },
}

/// A launch that found an owner answering, with the connection still open.
pub struct Secondary {
    stream: transport::Stream,
    reader: BufReader<transport::Stream>,
    pid: u32,
}

impl Secondary {
    fn connect(socket: &Path) -> Result<Self, Reach> {
        Self::connect_within(socket, HELLO_TIMEOUT)
    }

    /// [`Self::connect`] with a greeting deadline of the caller's choosing. A
    /// peer that is not this user is not an owner: the profile directory is
    /// private, so one that answers there is an impostor or a misconfiguration,
    /// and either way nothing may be handed to it.
    fn connect_within(socket: &Path, hello: Duration) -> Result<Self, Reach> {
        let unreachable = |error: String| Reach::Unreachable(error);
        let mut stream = transport::connect(socket, hello).map_err(unreachable)?;
        stream
            .set_timeouts(Some(hello))
            .map_err(|error| unreachable(format!("timeouts: {error}")))?;
        let mut reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|error| unreachable(error.to_string()))?,
        );
        let line = read_frame(&mut reader)
            .map_err(unreachable)?
            .ok_or_else(|| unreachable("the owner closed without a greeting".into()))?;
        let hello: Hello = serde_json::from_str(&line)
            .map_err(|error| unreachable(format!("greeting: {error}")))?;
        // An owner on another protocol version is still an owner: it answered.
        if hello.v != PROTOCOL {
            return Err(Reach::Incompatible {
                pid: hello.pid,
                reason: format!(
                    "owner {} speaks protocol {}, this launch {PROTOCOL}",
                    hello.pid, hello.v
                ),
            });
        }
        Ok(Self {
            stream,
            reader,
            pid: hello.pid,
        })
    }

    /// The owner's process id, from its greeting.
    pub fn owner_pid(&self) -> u32 {
        self.pid
    }

    /// Hands the owner `request`. The connection was opened by [`claim`] and is
    /// held while the caller works out what to send, which the owner allows
    /// for up to [`HANDLER_TIMEOUT`].
    pub fn forward(self, request: &Request) -> Result<(), String> {
        self.exchange(request, HANDLER_TIMEOUT).map(|_| ())
    }

    /// Asks the owner for a verdict on a command: the answer is the owner's
    /// reply to [`Request::GateCommand`], returned only when the owner echoed
    /// this request's id. Anything else — a refusal, a missing or foreign id, a
    /// missing reply — is an error, and the caller judges the command itself.
    pub fn gate(self, request: &Request, within: Duration) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::GateCommand { .. }) {
            return Err("not a gate request".into());
        }
        self.answered(request, within)
    }

    /// Asks the owner which worktrees hold a file dirty: the owner's reply to
    /// [`Request::CollisionScan`], on the same terms as [`Secondary::gate`] —
    /// only an answer that echoes this request's id and carries a reply counts,
    /// and anything else is an error the caller scans for itself on.
    pub fn collisions(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::CollisionScan { .. }) {
            return Err("not a scan request".into());
        }
        self.answered(request, within)
    }

    /// Asks the owner for the git facets of a repository: the owner's reply to
    /// [`Request::InsightsRead`], on the same terms as [`Secondary::gate`].
    pub fn insights(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::InsightsRead { .. }) {
            return Err("not an insights request".into());
        }
        self.answered(request, within)
    }

    /// Asks the owner to execute one Option A terminal orchestration call,
    /// waiting up to `call.reply_deadline()` and verifying the echoed `id`.
    pub fn orchestrate(
        self,
        id: &str,
        call: crate::terminal::orchestrate::OrchestrateCall,
    ) -> Result<serde_json::Value, String> {
        let within = call.reply_deadline();
        let request = Request::TerminalOrchestrate {
            id: id.to_owned(),
            call,
        };
        self.answered(&request, within)
    }

    /// Asks the owner to deliver an A2A peer message or spawn an unattended
    /// kickoff session: the owner's reply to [`Request::AgentDeliver`], on the
    /// same terms as [`Secondary::gate`].
    pub fn agent_deliver(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::AgentDeliver { .. }) {
            return Err("not an agent deliver request".into());
        }
        self.answered(request, within)
    }

    /// Asks the owner to snapshot refs and working-tree changes before a gated
    /// agent git write proceeds: the owner's reply to [`Request::RecordGitOp`].
    ///
    /// The failure says how far the exchange got ([`Reached`]), because only a
    /// request that was sent and then went unanswered leaves the app's
    /// snapshot outcome unknown. `sent` is set the moment the whole request is
    /// written, so a caller that abandons this call from outside (its own
    /// budget) still knows whether the request left.
    pub fn record_git_op(
        self,
        request: &Request,
        within: Duration,
        sent: &AtomicBool,
    ) -> Result<serde_json::Value, AskFailure> {
        if !matches!(request, Request::RecordGitOp { .. }) {
            return Err(AskFailure::not_sent("not an op-record request"));
        }
        let id = request.answered_id().ok_or_else(|| {
            AskFailure::not_sent("this request is not answered on its connection")
        })?;
        let ack = self.exchange_reaching(request, within, Some(sent))?;
        if ack.id.as_deref() != Some(id) {
            return Err(AskFailure::unanswered("the answer names another request"));
        }
        ack.reply
            .ok_or_else(|| AskFailure::unanswered("the answer carries no verdict"))
    }

    /// Asks the owner to take a turn checkpoint: the owner's reply to
    /// [`Request::RecordTurnCheckpoint`].
    pub fn record_turn_checkpoint(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::RecordTurnCheckpoint { .. }) {
            return Err("not a turn-checkpoint request".into());
        }
        self.answered(request, within)
    }

    /// Reads the live Keep Awake snapshot from the running app owner.
    pub fn awake_status(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::AwakeStatus { .. }) {
            return Err("not an awake-status request".into());
        }
        self.answered(request, within)
    }

    /// Runs a Keep Awake session mutation (`start` | `extend` | `end`) on the running app owner.
    pub fn awake_session(
        self,
        request: &Request,
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if !matches!(request, Request::AwakeSession { .. }) {
            return Err("not an awake-session request".into());
        }
        self.answered(request, within)
    }

    fn answered(self, request: &Request, within: Duration) -> Result<serde_json::Value, String> {
        let id = request
            .answered_id()
            .ok_or("this request is not answered on its connection")?;
        let ack = self.exchange(request, within)?;
        if ack.id.as_deref() != Some(id) {
            return Err("the answer names another request".into());
        }
        ack.reply
            .ok_or_else(|| "the answer carries no verdict".into())
    }

    fn exchange(self, request: &Request, within: Duration) -> Result<Ack, String> {
        self.exchange_reaching(request, within, None)
            .map_err(|failure| failure.why)
    }

    /// [`Self::exchange`] saying how far it got when it failed. `sent` is set
    /// right after the request is completely written.
    fn exchange_reaching(
        mut self,
        request: &Request,
        within: Duration,
        sent: Option<&AtomicBool>,
    ) -> Result<Ack, AskFailure> {
        request.validate().map_err(AskFailure::not_sent)?;
        self.stream
            .set_timeouts(Some(within))
            .map_err(|error| AskFailure::not_sent(format!("timeouts: {error}")))?;
        let envelope = Envelope {
            v: PROTOCOL,
            request: request.clone(),
        };
        let encoded = serde_json::to_vec(&envelope)
            .map_err(|error| AskFailure::not_sent(error.to_string()))?;
        if encoded.len() > MAX_FRAME {
            return Err(AskFailure::not_sent(format!(
                "request is {} bytes; frames carry {MAX_FRAME}",
                encoded.len()
            )));
        }
        // A frame cut short by a failed write has no newline, so the owner
        // reads it as no request at all: a failed write is "never sent".
        write_frame(&mut self.stream, &envelope).map_err(AskFailure::not_sent)?;
        if let Some(sent) = sent {
            sent.store(true, Ordering::Release);
        }
        let line = read_frame(&mut self.reader)
            .map_err(AskFailure::unanswered)?
            .ok_or_else(|| AskFailure::unanswered("the owner closed without an answer"))?;
        let ack: Ack = serde_json::from_str(&line)
            .map_err(|error| AskFailure::unanswered(format!("answer: {error}")))?;
        if ack.accepted {
            Ok(ack)
        } else {
            Err(AskFailure {
                reached: Reached::Refused,
                why: ack.reason.unwrap_or_else(|| "refused".into()),
            })
        }
    }
}

/// How far an exchange with the owner got before it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reached {
    /// The request was never completely written: the owner cannot have acted
    /// on it.
    NotSent,
    /// The owner read the request and answered that it refused it. A refusal
    /// is written before the request's work is attempted.
    Refused,
    /// The request was completely written and no usable answer came back: a
    /// timeout, a read error or an owner that closed. The owner may or may not
    /// have acted.
    SentUnanswered,
}

/// Why an exchange failed, and how far it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskFailure {
    pub reached: Reached,
    pub why: String,
}

impl AskFailure {
    pub fn not_sent(why: impl Into<String>) -> Self {
        Self {
            reached: Reached::NotSent,
            why: why.into(),
        }
    }

    fn unanswered(why: impl Into<String>) -> Self {
        Self {
            reached: Reached::SentUnanswered,
            why: why.into(),
        }
    }
}

/// How a hook reaches the running app: `dir` is the profile directory its
/// owner claimed. `None` when there is no owner to ask — the ordinary case when
/// GitPulse is closed, which is why this never claims anything.
pub fn reach_owner(dir: &Path, hello: Duration) -> Option<Secondary> {
    let paths = Paths::in_dir(&dir.canonicalize().ok()?);
    if !paths.socket_fits() {
        return None;
    }
    Secondary::connect_within(&paths.socket, hello).ok()
}

/// Judges one command for a hook: `(cwd, command)` to the verdict's JSON.
pub type GateSink = Arc<dyn Fn(&str, &str) -> Result<serde_json::Value, String> + Send + Sync>;

/// Scans for a hook: `(repo, path)` to the collision scan's JSON.
pub type ScanSink = GateSink;

/// Reads for an MCP process: `repo` to the insights facets' JSON.
pub type InsightsSink = Arc<dyn Fn(&str) -> Result<serde_json::Value, String> + Send + Sync>;

/// Executes an authenticated [`crate::terminal::orchestrate::OrchestrateCall`].
pub type OrchestrateSink = Arc<
    dyn Fn(crate::terminal::orchestrate::OrchestrateCall) -> Result<serde_json::Value, String>
        + Send
        + Sync,
>;
/// Delivers an A2A peer message or kickoff spawn for an MCP process.
pub type DeliverSink = Arc<dyn Fn(&Request) -> Result<serde_json::Value, String> + Send + Sync>;
/// Snapshots pre-op refs and `git stash create` under `refs/gitpulse/ops/<n>`.
/// The instant is no later than the moment the asker sent the request (the
/// owner takes it just before it greets the asker, who cannot send before it
/// has read the greeting): the asker waits a full [`OP_RECORD_DEADLINE`] from
/// its send, so a deadline counted from this instant never falls after the
/// asker gave up.
pub type OpRecordSink =
    Arc<dyn Fn(&Request, Instant) -> Result<serde_json::Value, String> + Send + Sync>;

/// Takes a turn checkpoint (`refs/gitpulse/turns/<key>/<stamp>`).
pub type TurnCheckpointSink =
    Arc<dyn Fn(&Request) -> Result<serde_json::Value, String> + Send + Sync>;

/// Reads live Keep Awake status for a secondary CLI or MCP process.
pub type AwakeStatusSink = Arc<dyn Fn() -> Result<serde_json::Value, String> + Send + Sync>;

/// Controls a Keep Awake session (`start` | `extend` | `end`) for a secondary CLI or MCP process.
pub type AwakeSessionSink =
    Arc<dyn Fn(&Request) -> Result<serde_json::Value, String> + Send + Sync>;

type Sink = Arc<dyn Fn(Request) + Send + Sync>;

#[derive(Default)]
struct Inbox {
    sink: Option<Sink>,
    queued: VecDeque<Request>,
}

struct Shared {
    closing: AtomicBool,
    active: AtomicUsize,
    gating: AtomicUsize,
    orchestrating: AtomicUsize,
    gate: Mutex<Option<GateSink>>,
    collision: Mutex<Option<ScanSink>>,
    insights: Mutex<Option<InsightsSink>>,
    deliver: Mutex<Option<DeliverSink>>,
    op_record: Mutex<Option<OpRecordSink>>,
    turn_checkpoint: Mutex<Option<TurnCheckpointSink>>,
    awake_status: Mutex<Option<AwakeStatusSink>>,
    awake_session: Mutex<Option<AwakeSessionSink>>,
    /// Insights reads in flight, a share of `gating` of their own.
    reading: AtomicUsize,
    orchestrate: Mutex<Option<OrchestrateSink>>,
    /// Agent deliveries in flight, a share of `gating` of their own.
    delivering: AtomicUsize,
    /// Turn checkpoint captures in flight, a share of `gating` of their own.
    checkpointing: AtomicUsize,
    inbox: Mutex<Inbox>,
    own_uid: u32,
    /// Times the accept loop's wait returned. An idle mailbox adds none.
    accept_wakes: AtomicU64,
    /// Set when the accept loop has ended.
    accept_exited: AtomicBool,
    /// Threads started to answer connections.
    handler_threads: AtomicUsize,
}

impl Shared {
    fn new(own_uid: u32) -> Self {
        Self {
            closing: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            gating: AtomicUsize::new(0),
            orchestrating: AtomicUsize::new(0),
            gate: Mutex::new(None),
            collision: Mutex::new(None),
            insights: Mutex::new(None),
            deliver: Mutex::new(None),
            op_record: Mutex::new(None),
            turn_checkpoint: Mutex::new(None),
            awake_status: Mutex::new(None),
            awake_session: Mutex::new(None),
            reading: AtomicUsize::new(0),
            orchestrate: Mutex::new(None),
            delivering: AtomicUsize::new(0),
            checkpointing: AtomicUsize::new(0),
            inbox: Mutex::new(Inbox::default()),
            own_uid,
            accept_wakes: AtomicU64::new(0),
            accept_exited: AtomicBool::new(false),
            handler_threads: AtomicUsize::new(0),
        }
    }
}

/// The profile's owner. Holds the lock for as long as it lives.
pub struct Primary {
    _lock: File,
    paths: Paths,
    /// The bound endpoint's identity, so shutdown removes only our own.
    endpoint_guard: Option<transport::EndpointGuard>,
    shared: Arc<Shared>,
    mailbox_error: Option<String>,
    /// What [`Self::shutdown`] notifies so the accept thread, which waits
    /// with no timeout, looks at `closing`.
    wake: Option<Arc<transport::WakeHandle>>,
}

impl Primary {
    fn start(mut lock: File, paths: Paths) -> Self {
        // The pid is read by the log of a launch that could not reach us, and
        // by profile migration: `tool_config::check_target_locks` exempts a
        // target lock whose owner pid is this process, so a migration run after
        // this claim relies on the pid being written here first. A failed write
        // leaves the lock held but unnamed, and the migration then refuses (the
        // lock looks foreign) rather than moving a profile another instance owns.
        let _ = lock
            .set_len(0)
            .and_then(|()| write!(lock, "{}", std::process::id()))
            .and_then(|()| lock.flush());
        let shared = Arc::new(Shared::new(transport::current_uid()));
        let mut primary = Self {
            _lock: lock,
            paths,
            endpoint_guard: None,
            shared,
            mailbox_error: None,
            wake: None,
        };
        if let Err(error) = primary.open_mailbox() {
            primary.mailbox_error = Some(error);
        }
        primary
    }

    fn open_mailbox(&mut self) -> Result<(), String> {
        let (listener, wake, guard) =
            transport::Listener::bind(&self.paths.socket, "single-instance mailbox")?;
        let wake = Arc::new(wake);
        self.endpoint_guard = Some(guard);
        let shared = self.shared.clone();
        let accept_wake = wake.clone();
        crate::supervisor::spawn_once("instance-mailbox", "single-instance mailbox", move || {
            accept_loop(listener, shared, &accept_wake)
        })
        .map_err(|error| format!("cannot start the mailbox: {error}"))?;
        self.wake = Some(wake);
        Ok(())
    }

    /// Why launches cannot reach this owner, when they cannot. The lock still
    /// holds them off; they just cannot say what they wanted.
    pub fn mailbox_error(&self) -> Option<&str> {
        self.mailbox_error.as_deref()
    }

    /// Where forwarded requests go from now on. Anything that arrived before
    /// this was queued, and is delivered here first, in arrival order.
    pub fn attach(&self, sink: impl Fn(Request) + Send + Sync + 'static) {
        let sink: Sink = Arc::new(sink);
        let queued = {
            let mut inbox = self
                .shared
                .inbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            inbox.sink = Some(sink.clone());
            std::mem::take(&mut inbox.queued)
        };
        for request in queued {
            sink(request);
        }
    }

    /// Where hooks' command verdicts are answered from now on. Until this is
    /// called a [`Request::GateCommand`] is refused, and its hook judges the
    /// command itself.
    pub fn attach_gate(&self, sink: GateSink) {
        *self
            .shared
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where hooks' collision scans are answered from now on. Until this is
    /// called a [`Request::CollisionScan`] is refused, and its hook scans the
    /// worktrees itself.
    pub fn attach_collision(&self, sink: ScanSink) {
        *self
            .shared
            .collision
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where MCP processes' insights reads are answered from now on. Until
    /// this is called a [`Request::InsightsRead`] is refused, and its asker
    /// scans the worktrees itself.
    pub fn attach_insights(&self, sink: InsightsSink) {
        *self
            .shared
            .insights
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where Option A terminal orchestration calls are answered from now on.
    pub fn attach_terminal_orchestrate(&self, sink: OrchestrateSink) {
        *self
            .shared
            .orchestrate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where MCP processes' A2A deliveries and kickoff spawns are answered once
    /// the Tauri `AppHandle` exists (`launch::attach`). Until this is called a
    /// [`Request::AgentDeliver`] is refused and the caller falls back to
    /// mailbox/bus hook-boundary delivery.
    pub fn attach_agent_deliver(&self, sink: DeliverSink) {
        *self
            .shared
            .deliver
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where pre-op agent git write snapshot requests ([`Request::RecordGitOp`])
    /// are answered.
    pub fn attach_op_recorder(&self, sink: OpRecordSink) {
        *self
            .shared
            .op_record
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where turn checkpoint requests ([`Request::RecordTurnCheckpoint`]) are
    /// answered. Until this is called they are refused.
    pub fn attach_turn_checkpointer(&self, sink: TurnCheckpointSink) {
        *self
            .shared
            .turn_checkpoint
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where Keep Awake status queries ([`Request::AwakeStatus`]) are answered.
    pub fn attach_awake_status(&self, sink: AwakeStatusSink) {
        *self
            .shared
            .awake_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Where Keep Awake session requests ([`Request::AwakeSession`]) are answered.
    pub fn attach_awake_session(&self, sink: AwakeSessionSink) {
        *self
            .shared
            .awake_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Stops answering and takes the mailbox down, keeping the lock. A launch
    /// from here on waits for the lock instead, which the kernel releases when
    /// this process is gone — so a relaunch during a slow quit becomes the next
    /// owner rather than handing its request to an owner that is leaving.
    pub fn shutdown(&self) {
        if self.shared.closing.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(wake) = &self.wake {
            wake.notify();
        }
        if let Some(guard) = &self.endpoint_guard {
            guard.cleanup(&self.paths.socket);
        }
    }
}

/// An owner that stops owning — a launch that deferred after winning the lock,
/// or a test — takes its mailbox down with it, so the next owner never meets a
/// socket nobody answers, and the accept thread ends when it is woken.
impl Drop for Primary {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The threads that answer connections. A connection used to start a thread,
/// and the owner is asked about as often as a hook fires; these are started on
/// demand, kept, and ended when the mailbox closes.
///
/// No more than [`MAX_HANDLERS`] + [`MAX_GATE_HANDLERS`] exist, which is the
/// most connections the accept loop admits at once (each holds a
/// [`HandlerSlot`] from admission until its job ends), so a connection is never
/// left waiting for a thread that cannot be started. The last job's thread
/// takes the next job from the queue, so one that has not yet gone back to
/// waiting when the next connection arrives still serves it.
struct HandlerPool {
    state: Mutex<PoolState>,
    ready: Condvar,
    shared: Arc<Shared>,
}

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct PoolState {
    jobs: VecDeque<Job>,
    /// Workers waiting for a job.
    idle: usize,
    workers: usize,
    closed: bool,
}

impl HandlerPool {
    const MAX_WORKERS: usize = MAX_HANDLERS + MAX_GATE_HANDLERS + MAX_ORCHESTRATE_HANDLERS;

    fn new(shared: Arc<Shared>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PoolState::default()),
            ready: Condvar::new(),
            shared,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        crate::supervisor::lock_or_recover(&self.state)
    }

    /// Queues `job` for a worker, starting one if none is free and the pool
    /// has room. On `Err` the job was dropped unrun, releasing whatever it held.
    fn submit(self: &Arc<Self>, job: Job) -> std::io::Result<()> {
        let mut state = self.lock();
        state.jobs.push_back(job);
        if state.idle >= state.jobs.len() || state.workers >= Self::MAX_WORKERS {
            drop(state);
            self.ready.notify_one();
            return Ok(());
        }
        state.workers += 1;
        drop(state);
        let pool = self.clone();
        let started = crate::supervisor::spawn_once(
            "instance-mailbox-conn",
            "single-instance mailbox",
            move || pool.work(),
        );
        match started {
            Ok(_) => {
                self.shared.handler_threads.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                let mut state = self.lock();
                state.workers -= 1;
                let job = state.jobs.pop_back();
                drop(state);
                drop(job);
                Err(error)
            }
        }
    }

    /// Ends every worker as it goes idle. Jobs already queued still run.
    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }

    fn work(&self) {
        let mut state = self.lock();
        loop {
            if let Some(job) = state.jobs.pop_front() {
                drop(state);
                // A panicking handler must neither end the worker nor leave
                // the mailbox without a record of it; its slot is released by
                // the job's own drop as it unwinds.
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                    Ok(()) => crate::supervisor::note_recovered("single-instance mailbox"),
                    Err(panic) => {
                        crate::supervisor::note_stopped("single-instance mailbox", &*panic);
                    }
                }
                state = self.lock();
                continue;
            }
            if state.closed {
                state.workers -= 1;
                return;
            }
            state.idle += 1;
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            state.idle -= 1;
        }
    }
}

fn accept_loop(
    mut listener: transport::Listener,
    shared: Arc<Shared>,
    wake: &transport::WakeHandle,
) {
    let pool = HandlerPool::new(shared.clone());
    let _exited = std::mem::DropGuard::new((shared.clone(), pool.clone()), |(shared, pool)| {
        pool.close();
        shared.accept_exited.store(true, Ordering::Release);
    });
    while !shared.closing.load(Ordering::Acquire) {
        let stream = match listener.accept_next(wake, &shared.closing, &shared.accept_wakes) {
            transport::AcceptOutcome::Stream(stream) => stream,
            transport::AcceptOutcome::Retry => continue,
            transport::AcceptOutcome::Closed => break,
            transport::AcceptOutcome::Error(error) => {
                log::warn!(target: "desktop", "instance mailbox accept failed: {error}");
                std::thread::sleep(RETRY);
                continue;
            }
        };
        if shared.active.fetch_add(1, Ordering::AcqRel) >= HandlerPool::MAX_WORKERS {
            shared.active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        // The slot is released by the guard's drop, so a handler that panics
        // gives it back like one that returns. Eight panics would otherwise
        // fill MAX_HANDLERS and silently drop every later relaunch.
        let slot = HandlerSlot(shared.clone());
        let submitted = pool.submit(Box::new(move || handle(stream, &slot.0)));
        if let Err(error) = submitted {
            // The job, and the slot it owned, were dropped by the failed
            // start, which released the count already.
            log::warn!(target: "desktop", "instance mailbox could not answer a launch: {error}");
        }
    }
}

/// One of the [`MAX_HANDLERS`] mailbox slots, released on drop.
struct HandlerSlot(Arc<Shared>);

impl Drop for HandlerSlot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle(mut stream: transport::Stream, shared: &Shared) {
    if let Err(ended) = answer(&mut stream, shared) {
        let (level, line) = ended.log_line();
        log::log!(target: "desktop", level, "{line}");
    }
}

/// How a conversation ended when it did not serve its peer.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// The peer connected, never sent a byte and left. Hooks do this to ask
    /// whether the owner is alive, many times an hour; nothing was refused
    /// because nothing was asked.
    Probe(String),
    /// Everything else, including a peer that sent part of a frame, a
    /// stranger's uid, and a peer that stalled while still connected.
    Refused(String),
    /// A read-only ask (a gate verdict, a collision scan, an insights read)
    /// whose asker left on its own deadline before the answer was written. The
    /// asker has already fallen back to working it out itself, by design, so
    /// nothing was refused; the line keeps what was late and by how much.
    Unheard(String),
}

impl Ended {
    /// The level and line this ending is logged with. A probe is routine and
    /// is not a warning; a refusal is, and keeps the line it has always had.
    fn log_line(&self) -> (log::Level, String) {
        match self {
            Self::Probe(reason) => (
                log::Level::Debug,
                format!("instance mailbox probe left before its first frame: {reason}"),
            ),
            Self::Refused(reason) => (
                log::Level::Warn,
                format!("instance mailbox refused a launch: {reason}"),
            ),
            Self::Unheard(reason) => (log::Level::Info, format!("instance mailbox: {reason}")),
        }
    }

    /// A failure answering an asked request (`what`, read since `started`).
    /// [`Unheard`] only for a `read_only` ask whose asker is provably gone:
    /// one that acts (a delivery, an orchestration, an op record) has already
    /// done so when its ack cannot be written, and its asker does not know, so
    /// that stays a refusal. Either way the line says what and how long.
    ///
    /// [`Unheard`]: Ended::Unheard
    fn after_ask(
        stream: &transport::Stream,
        what: &str,
        read_only: bool,
        started: Instant,
        reason: String,
    ) -> Self {
        let ms = started.elapsed().as_millis();
        if read_only && stream.peer_hung_up_silently() {
            Self::Unheard(format!(
                "the asker of {what} left before its answer, {ms} ms after asking: {reason}"
            ))
        } else {
            Self::Refused(format!("{what}, {ms} ms after asking: {reason}"))
        }
    }

    /// A failure writing the answer to the op log. Its asker (a git write's
    /// hook) waits [`OP_RECORD_DEADLINE`], lets the write run and leaves, by
    /// design, so a snapshot that finishes after that is delivered to nobody. The
    /// snapshot itself was taken, which is all the asker ever needed from the
    /// owner, so that is not a refusal. Unlike [`Ended::after_ask`] this does
    /// not insist the ask was read-only, because the answer is the only thing
    /// the asker could have missed; unlike a delivery, nothing it acted on
    /// depends on the asker hearing back.
    ///
    /// [`Unheard`] needs both signals: the write failed the way a departed peer
    /// makes it fail, and the socket reads as hung up with nothing queued. An
    /// error on a peer that is still connected stays a refusal.
    ///
    /// [`Unheard`]: Ended::Unheard
    fn after_op_record(stream: &transport::Stream, started: Instant, reason: String) -> Self {
        let ms = started.elapsed().as_millis();
        if write_says_peer_left(&reason) && stream.peer_hung_up_silently() {
            Self::Unheard(format!(
                "the asker of the op log left before its answer, {ms} ms after asking: {reason}"
            ))
        } else {
            Self::Refused(format!("the op log, {ms} ms after asking: {reason}"))
        }
    }

    /// A failure with nothing of the peer's first frame read: a [`Probe`]
    /// only if the peer is provably gone and sent nothing. When that cannot be
    /// established it is a refusal, so an unexplained failure stays loud.
    ///
    /// [`Probe`]: Ended::Probe
    fn before_first_frame(stream: &transport::Stream, reason: String) -> Self {
        if stream.peer_hung_up_silently() {
            Self::Probe(reason)
        } else {
            Self::Refused(reason)
        }
    }
}

/// Whether a failed write's `reason` (as [`write_frame`] words it) is one a
/// peer that closed its end causes: a broken pipe, a reset, or a socket that is
/// no longer connected. Read from the `os error` number rather than the text,
/// which differs between macOS, Linux, and Windows. A timeout is a peer that is
/// still there and slow, and anything else is ours, so those are not this.
fn write_says_peer_left(reason: &str) -> bool {
    transport::write_says_peer_left(reason)
}

impl From<String> for Ended {
    fn from(reason: String) -> Self {
        Self::Refused(reason)
    }
}

fn answer(stream: &mut transport::Stream, shared: &Shared) -> Result<(), Ended> {
    if let Err(error) = stream.prepare_server_stream(HANDLER_TIMEOUT) {
        return Err(Ended::before_first_frame(
            stream,
            format!("socket setup: {error}"),
        ));
    }
    if let Err(reason) = stream.verify_peer(shared.own_uid) {
        return Err(Ended::Refused(reason));
    }
    if shared.closing.load(Ordering::Acquire) {
        return Ok(());
    }
    // The asker cannot send its request before it has read this `Hello`, so
    // this instant is no later than the moment it sent. The op-record budget
    // runs from here and not from when the request was read and parsed: the
    // asker's own wait runs a full `OP_RECORD_DEADLINE` from its send, so an
    // app deadline measured from any instant at or before the send can never
    // fall after the asker has given up, however slow this accept was.
    let before_hello = Instant::now();
    write_frame(
        stream,
        &Hello {
            v: PROTOCOL,
            pid: std::process::id(),
        },
    )
    .map_err(|reason| Ended::before_first_frame(stream, reason))?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
    // A launch that only wanted to know whether we are alive closes here. An
    // error with nothing buffered is also before the first frame; once a byte
    // is buffered, anything that goes wrong is a frame cut short.
    match reader.fill_buf() {
        Ok([]) => return Ok(()),
        Ok(_) => {}
        Err(error) => {
            return Err(Ended::before_first_frame(stream, format!("read: {error}")));
        }
    }
    let Some(line) = read_frame(&mut reader)? else {
        return Ok(());
    };
    let request = serde_json::from_str::<Envelope>(&line)
        .map_err(|error| format!("malformed request: {error}"))
        .and_then(|envelope| {
            if envelope.v != PROTOCOL {
                return Err(format!("protocol {} is not {PROTOCOL}", envelope.v));
            }
            envelope.request.validate()?;
            Ok(envelope.request)
        });
    let request = match request {
        Ok(request) => request,
        Err(reason) => {
            write_frame(stream, &Ack::refused(reason.clone()))?;
            return Err(Ended::Refused(reason));
        }
    };
    // An asked request's failure is the answer's write, or (vanishingly) its
    // encoding: `after_ask` names the request and the time it took.
    let started = Instant::now();
    if let Request::GateCommand { id, cwd, command } = &request {
        return answer_gate(stream, shared, id, cwd, command)
            .map_err(|reason| Ended::after_ask(stream, "the gate", true, started, reason));
    }
    if let Request::CollisionScan { id, repo, path } = &request {
        return answer_scan(stream, shared, id, repo, path).map_err(|reason| {
            Ended::after_ask(stream, "the collision scan", true, started, reason)
        });
    }
    if let Request::InsightsRead { id, repo } = &request {
        return answer_insights(stream, shared, id, repo).map_err(|reason| {
            Ended::after_ask(stream, "the insights read", true, started, reason)
        });
    }
    if let Request::TerminalOrchestrate { id, call } = request {
        return answer_orchestrate(stream, shared, &id, call).map_err(|reason| {
            Ended::after_ask(stream, "the terminal orchestration", false, started, reason)
        });
    }
    if let Request::AgentDeliver { id, .. } = &request {
        return answer_agent_deliver(stream, shared, id, &request).map_err(|reason| {
            Ended::after_ask(stream, "the agent delivery", false, started, reason)
        });
    }
    if let Request::RecordGitOp { id, .. } = &request {
        return answer_op_record(stream, shared, id, &request, before_hello)
            .map_err(|reason| Ended::after_op_record(stream, started, reason));
    }
    if let Request::RecordTurnCheckpoint { id, .. } = &request {
        return answer_turn_checkpoint(stream, shared, id, &request).map_err(|reason| {
            Ended::after_ask(stream, "the turn checkpoint", true, started, reason)
        });
    }
    if let Request::AwakeStatus { id } = &request {
        return answer_awake_status(stream, shared, id).map_err(|reason| {
            Ended::after_ask(stream, "the awake status read", true, started, reason)
        });
    }
    if let Request::AwakeSession { id, .. } = &request {
        return answer_awake_session(stream, shared, id, &request).map_err(|reason| {
            Ended::after_ask(stream, "the awake session request", false, started, reason)
        });
    }
    let verdict = admit(shared, request);
    let ack = match &verdict {
        Ok(_) => Ack::accepted(),
        Err(reason) => Ack::refused(reason.clone()),
    };
    write_frame(stream, &ack)?;
    match verdict {
        Ok(Some((sink, request))) => {
            sink(request);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(reason) => Err(Ended::Refused(reason)),
    }
}

/// Answers a hook's [`Request::GateCommand`] on its connection. The sink's
/// error is a refusal, not a verdict: the hook reads it as "judge this
/// yourself", which is the path that has always decided.
fn answer_gate(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    cwd: &str,
    command: &str,
) -> Result<(), String> {
    answer_asked(stream, shared, id, "the gate", true, || {
        attached(&shared.gate, "the gate")?(cwd, command)
    })
}

/// Answers a hook's [`Request::CollisionScan`] on its connection, on the same
/// terms as [`answer_gate`]: an error is a refusal the hook scans past, never
/// an answer. Counted against the same [`MAX_GATE_HANDLERS`], so hook traffic
/// of either kind cannot use up the handlers a relaunch needs.
fn answer_scan(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    repo: &str,
    path: &str,
) -> Result<(), String> {
    answer_asked(stream, shared, id, "the collision scan", true, || {
        attached(&shared.collision, "the collision scan")?(repo, path)
    })
}

/// Answers an MCP process's [`Request::InsightsRead`] on its connection, on
/// the same terms as [`answer_scan`], plus a share of its own: at most
/// [`MAX_INSIGHTS_HANDLERS`] reads at once, so the many MCP processes of many
/// agent sessions cannot fill the [`MAX_GATE_HANDLERS`] slots the edit hooks
/// need. One past it is answered "busy" and its asker reads for itself.
fn answer_insights(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    repo: &str,
) -> Result<(), String> {
    let reading = ReadSlot::take(shared);
    answer_asked(stream, shared, id, "the insights read", true, || {
        if reading.is_none() {
            return Err("the insights read is busy".to_string());
        }
        attached(&shared.insights, "the insights read")?(repo)
    })
}

fn answer_agent_deliver(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    request: &Request,
) -> Result<(), String> {
    let delivering = DeliverSlot::take(shared);
    answer_asked(stream, shared, id, "the agent delivery", false, || {
        if delivering.is_none() {
            return Err("the agent delivery is busy".to_string());
        }
        attached(&shared.deliver, "the agent delivery")?(request)
    })
}

fn answer_op_record(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    request: &Request,
    not_after_send: Instant,
) -> Result<(), String> {
    answer_asked(stream, shared, id, "the op log", false, || {
        attached(&shared.op_record, "the op log")?(request, not_after_send)
    })
}

fn answer_turn_checkpoint(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    request: &Request,
) -> Result<(), String> {
    let capturing = CheckpointSlot::take(shared);
    answer_asked(stream, shared, id, "the turn checkpoint", false, || {
        if capturing.is_none() {
            return Err("the turn checkpoint is busy".to_string());
        }
        attached(&shared.turn_checkpoint, "the turn checkpoint")?(request)
    })
}

fn answer_awake_status(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
) -> Result<(), String> {
    answer_asked(stream, shared, id, "the awake status read", true, || {
        attached(&shared.awake_status, "the awake status read")?()
    })
}

fn answer_awake_session(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    request: &Request,
) -> Result<(), String> {
    answer_asked(
        stream,
        shared,
        id,
        "the awake session request",
        false,
        || attached(&shared.awake_session, "the awake session request")?(request),
    )
}

/// One of the [`MAX_CHECKPOINT_HANDLERS`] turn checkpoints in flight, released
/// on drop.
struct CheckpointSlot<'a>(&'a Shared);

impl<'a> CheckpointSlot<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        if shared.checkpointing.fetch_add(1, Ordering::AcqRel) >= MAX_CHECKPOINT_HANDLERS {
            shared.checkpointing.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for CheckpointSlot<'_> {
    fn drop(&mut self) {
        self.0.checkpointing.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The sink in `slot`, cloned out so its lock is not held while the answer is
/// worked out.
fn attached<T: Clone>(slot: &Mutex<Option<T>>, name: &str) -> Result<T, String> {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .ok_or_else(|| format!("{name} is not attached"))
}

/// What a read-only ask reports when its asker had already hung up by the time
/// the owner got to it: [`Ended::after_ask`] reads it as the asker leaving.
const ASKER_GONE: &str =
    "the asker hung up before its answer was started, so no answer was worked out";

/// What a read-only ask reports when its asker hung up while the answer was
/// being worked out: [`Ended::after_ask`] reads it as the asker leaving.
const ASKER_LEFT_MIDWAY: &str =
    "the asker hung up while its answer was being worked out, so the rest of it was not";

/// How often the owner looks at an asker's socket while its answer is worked
/// out. One non-blocking `recv` per look, for at most [`MAX_GATE_HANDLERS`]
/// asks at once, and the longest an abandoned computation can run on is this
/// plus the git child it is in the middle of, which the runner stops.
const ASKER_WATCH_INTERVAL: Duration = Duration::from_millis(25);

#[cfg(test)]
thread_local! {
    /// Test observer: when set on a handler thread, the asker watch started for
    /// that thread's ask adds one per look at the socket, so a test waits on
    /// the watch having looked rather than on a sleep.
    static ASKER_WATCH_LOOKS: std::cell::RefCell<Option<Arc<AtomicUsize>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `call` for an abandonable ask, and stops it at its next safe point if
/// the asker hangs up while it runs.
///
/// The sinks (the gate, the scan, the insights read) are fixed closures with no
/// parameter to carry a cancellation, and their git reads already take one from
/// the thread they run on: [`read_cancel`] is the scope `git_cli` checks
/// before every spawn and polls while a child runs, so the kill is the runner's
/// one kill, a SIGTERM and a grace. So the flag is put in force on this thread
/// for the length of `call`, and a watcher sets it when the socket reads as
/// hung up with nothing queued. Nothing further is spawned for that ask, and
/// the child in flight is stopped. The flag is thread-local, so a sink that
/// hands its work to another thread carries it across with
/// [`read_cancel::CallerScope`] (the scan's pool and scoped threads and the
/// insights read's own thread do); a hand-off that does not capture it runs on
/// under no flag, as it did before.
///
/// An ask whose asker left is reported as [`ASKER_LEFT_MIDWAY`] even if
/// `call` finished first: the asker is not there to hear it, and what was
/// computed after it left may be partial. Anything that stops the watch from
/// running (no thread, no second descriptor) leaves the ask to run as it always
/// did, never to fail.
///
/// [`read_cancel`]: crate::engine::process::read_cancel
fn call_while_asker_stays(
    stream: &transport::Stream,
    call: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    use crate::engine::process::read_cancel;

    let Ok(watched) = stream.try_clone() else {
        return call();
    };
    let cancel = read_cancel::ReadCancel::new();
    let finished = Arc::new(AtomicBool::new(false));
    // One watcher per ask, started once and never restarted: a restart after a
    // panic would watch an ask that is already over. The supervisor records a
    // panic instead of losing it.
    let watch = {
        let (finished, cancel) = (Arc::clone(&finished), cancel.clone());
        #[cfg(test)]
        let looks = ASKER_WATCH_LOOKS.with(|slot| slot.borrow().clone());
        crate::supervisor::spawn_once("asker-watch", "asker watch", move || {
            while !finished.load(Ordering::Acquire) {
                #[cfg(test)]
                if let Some(looks) = &looks {
                    looks.fetch_add(1, Ordering::Release);
                }
                if watched.peer_hung_up_silently() {
                    cancel.cancel();
                    return;
                }
                std::thread::park_timeout(ASKER_WATCH_INTERVAL);
            }
        })
    };
    let outcome = {
        let _in_force = read_cancel::enter(watch.is_ok().then_some(&cancel));
        call()
    };
    finished.store(true, Ordering::Release);
    if let Ok(watch) = watch {
        watch.thread().unpark();
        // Ends within one poll, so the ask never leaves its watcher behind.
        let _ = watch.join();
    }
    if cancel.is_cancelled() {
        return Err(ASKER_LEFT_MIDWAY.to_string());
    }
    outcome
}

/// Runs `call` for a request answered on its own connection, and writes its
/// reply, or its error as a refusal. A reply that would not fit one frame is a
/// refusal too: the asker reads it at once and reads for itself, instead of
/// waiting out its deadline on a frame it cannot take.
///
/// `abandonable` is for an ask whose asker works the answer out itself when it
/// gives up (a gate verdict, a collision scan, an insights read). Such an ask
/// is not started once the socket reads as hung up with nothing queued, because
/// the answer would be computed for nobody and again by the asker, which is
/// what drained the git spawn budget under load. The check is `recv` with
/// `MSG_PEEK`: only an end-of-file or a reset says the asker is gone, and
/// anything else, including a failure of the check itself, computes the answer
/// as it always did. An ask that acts for the world (a delivery, an op record,
/// a checkpoint) is never abandonable: its work is not for the asker's ears.
fn answer_asked(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    name: &str,
    abandonable: bool,
    call: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<(), String> {
    let slot = GateSlot::take(shared);
    let outcome = if shared.closing.load(Ordering::Acquire) {
        Err("Waylode is quitting".to_string())
    } else if slot.is_none() {
        Err(format!("{name} is busy"))
    } else if abandonable && stream.peer_hung_up_silently() {
        return Err(ASKER_GONE.to_string());
    } else if abandonable {
        call_while_asker_stays(stream, call)
    } else {
        call()
    };
    let ack = match outcome {
        Ok(reply) => Ack {
            accepted: true,
            reason: None,
            id: Some(id.to_string()),
            reply: Some(reply),
        },
        Err(reason) => Ack::refused(reason),
    };
    let encoded = serde_json::to_vec(&ack).map_err(|error| error.to_string())?;
    if encoded.len() >= MAX_FRAME {
        return write_frame(
            stream,
            &Ack::refused(format!("{name}: the answer is {} bytes", encoded.len())),
        );
    }
    write_frame(stream, &ack)
}

/// One of the [`MAX_INSIGHTS_HANDLERS`] insights reads in flight, released on
/// drop.
struct ReadSlot<'a>(&'a Shared);

impl<'a> ReadSlot<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        if shared.reading.fetch_add(1, Ordering::AcqRel) >= MAX_INSIGHTS_HANDLERS {
            shared.reading.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for ReadSlot<'_> {
    fn drop(&mut self) {
        self.0.reading.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One of the [`MAX_DELIVER_HANDLERS`] agent deliveries in flight, released on
/// drop.
struct DeliverSlot<'a>(&'a Shared);

impl<'a> DeliverSlot<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        if shared.delivering.fetch_add(1, Ordering::AcqRel) >= MAX_DELIVER_HANDLERS {
            shared.delivering.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for DeliverSlot<'_> {
    fn drop(&mut self) {
        self.0.delivering.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One of the [`MAX_GATE_HANDLERS`] verdicts in flight, released on drop.
struct GateSlot<'a>(&'a Shared);

impl<'a> GateSlot<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        if shared.gating.fetch_add(1, Ordering::AcqRel) >= MAX_GATE_HANDLERS {
            shared.gating.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for GateSlot<'_> {
    fn drop(&mut self) {
        self.0.gating.fetch_sub(1, Ordering::AcqRel);
    }
}

fn answer_orchestrate(
    stream: &mut transport::Stream,
    shared: &Shared,
    id: &str,
    call: crate::terminal::orchestrate::OrchestrateCall,
) -> Result<(), String> {
    let slot = OrchestrateSlot::take(shared);
    let sink = shared
        .orchestrate
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let abandonable = matches!(
        call,
        crate::terminal::orchestrate::OrchestrateCall::Wait { .. }
            | crate::terminal::orchestrate::OrchestrateCall::Read { .. }
            | crate::terminal::orchestrate::OrchestrateCall::List { .. }
    );
    let outcome = if shared.closing.load(Ordering::Acquire) {
        Err("Waylode is quitting".to_string())
    } else if slot.is_none() {
        Err("terminal orchestration is busy".to_string())
    } else if abandonable && stream.peer_hung_up_silently() {
        return Err(ASKER_GONE.to_string());
    } else {
        match sink {
            Some(sink) if abandonable => call_while_asker_stays(stream, || sink(call)),
            Some(sink) => sink(call),
            None => Err("terminal orchestration is not attached".to_string()),
        }
    };
    let mut ack = match outcome {
        Ok(reply) => Ack {
            accepted: true,
            reason: None,
            id: Some(id.to_string()),
            reply: Some(reply),
        },
        Err(reason) => Ack::refused(reason),
    };
    let encoded = serde_json::to_vec(&ack).map_err(|error| error.to_string())?;
    if encoded.len() >= MAX_FRAME {
        if let Some(serde_json::Value::Object(map)) = ack.reply.as_mut() {
            if let Some(serde_json::Value::String(text)) = map.get_mut("text") {
                let excess = encoded.len().saturating_sub(MAX_FRAME) + 2048;
                let keep = text.len().saturating_sub(excess);
                let mut cut = text.len().saturating_sub(keep);
                while cut < text.len() && !text.is_char_boundary(cut) {
                    cut += 1;
                }
                *text = text[cut..].to_string();
                map.insert("truncated".to_string(), serde_json::Value::Bool(true));
                let reencoded = serde_json::to_vec(&ack).map_err(|error| error.to_string())?;
                if reencoded.len() < MAX_FRAME {
                    return write_frame(stream, &ack);
                }
            }
        }
        return write_frame(
            stream,
            &Ack::refused(format!(
                "terminal orchestration: reply is {} bytes (limit {MAX_FRAME})",
                encoded.len()
            )),
        );
    }
    write_frame(stream, &ack)
}

struct OrchestrateSlot<'a>(&'a Shared);

impl<'a> OrchestrateSlot<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        if shared.orchestrating.fetch_add(1, Ordering::AcqRel) >= MAX_ORCHESTRATE_HANDLERS {
            shared.orchestrating.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for OrchestrateSlot<'_> {
    fn drop(&mut self) {
        self.0.orchestrating.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Queues `request`, or returns the sink to deliver it to once acknowledged.
fn admit(shared: &Shared, request: Request) -> Result<Option<(Sink, Request)>, String> {
    let mut inbox = shared.inbox.lock().unwrap_or_else(PoisonError::into_inner);
    if shared.closing.load(Ordering::Acquire) {
        return Err("Waylode is quitting".into());
    }
    if let Some(sink) = &inbox.sink {
        return Ok(Some((sink.clone(), request)));
    }
    if inbox.queued.len() >= MAX_QUEUED {
        return Err("Waylode is still starting and its queue is full".into());
    }
    inbox.queued.push_back(request);
    Ok(None)
}

pub(crate) mod transport {
    use std::fs::{File, OpenOptions};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::time::Duration;

    pub enum AcceptOutcome {
        Stream(Stream),
        Retry,
        Closed,
        Error(String),
    }

    pub enum ConnectError {
        Absent,
        Other(String),
    }

    #[cfg(unix)]
    mod platform {
        use super::*;
        use std::io::{ErrorKind, Read, Write};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        use std::os::unix::io::AsRawFd;
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::sync::atomic::Ordering;

        use crate::local_socket::Wake;

        pub struct Stream(UnixStream);

        impl Stream {
            #[cfg(test)]
            pub fn from_unix(stream: UnixStream) -> Self {
                Self(stream)
            }

            pub fn try_clone(&self) -> std::io::Result<Self> {
                self.0.try_clone().map(Self)
            }

            pub fn set_timeouts(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
                self.0
                    .set_read_timeout(timeout)
                    .and_then(|()| self.0.set_write_timeout(timeout))
            }

            pub fn prepare_server_stream(&mut self, timeout: Duration) -> std::io::Result<()> {
                // Inherited from the non-blocking listener on the BSDs.
                self.0
                    .set_nonblocking(false)
                    .and_then(|()| self.0.set_read_timeout(Some(timeout)))
                    .and_then(|()| self.0.set_write_timeout(Some(timeout)))
            }

            pub fn verify_peer(&self, own_uid: u32) -> Result<(), String> {
                let uid = crate::local_socket::peer_uid(&self.0);
                if !super::super::peer_allowed(uid, own_uid) {
                    return Err(format!("connection from uid {uid:?}"));
                }
                Ok(())
            }

            pub fn peer_hung_up_silently(&self) -> bool {
                crate::local_socket::peer_hung_up_silently(&self.0)
            }
        }

        impl Read for Stream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }

        impl Write for Stream {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.write(buf)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                self.0.flush()
            }
        }

        pub struct WakeHandle(Wake);

        impl WakeHandle {
            pub fn notify(&self) {
                self.0.notify();
            }
        }

        pub struct EndpointGuard {
            socket_identity: (u64, u64),
        }

        impl EndpointGuard {
            pub fn cleanup(&self, socket_path: &Path) {
                let ours = std::fs::symlink_metadata(socket_path)
                    .ok()
                    .map(|meta| (meta.dev(), meta.ino()));
                if ours == Some(self.socket_identity) {
                    let _ = std::fs::remove_file(socket_path);
                }
            }
        }

        pub struct Listener(UnixListener);

        impl Listener {
            pub fn bind(
                socket_path: &Path,
                what: &str,
            ) -> Result<(Self, WakeHandle, EndpointGuard), String> {
                let wake = Wake::new()
                    .map_err(|error| format!("cannot create the mailbox wake pipe: {error}"))?;
                let listener = crate::local_socket::bind_private(socket_path, what)?;
                let meta = std::fs::metadata(socket_path)
                    .map_err(|error| format!("mailbox vanished: {error}"))?;
                Ok((
                    Self(listener),
                    WakeHandle(wake),
                    EndpointGuard {
                        socket_identity: (meta.dev(), meta.ino()),
                    },
                ))
            }

            pub fn accept_next(
                &mut self,
                wake: &WakeHandle,
                closing: &AtomicBool,
                accept_wakes: &AtomicU64,
            ) -> AcceptOutcome {
                let ready = crate::local_socket::wait_readable_or_woken(
                    self.0.as_raw_fd(),
                    wake.0.reader_fd(),
                );
                accept_wakes.fetch_add(1, Ordering::Relaxed);
                if ready.woken {
                    wake.0.drain();
                }
                if closing.load(Ordering::Acquire) {
                    return AcceptOutcome::Closed;
                }
                if !ready.listener {
                    return AcceptOutcome::Retry;
                }
                let accepted = crate::procguard::with_inheritance_lock(|| self.0.accept());
                match accepted {
                    Ok((stream, _)) => AcceptOutcome::Stream(Stream(stream)),
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::WouldBlock | ErrorKind::Interrupted
                        ) =>
                    {
                        AcceptOutcome::Retry
                    }
                    Err(error) => AcceptOutcome::Error(error.to_string()),
                }
            }
        }

        pub fn connect_checked(
            socket_path: &Path,
            _timeout: Duration,
        ) -> Result<Stream, ConnectError> {
            let stream = match UnixStream::connect(socket_path) {
                Ok(stream) => stream,
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound
                            | ErrorKind::ConnectionRefused
                            | ErrorKind::InvalidInput
                    ) =>
                {
                    return Err(ConnectError::Absent);
                }
                Err(error) => return Err(ConnectError::Other(format!("connect: {error}"))),
            };
            // SAFETY: `getuid` reads this process's real user id and cannot fail.
            let own_uid = unsafe { libc::getuid() };
            let peer = crate::local_socket::peer_uid(&stream);
            if !super::super::peer_allowed(peer, own_uid) {
                return Err(ConnectError::Other(format!(
                    "the owner is uid {peer:?}, not this user"
                )));
            }
            Ok(Stream(stream))
        }

        pub fn connect(socket_path: &Path, timeout: Duration) -> Result<Stream, String> {
            connect_checked(socket_path, timeout).map_err(|error| match error {
                ConnectError::Absent => "connect: endpoint unavailable".to_string(),
                ConnectError::Other(msg) => msg,
            })
        }

        pub fn endpoint_fits(socket_path: &Path) -> bool {
            socket_path.as_os_str().len() <= crate::local_socket::max_path_bytes()
        }

        pub fn current_uid() -> u32 {
            // SAFETY: `getuid` reads this process's real user id and cannot fail.
            unsafe { libc::getuid() }
        }

        pub fn open_lock(path: &Path) -> std::io::Result<File> {
            // `std` opens with O_CLOEXEC, so the lock never leaks into a git child
            // that could outlive this process and keep the profile "owned".
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
        }

        pub fn try_lock(file: &File) -> std::io::Result<bool> {
            loop {
                // SAFETY: a valid descriptor owned by `file` for the whole call.
                let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc == 0 {
                    return Ok(true);
                }
                let error = std::io::Error::last_os_error();
                match error.kind() {
                    ErrorKind::WouldBlock => return Ok(false),
                    ErrorKind::Interrupted => continue,
                    _ => return Err(error),
                }
            }
        }

        pub fn same_file(file: &File, path: &Path) -> bool {
            match (file.metadata(), std::fs::metadata(path)) {
                (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
                _ => false,
            }
        }

        pub fn write_says_peer_left(reason: &str) -> bool {
            let code = reason
                .strip_suffix(')')
                .and_then(|rest| rest.rsplit_once("(os error "))
                .and_then(|(_, number)| number.parse::<i32>().ok());
            matches!(code, Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN))
        }
    }

    #[cfg(windows)]
    mod platform {
        use super::*;
        use std::ffi::c_void;
        use std::io::{Error, ErrorKind, Read, Write};
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::Ordering;
        use std::sync::Arc;
        use std::time::Instant;

        const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
        const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
        const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
        const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
        const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
        const PIPE_WAIT: u32 = 0x0000_0000;
        const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
        const PIPE_UNLIMITED_INSTANCES: u32 = 255;
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const OPEN_EXISTING: u32 = 3;
        const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
        const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
        const ERROR_PIPE_CONNECTED: u32 = 535;
        const ERROR_IO_PENDING: u32 = 997;
        const ERROR_PIPE_BUSY: u32 = 231;
        const ERROR_BROKEN_PIPE: u32 = 109;
        const ERROR_NO_DATA: u32 = 232;
        const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_TIMEOUT: u32 = 258;
        const INFINITE: u32 = 0xFFFF_FFFF;
        const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
        const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

        #[repr(C)]
        struct SecurityAttributes {
            n_length: u32,
            lp_security_descriptor: *mut c_void,
            b_inherit_handle: i32,
        }

        #[repr(C)]
        struct Overlapped {
            internal: usize,
            internal_high: usize,
            offset: u32,
            offset_high: u32,
            h_event: *mut c_void,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateNamedPipeW(
                lp_name: *const u16,
                dw_open_mode: u32,
                dw_pipe_mode: u32,
                n_max_instances: u32,
                n_out_buffer_size: u32,
                n_in_buffer_size: u32,
                n_default_time_out: u32,
                lp_security_attributes: *const SecurityAttributes,
            ) -> *mut c_void;
            fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut Overlapped) -> i32;
            fn DisconnectNamedPipe(h_named_pipe: *mut c_void) -> i32;
            fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
            fn PeekNamedPipe(
                h_named_pipe: *mut c_void,
                lp_buffer: *mut c_void,
                n_buffer_size: u32,
                lp_bytes_read: *mut u32,
                lp_total_bytes_avail: *mut u32,
                lp_bytes_left_this_message: *mut u32,
            ) -> i32;
            fn CreateFileW(
                lp_file_name: *const u16,
                dw_desired_access: u32,
                dw_share_mode: u32,
                lp_security_attributes: *const SecurityAttributes,
                dw_creation_disposition: u32,
                dw_flags_and_attributes: u32,
                h_template_file: *mut c_void,
            ) -> *mut c_void;
            fn ReadFile(
                h_file: *mut c_void,
                lp_buffer: *mut c_void,
                n_number_of_bytes_to_read: u32,
                lp_number_of_bytes_read: *mut u32,
                lp_overlapped: *mut Overlapped,
            ) -> i32;
            fn WriteFile(
                h_file: *mut c_void,
                lp_buffer: *const c_void,
                n_number_of_bytes_to_write: u32,
                lp_number_of_bytes_written: *mut u32,
                lp_overlapped: *mut Overlapped,
            ) -> i32;
            fn FlushFileBuffers(h_file: *mut c_void) -> i32;
            fn GetOverlappedResult(
                h_file: *mut c_void,
                lp_overlapped: *mut Overlapped,
                lp_number_of_bytes_transferred: *mut u32,
                b_wait: i32,
            ) -> i32;
            fn CancelIoEx(h_file: *mut c_void, lp_overlapped: *mut Overlapped) -> i32;
            fn CreateEventW(
                lp_event_attributes: *const SecurityAttributes,
                b_manual_reset: i32,
                b_initial_state: i32,
                lp_name: *const u16,
            ) -> *mut c_void;
            fn SetEvent(h_event: *mut c_void) -> i32;
            fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
            fn WaitForMultipleObjects(
                n_count: u32,
                lp_handles: *const *mut c_void,
                b_wait_all: i32,
                dw_milliseconds: u32,
            ) -> u32;
            fn CloseHandle(h_object: *mut c_void) -> i32;
            fn GetLastError() -> u32;
        }

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn InitializeSecurityDescriptor(
                p_security_descriptor: *mut c_void,
                dw_revision: u32,
            ) -> i32;
            fn SetSecurityDescriptorDacl(
                p_security_descriptor: *mut c_void,
                b_dacl_present: i32,
                p_dacl: *mut c_void,
                b_dacl_defaulted: i32,
            ) -> i32;
        }

        struct OwnedHandle(*mut c_void);

        // SAFETY: Windows kernel pipe and event handles are thread-safe to transfer
        // and share across threads when used with per-operation OVERLAPPED structs.
        unsafe impl Send for OwnedHandle {}
        unsafe impl Sync for OwnedHandle {}

        impl Drop for OwnedHandle {
            fn drop(&mut self) {
                if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                    // SAFETY: `self.0` is a valid owned handle.
                    unsafe {
                        CloseHandle(self.0);
                    }
                }
            }
        }

        struct PipeHandle {
            raw: OwnedHandle,
            is_server: bool,
        }

        impl Drop for PipeHandle {
            fn drop(&mut self) {
                if self.is_server && !self.raw.0.is_null() && self.raw.0 != INVALID_HANDLE_VALUE {
                    // SAFETY: server-side named pipe handle is still open until `self.raw` drops.
                    unsafe {
                        let _ = FlushFileBuffers(self.raw.0);
                        let _ = DisconnectNamedPipe(self.raw.0);
                    }
                }
            }
        }

        /// Builds a DWORD-aligned DACL granting access strictly to the current user's SIDs.
        fn current_user_pipe_dacl() -> Result<Vec<u32>, String> {
            let sids = crate::sysload::winproc::sys::own_token_sids();
            if sids.is_empty() {
                return Err(
                    "could not resolve current user SID; refusing to open an unprotected named pipe"
                        .into(),
                );
            }
            let mut bytes = vec![2u8, 0, 0, 0, 0, 0, 0, 0];
            for sid in &sids {
                let ace_size = 8 + sid.len();
                // ACCESS_ALLOWED_ACE_TYPE = 0, flags = 0 (non-inheriting pipe object)
                bytes.extend_from_slice(&[0u8, 0u8]);
                bytes.extend_from_slice(&u16::try_from(ace_size).unwrap_or(u16::MAX).to_le_bytes());
                bytes.extend_from_slice(&FILE_ALL_ACCESS.to_le_bytes());
                bytes.extend_from_slice(sid);
            }
            let size = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
            bytes[2..4].copy_from_slice(&size.to_le_bytes());
            let count = u16::try_from(sids.len()).unwrap_or(u16::MAX);
            bytes[4..6].copy_from_slice(&count.to_le_bytes());
            Ok(bytes
                .chunks(4)
                .map(|word| {
                    let mut padded = [0u8; 4];
                    padded[..word.len()].copy_from_slice(word);
                    u32::from_le_bytes(padded)
                })
                .collect())
        }

        pub fn pipe_name_for(socket_path: &Path) -> String {
            use sha2::{Digest, Sha256};
            use std::fmt::Write as _;
            let mut hasher = Sha256::new();
            hasher.update(socket_path.to_string_lossy().as_bytes());
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(32);
            for byte in &digest[..16] {
                let _ = write!(&mut hex, "{byte:02x}");
            }
            format!(r"\\.\pipe\waylode-ipc-{hex}")
        }

        fn to_wide(s: &str) -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(Some(0))
                .collect()
        }

        fn create_pipe_instance(name_w: &[u16], first: bool) -> Result<OwnedHandle, String> {
            let mut acl = current_user_pipe_dacl()?;
            // 64 bytes is larger than SECURITY_DESCRIPTOR_MIN_LENGTH on both x86 and x64.
            let mut sd = [0u64; 8];
            // SAFETY: `sd` is an initialized, aligned buffer; `acl` stays alive for the call.
            unsafe {
                if InitializeSecurityDescriptor(
                    sd.as_mut_ptr().cast(),
                    SECURITY_DESCRIPTOR_REVISION,
                ) == 0
                {
                    return Err(format!(
                        "InitializeSecurityDescriptor failed: {}",
                        Error::last_os_error()
                    ));
                }
                if SetSecurityDescriptorDacl(sd.as_mut_ptr().cast(), 1, acl.as_mut_ptr().cast(), 0)
                    == 0
                {
                    return Err(format!(
                        "SetSecurityDescriptorDacl failed: {}",
                        Error::last_os_error()
                    ));
                }
            }
            let sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: sd.as_mut_ptr().cast(),
                b_inherit_handle: 0,
            };
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let pipe_mode =
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
            // SAFETY: `name_w` is NUL-terminated and `sa` points to live `sd` + `acl`.
            let handle = unsafe {
                CreateNamedPipeW(
                    name_w.as_ptr(),
                    open_mode,
                    pipe_mode,
                    PIPE_UNLIMITED_INSTANCES,
                    65_536,
                    65_536,
                    0,
                    &sa,
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(format!(
                    "CreateNamedPipeW failed: {}",
                    Error::last_os_error()
                ));
            }
            Ok(OwnedHandle(handle))
        }

        fn create_manual_event() -> std::io::Result<OwnedHandle> {
            // SAFETY: null attributes/name creates an unnamed manual-reset event.
            let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if h.is_null() {
                return Err(Error::last_os_error());
            }
            Ok(OwnedHandle(h))
        }

        fn timeout_ms(timeout: Option<Duration>) -> u32 {
            match timeout {
                Some(d) => u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1),
                None => INFINITE,
            }
        }

        pub struct Stream {
            handle: Arc<PipeHandle>,
            read_timeout: Option<Duration>,
            write_timeout: Option<Duration>,
        }

        impl Stream {
            pub fn try_clone(&self) -> std::io::Result<Self> {
                Ok(Self {
                    handle: Arc::clone(&self.handle),
                    read_timeout: self.read_timeout,
                    write_timeout: self.write_timeout,
                })
            }

            pub fn set_timeouts(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
                self.read_timeout = timeout;
                self.write_timeout = timeout;
                Ok(())
            }

            pub fn prepare_server_stream(&mut self, timeout: Duration) -> std::io::Result<()> {
                self.set_timeouts(Some(timeout))
            }

            pub fn verify_peer(&self, _own_uid: u32) -> Result<(), String> {
                // The server pipe was created with a protected DACL allowing only the
                // current user's SIDs and `PIPE_REJECT_REMOTE_CLIENTS`.
                Ok(())
            }

            pub fn peer_hung_up_silently(&self) -> bool {
                let mut avail: u32 = 0;
                // SAFETY: `self.handle` is a live named pipe handle.
                let ok = unsafe {
                    PeekNamedPipe(
                        self.handle.raw.0,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        &mut avail,
                        std::ptr::null_mut(),
                    )
                };
                if ok != 0 {
                    return false;
                }
                // SAFETY: reading last Win32 error has no preconditions.
                let err = unsafe { GetLastError() };
                matches!(
                    err,
                    ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
                )
            }
        }

        impl Read for Stream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                let event = create_manual_event()?;
                let mut ov = Overlapped {
                    internal: 0,
                    internal_high: 0,
                    offset: 0,
                    offset_high: 0,
                    h_event: event.0,
                };
                let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
                let mut read_bytes: u32 = 0;
                // SAFETY: `buf`, `read_bytes`, and `ov` stay pinned/alive until I/O completes or is cancelled.
                let ok = unsafe {
                    ReadFile(
                        self.handle.raw.0,
                        buf.as_mut_ptr().cast(),
                        to_read,
                        &mut read_bytes,
                        &mut ov,
                    )
                };
                if ok != 0 {
                    return Ok(read_bytes as usize);
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                    return Ok(0);
                }
                if err != ERROR_IO_PENDING {
                    return Err(Error::from_raw_os_error(err as i32));
                }
                let wait = unsafe { WaitForSingleObject(event.0, timeout_ms(self.read_timeout)) };
                if wait == WAIT_TIMEOUT {
                    unsafe {
                        let _ = CancelIoEx(self.handle.raw.0, &mut ov);
                        let _ = GetOverlappedResult(self.handle.raw.0, &mut ov, &mut read_bytes, 1);
                    }
                    return Err(Error::new(ErrorKind::TimedOut, "named pipe read timed out"));
                }
                let mut transferred: u32 = 0;
                let res =
                    unsafe { GetOverlappedResult(self.handle.raw.0, &mut ov, &mut transferred, 1) };
                if res != 0 {
                    Ok(transferred as usize)
                } else {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                        Ok(0)
                    } else {
                        Err(Error::from_raw_os_error(err as i32))
                    }
                }
            }
        }

        impl Write for Stream {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                let event = create_manual_event()?;
                let mut ov = Overlapped {
                    internal: 0,
                    internal_high: 0,
                    offset: 0,
                    offset_high: 0,
                    h_event: event.0,
                };
                let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
                let mut written: u32 = 0;
                // SAFETY: `buf`, `written`, and `ov` stay alive until I/O completes or is cancelled.
                let ok = unsafe {
                    WriteFile(
                        self.handle.raw.0,
                        buf.as_ptr().cast(),
                        to_write,
                        &mut written,
                        &mut ov,
                    )
                };
                if ok != 0 {
                    return Ok(written as usize);
                }
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(Error::from_raw_os_error(err as i32));
                }
                let wait = unsafe { WaitForSingleObject(event.0, timeout_ms(self.write_timeout)) };
                if wait == WAIT_TIMEOUT {
                    unsafe {
                        let _ = CancelIoEx(self.handle.raw.0, &mut ov);
                        let _ = GetOverlappedResult(self.handle.raw.0, &mut ov, &mut written, 1);
                    }
                    return Err(Error::new(
                        ErrorKind::TimedOut,
                        "named pipe write timed out",
                    ));
                }
                let mut transferred: u32 = 0;
                let res =
                    unsafe { GetOverlappedResult(self.handle.raw.0, &mut ov, &mut transferred, 1) };
                if res != 0 {
                    Ok(transferred as usize)
                } else {
                    Err(Error::last_os_error())
                }
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        pub struct WakeHandle {
            stop_event: Arc<OwnedHandle>,
        }

        impl WakeHandle {
            pub fn notify(&self) {
                // SAFETY: `stop_event` is a valid manual-reset event handle.
                unsafe {
                    let _ = SetEvent(self.stop_event.0);
                }
            }
        }

        pub struct EndpointGuard;

        impl EndpointGuard {
            pub fn cleanup(&self, _socket_path: &Path) {}
        }

        pub struct Listener {
            name_w: Vec<u16>,
            pending: Option<OwnedHandle>,
        }

        impl Listener {
            pub fn bind(
                socket_path: &Path,
                _what: &str,
            ) -> Result<(Self, WakeHandle, EndpointGuard), String> {
                let stop_event = Arc::new(
                    create_manual_event()
                        .map_err(|error| format!("cannot create stop event: {error}"))?,
                );
                let name = pipe_name_for(socket_path);
                let name_w = to_wide(&name);
                let first = create_pipe_instance(&name_w, true)?;
                Ok((
                    Self {
                        name_w,
                        pending: Some(first),
                    },
                    WakeHandle { stop_event },
                    EndpointGuard,
                ))
            }

            pub fn accept_next(
                &mut self,
                wake: &WakeHandle,
                closing: &AtomicBool,
                accept_wakes: &AtomicU64,
            ) -> AcceptOutcome {
                let pipe = match self.pending.take() {
                    Some(h) => h,
                    None => match create_pipe_instance(&self.name_w, false) {
                        Ok(h) => h,
                        Err(err) => return AcceptOutcome::Error(err),
                    },
                };
                let connect_event = match create_manual_event() {
                    Ok(e) => e,
                    Err(err) => return AcceptOutcome::Error(err.to_string()),
                };
                let mut ov = Overlapped {
                    internal: 0,
                    internal_high: 0,
                    offset: 0,
                    offset_high: 0,
                    h_event: connect_event.0,
                };
                // SAFETY: `pipe` and `ov` remain alive for the duration of the connect wait.
                let ok = unsafe { ConnectNamedPipe(pipe.0, &mut ov) };
                let connected = if ok != 0 {
                    true
                } else {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_PIPE_CONNECTED {
                        true
                    } else if err == ERROR_IO_PENDING {
                        let handles = [connect_event.0, wake.stop_event.0];
                        let wait =
                            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                        accept_wakes.fetch_add(1, Ordering::Relaxed);
                        if wait == WAIT_OBJECT_0 {
                            let mut transferred: u32 = 0;
                            unsafe {
                                GetOverlappedResult(pipe.0, &mut ov, &mut transferred, 1) != 0
                            }
                        } else {
                            unsafe {
                                let _ = CancelIoEx(pipe.0, &mut ov);
                                let mut transferred: u32 = 0;
                                let _ = GetOverlappedResult(pipe.0, &mut ov, &mut transferred, 1);
                            }
                            return AcceptOutcome::Closed;
                        }
                    } else {
                        return AcceptOutcome::Error(
                            Error::from_raw_os_error(err as i32).to_string(),
                        );
                    }
                };
                if closing.load(Ordering::Acquire) {
                    return AcceptOutcome::Closed;
                }
                if !connected {
                    return AcceptOutcome::Retry;
                }
                // Pre-create the next listening instance so concurrent clients
                // never observe a window with zero listening pipe instances.
                if let Ok(next) = create_pipe_instance(&self.name_w, false) {
                    self.pending = Some(next);
                }
                AcceptOutcome::Stream(Stream {
                    handle: Arc::new(PipeHandle {
                        raw: pipe,
                        is_server: true,
                    }),
                    read_timeout: None,
                    write_timeout: None,
                })
            }
        }

        pub fn connect_checked(
            socket_path: &Path,
            timeout: Duration,
        ) -> Result<Stream, ConnectError> {
            let name = pipe_name_for(socket_path);
            let name_w = to_wide(&name);
            let deadline = Instant::now() + timeout;
            loop {
                // SAFETY: `name_w` is NUL-terminated. `SECURITY_IDENTIFICATION` prevents
                // any server from impersonating the client.
                let handle = unsafe {
                    CreateFileW(
                        name_w.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                        std::ptr::null_mut(),
                    )
                };
                if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                    let owned = OwnedHandle(handle);
                    let private = crate::win_private::sys::of_handle(owned.0)
                        .is_some_and(|sec| sec.private_to_me());
                    if !private {
                        return Err(ConnectError::Other(
                            "the pipe owner is not this user".into(),
                        ));
                    }
                    return Ok(Stream {
                        handle: Arc::new(PipeHandle {
                            raw: owned,
                            is_server: false,
                        }),
                        read_timeout: Some(timeout),
                        write_timeout: Some(timeout),
                    });
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_BUSY {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(ConnectError::Other(
                            "connect: named pipe busy timeout".into(),
                        ));
                    }
                    let wait_ms = u32::try_from(remaining.as_millis()).unwrap_or(100).min(100);
                    unsafe {
                        let _ = WaitNamedPipeW(name_w.as_ptr(), wait_ms.max(1));
                    }
                    continue;
                }
                if err == 2 || err == 3 {
                    return Err(ConnectError::Absent);
                }
                return Err(ConnectError::Other(format!(
                    "connect: {}",
                    Error::from_raw_os_error(err as i32)
                )));
            }
        }

        pub fn connect(socket_path: &Path, timeout: Duration) -> Result<Stream, String> {
            connect_checked(socket_path, timeout).map_err(|error| match error {
                ConnectError::Absent => "connect: endpoint unavailable".to_string(),
                ConnectError::Other(msg) => msg,
            })
        }

        pub fn endpoint_fits(_socket_path: &Path) -> bool {
            true
        }

        pub fn current_uid() -> u32 {
            0
        }

        pub fn open_lock(path: &Path) -> std::io::Result<File> {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
        }

        pub fn try_lock(file: &File) -> std::io::Result<bool> {
            match file.try_lock() {
                Ok(()) => Ok(true),
                Err(std::fs::TryLockError::WouldBlock) => Ok(false),
                Err(std::fs::TryLockError::Error(error)) => Err(error),
            }
        }

        pub fn same_file(_file: &File, path: &Path) -> bool {
            path.exists()
        }

        pub fn write_says_peer_left(reason: &str) -> bool {
            let code = reason
                .strip_suffix(')')
                .and_then(|rest| rest.rsplit_once("(os error "))
                .and_then(|(_, number)| number.parse::<u32>().ok());
            matches!(
                code,
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
            )
        }
    }

    pub use platform::{
        connect, connect_checked, current_uid, endpoint_fits, open_lock, same_file, try_lock,
        write_says_peer_left, EndpointGuard, Listener, Stream, WakeHandle,
    };
}

#[cfg(all(test, unix))]
#[path = "instance_tests.rs"]
mod tests;

#[cfg(test)]
mod cross_platform_tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_profile() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp profile dir")
    }

    #[test]
    fn cross_platform_ipc_round_trips_requests_and_shuts_down_cleanly() {
        let dir = temp_profile();
        let owner = match claim(dir.path(), Duration::from_secs(2)) {
            Claim::Primary(primary) => primary,
            Claim::Secondary(_) => panic!("fresh profile should become primary"),
            Claim::Blocked { pid, reason } => {
                panic!("fresh profile blocked (pid={pid:?}): {reason}")
            }
            Claim::Unavailable(reason) => panic!("fresh profile unavailable: {reason}"),
        };

        let (tx, rx) = mpsc::channel();
        owner.attach(move |req| {
            let _ = tx.send(req);
        });
        owner.attach_gate(Arc::new(|cwd, cmd| {
            Ok(serde_json::json!({ "decision": "allow", "cwd": cwd, "command": cmd }))
        }));
        owner.attach_collision(Arc::new(|repo, path| {
            Ok(serde_json::json!({ "repo": repo, "path": path, "collisions": [] }))
        }));
        owner.attach_insights(Arc::new(|repo| {
            Ok(serde_json::json!({ "repo": repo, "worktrees": [] }))
        }));
        owner.attach_agent_deliver(Arc::new(|req| {
            Ok(serde_json::json!({ "delivered": true, "req": req }))
        }));
        owner.attach_op_recorder(Arc::new(|req, _deadline| {
            Ok(serde_json::json!({ "snapshotted": true, "req": req }))
        }));
        owner.attach_turn_checkpointer(Arc::new(|req| {
            Ok(serde_json::json!({ "captured": true, "req": req }))
        }));

        // 1. One-way forward (AgentSessionMeta)
        let client = reach_owner(dir.path(), Duration::from_secs(2)).expect("owner reachable");
        client
            .forward(&Request::AgentSessionMeta {
                terminal_id: "term-1".into(),
                agent: "claude".into(),
                conversation_id: "11111111-1111-4111-8111-111111111111".into(),
                artifact_dir: None,
            })
            .expect("forward AgentSessionMeta");
        let received = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("owner received forwarded request");
        assert!(matches!(
            received,
            Request::AgentSessionMeta {
                ref terminal_id,
                ..
            } if terminal_id == "term-1"
        ));

        // 2. Gate
        let gate_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for gate")
            .gate(
                &Request::GateCommand {
                    id: "g-xplat".into(),
                    cwd: "/repo".into(),
                    command: "git status".into(),
                },
                Duration::from_secs(2),
            )
            .expect("gate round-trip");
        assert_eq!(gate_reply["decision"], "allow");
        assert_eq!(gate_reply["command"], "git status");

        // 3. Collision scan
        let scan_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for scan")
            .collisions(
                &Request::CollisionScan {
                    id: "s-xplat".into(),
                    repo: "/repo".into(),
                    path: "src/lib.rs".into(),
                },
                Duration::from_secs(2),
            )
            .expect("collision scan round-trip");
        assert_eq!(scan_reply["path"], "src/lib.rs");

        // 4. Insights read
        let insights_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for insights")
            .insights(
                &Request::InsightsRead {
                    id: "i-xplat".into(),
                    repo: "/repo".into(),
                },
                Duration::from_secs(2),
            )
            .expect("insights round-trip");
        assert_eq!(insights_reply["repo"], "/repo");

        // 5. Agent deliver
        let deliver_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for deliver")
            .agent_deliver(
                &Request::AgentDeliver {
                    id: "d-xplat".into(),
                    repo: "/repo".into(),
                    peer_id: "peer-1".into(),
                    msg_id: "msg-1".into(),
                    spawn: None,
                    provider: None,
                    branch: None,
                    prompt: None,
                    task_id: None,
                },
                Duration::from_secs(2),
            )
            .expect("agent_deliver round-trip");
        assert_eq!(deliver_reply["delivered"], true);

        // 6. RecordGitOp
        let op_sent = AtomicBool::new(false);
        let op_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for op record")
            .record_git_op(
                &Request::RecordGitOp {
                    id: "op-xplat".into(),
                    cwd: "/repo".into(),
                    command: "git reset --hard".into(),
                    session_id: Some("sess-1".into()),
                    task_id: None,
                },
                Duration::from_secs(2),
                &op_sent,
            )
            .expect("record_git_op round-trip");
        assert!(op_sent.load(Ordering::Acquire));
        assert_eq!(op_reply["snapshotted"], true);

        // 7. RecordTurnCheckpoint
        let cp_reply = reach_owner(dir.path(), Duration::from_secs(2))
            .expect("owner reachable for checkpoint")
            .record_turn_checkpoint(
                &Request::RecordTurnCheckpoint {
                    id: "cp-xplat".into(),
                    cwd: "/repo".into(),
                    session_id: Some("sess-1".into()),
                    event: "turn_end".into(),
                    label: Some("done".into()),
                },
                Duration::from_secs(2),
            )
            .expect("record_turn_checkpoint round-trip");
        assert_eq!(cp_reply["captured"], true);

        // 8. Shutdown stops answering and clears the endpoint.
        owner.shutdown();
        assert!(
            reach_owner(dir.path(), Duration::from_millis(150)).is_none(),
            "shutdown owner must not remain reachable"
        );
    }
}
