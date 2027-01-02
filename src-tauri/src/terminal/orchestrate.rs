// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Option A scoped child terminal orchestration (`MCP` + `gitpulse-hook term`).
//!
//! Security boundary:
//! - Every PTY session started through GitPulse receives an unguessable
//!   capability token (`GITPULSE_SESSION_TOKEN`, `gpst_<64-hex>`). Only its
//!   `Sha256` digest is retained in memory, compared in constant time, and
//!   revoked the instant the session exits.
//! - **Option A lineage:** a caller session may `list`, `wait`, `read`, or
//!   `send` **only** child sessions whose `parent_session_id` equals the
//!   authenticated `caller_session_id`. User-opened shells (`parent_session_id
//!   == None`), the caller itself, and children belonging to any other parent
//!   return the same uniform refusal so no existence oracle exists.
//! - Child commands (`Spawn` initial shell command and `Send` input lines) run
//!   through [`crate::hooks::gate_child_command`] (`signal_guard` + Manvi
//!   command gate, bypass disabled) before any byte reaches the child PTY.
//! - Headless 2D terminal reads render through `vt100::Parser` (`rows × cols`,
//!   bounded scrollback) and scrub every returned string through
//!   [`crate::ledger::redact::text`] plus `gpst_` capability-token redaction.

use crate::engine::git_cli::{sandbox_join_canonical, validate_repo};
use crate::terminal::screen_feed::{Batch, Lag, ScreenFeed};
use crate::terminal::shell_text;
use crate::terminal::{
    bounded_pty_size, clock_ms, detach_session, foreground_fast, is_interactive_shell_or_editor,
    is_session_id, spawn_at_with_isolation, write_input_with_origin, InputOrigin, OutputSink,
    Place, SessionEvents, SharedSessionTelemetry, TerminalSessions,
};
use crate::terminal::{session_ledger, KillOrigin, KillOutcome};
#[cfg(unix)]
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Capability token environment variable injected into every Waylode PTY.
pub const SESSION_TOKEN_ENV: &str = "WAYLODE_SESSION_TOKEN";
/// Legacy environment variable for [`SESSION_TOKEN_ENV`].
pub const LEGACY_SESSION_TOKEN_ENV: &str = "GITPULSE_SESSION_TOKEN";
/// Prefix on every minted [`SESSION_TOKEN_ENV`] value so capability tokens can
/// be recognized and scrubbed unconditionally from terminal screen reads.
pub const SESSION_TOKEN_PREFIX: &str = "gpst_";
/// Emitted when an authenticated parent session spawns a scoped child session.
pub const CHILD_SPAWNED_EVENT: &str = "terminal-child-spawned";
/// Emitted when an authenticated session asks the UI to open a repository file
/// in a terminal split pane.
pub const OPEN_FILE_REQUEST_EVENT: &str = "terminal-open-file-request";
/// Emitted when an authenticated parent session closes one of its spawned children.
pub const CHILD_CLOSED_EVENT: &str = "terminal-child-closed";

pub const MAX_WAIT_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_WAIT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_CHILD_NAME_BYTES: usize = 64;
pub const MAX_CHILD_LABELS: usize = 16;
pub const MAX_CHILD_LABEL_KEY_BYTES: usize = 64;
pub const MAX_CHILD_LABEL_VAL_BYTES: usize = 128;
pub const MAX_FANIN_CHILDREN: usize = 16;
pub const DEFAULT_QUIESCE_MS: u64 = 1_500;
pub const MAX_QUIESCE_MS: u64 = 30_000;
pub const HUMAN_TYPING_GRACE_MS: u64 = 2_000;
pub const DEFAULT_PASTE_SETTLE_MS: u64 = 40;
pub const MAX_READ_LINES: usize = 1_000;
pub const DEFAULT_READ_LINES: usize = 80;
pub const MAX_READ_BYTES: usize = 64 * 1024;
pub const MAX_SEND_BYTES: usize = 16 * 1024;
pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
pub const MAX_PATTERN_BYTES: usize = 512;
pub const MAX_CHILD_TITLE_BYTES: usize = 120;
pub const MAX_CHILDREN_PER_PARENT: usize = 8;
pub const MAX_EXTERNAL_ORCHESTRATED_CHILDREN: usize = 16;
pub const MAX_ORCHESTRATE_DEPTH: usize = 2;
pub const MAX_TOTAL_ORCHESTRATED_CHILDREN: usize = 24;
/// A child's grid when its caller names none and has no pane of its own.
const DEFAULT_CHILD_ROWS: u16 = 28;
const DEFAULT_CHILD_COLS: u16 = 100;
const PARSER_SCROLLBACK_ROWS: usize = MAX_READ_LINES * 2;
const MAX_ENDED_CHILDREN: usize = 32;
/// How long a `Read`, `Send` or `Exec` waits for the screen to catch up with
/// the output already delivered before it answers from what the screen has
/// and says how far behind it is. The queue is bounded, so a healthy parse
/// catches up in a few milliseconds; this is the cap when it cannot.
const SCREEN_SYNC_BUDGET: Duration = Duration::from_secs(2);
const HEX_TOKEN_LEN: usize = 64;
const FULL_TOKEN_LEN: usize = SESSION_TOKEN_PREFIX.len() + HEX_TOKEN_LEN;

pub(crate) const CREDENTIAL_REFUSAL: &str = "invalid or expired terminal session credentials";
const LINEAGE_REFUSAL: &str = "child terminal session is not owned by this caller";
const MAX_RECORDED_BLOCKS: usize = 16;
const MAX_BLOCK_CMD_BYTES: usize = 4 * 1024;
const MAX_BLOCK_RAW_BYTES: usize = MAX_READ_BYTES * 2;
const MAX_EXTERNAL_CALLER_SUFFIX_LEN: usize = 48;

pub(crate) fn is_valid_external_caller_id(id: &str) -> bool {
    let suffix = if let Some(s) = id.strip_prefix("mcp-") {
        s
    } else if let Some(s) = id.strip_prefix("ext-") {
        s
    } else {
        return false;
    };
    !suffix.is_empty()
        && suffix.len() <= MAX_EXTERNAL_CALLER_SUFFIX_LEN
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Owner-key prefix of terminal children launched by a Mavi thread:
/// `ext-mavi-<thread key>`, where the thread key is the page's
/// `ThreadRecord.key`, a UUID (45 bytes in all, under the caller-id limit).
pub(crate) const MAVI_OWNER_PREFIX: &str = "ext-mavi-";

/// Environment variable a host sets on an agent process so that agent's
/// `waylode-mcp` / `waylode-hook` orchestrate as a stable external caller
/// (today only `ext-mavi-<uuid>`) instead of the per-process `mcp-<pid>`.
pub const ORCHESTRATE_CALLER_ENV: &str = "WAYLODE_ORCHESTRATE_CALLER";
/// Legacy `GITPULSE_*` alias for [`ORCHESTRATE_CALLER_ENV`].
pub const LEGACY_ORCHESTRATE_CALLER_ENV: &str = "GITPULSE_ORCHESTRATE_CALLER";

/// A canonical (lowercase, hyphenated, 36-byte) UUID, as `crypto.randomUUID`
/// writes it. Anything else is not a Mavi thread key.
fn is_canonical_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// The owner key for a Mavi thread's children, or `None` when the thread key
/// is not a UUID (an older fallback key, or anything a page made up). Upper
/// case is folded so the key is one spelling per thread.
pub(crate) fn mavi_owner_key(thread_key: &str) -> Option<String> {
    let lower = thread_key.trim().to_ascii_lowercase();
    is_canonical_uuid(&lower).then(|| format!("{MAVI_OWNER_PREFIX}{lower}"))
}

/// The Mavi thread key an owner key names, or `None` when the key is not
/// exactly `ext-mavi-<canonical uuid>`.
pub(crate) fn mavi_thread_of_owner(owner_key: &str) -> Option<&str> {
    owner_key
        .strip_prefix(MAVI_OWNER_PREFIX)
        .filter(|rest| is_canonical_uuid(rest))
}

/// The external caller id a process with no terminal credentials orchestrates
/// as: the Mavi owner key its host put in [`ORCHESTRATE_CALLER_ENV`], or
/// `fallback()` (the per-process `mcp-<pid>` / `ext-<ppid>`) when the variable
/// is unset or blank.
///
/// A value that is not exactly `ext-mavi-<uuid>` is an error, never a quiet
/// fallback: the caller would otherwise orchestrate under an owner the host
/// did not name, and its children would be unreachable from the thread.
///
/// The key carries no secret. Any same-user process that sets the variable can
/// act as that thread's orchestrator over its own children in a trusted
/// repository; that is no wider than the `ext-*` / `mcp-*` keys any same-user
/// process can already claim, and repository trust still gates every call.
pub fn standalone_caller_id(fallback: impl FnOnce() -> String) -> Result<String, String> {
    let raw = crate::env_compat::var_compat(ORCHESTRATE_CALLER_ENV, LEGACY_ORCHESTRATE_CALLER_ENV);
    standalone_caller_id_from(raw.as_deref(), fallback)
}

/// [`standalone_caller_id`] over a value the caller already read from the
/// environment, so a parser that takes its environment as arguments (the hook
/// CLI) reads no process state.
pub fn standalone_caller_id_from(
    raw: Option<&str>,
    fallback: impl FnOnce() -> String,
) -> Result<String, String> {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(fallback());
    };
    if mavi_thread_of_owner(value).is_some() {
        return Ok(value.to_owned());
    }
    let shown: String = value.chars().take(64).collect();
    Err(format!(
        "{ORCHESTRATE_CALLER_ENV} must be ext-mavi-<thread uuid> (got {shown:?}); unset it to orchestrate as a standalone caller"
    ))
}

/// The process id inside a standalone owner key (`mcp-<pid>` or `ext-<pid>`),
/// or `None` for any other key (a terminal session id, `ext-mavi-<uuid>`).
fn standalone_owner_pid(key: &str) -> Option<u32> {
    let digits = key
        .strip_prefix("mcp-")
        .or_else(|| key.strip_prefix("ext-"))?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Whether a process with this id exists. `EPERM` means it exists and is not
/// ours (macOS answers it for a process group that is all zombies too), so it
/// counts as alive: only `ESRCH` proves the owner gone.
#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists and may be signalled.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Windows asks `OpenProcess`: only "no process holds the pid" or an exit
/// time proves the owner gone. Answering "alive" here unconditionally let a
/// dead orchestrator's children fill the external cap for good.
#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    pid != 0 && crate::sysload::winproc::sys::process_exists(pid)
}

/// Without a cheap probe, an owner is never declared dead.
#[cfg(not(any(unix, windows)))]
fn process_exists(_pid: u32) -> bool {
    true
}

/// Whether `key` names a standalone orchestrator (`mcp-<pid>` / `ext-<pid>`)
/// whose process is gone. A Mavi thread key, or a terminal session id, is
/// never dead by this test: a resumed thread owns its children again.
pub(crate) fn owner_is_dead(key: &str) -> bool {
    standalone_owner_pid(key).is_some_and(|pid| !process_exists(pid))
}

/// What [`close_owner_children`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OwnerCloseSummary {
    pub closed: usize,
    pub skipped_protected: usize,
}

/// Closes every live child owned by the Mavi thread key `owner_key`, as the
/// user's "stop children" does: a protected session is left running and
/// counted. Only the app calls this (the user forgot the thread); no MCP
/// caller reaches it, and children of any other owner are never touched.
pub(crate) fn close_owner_children(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    owner_key: &str,
) -> Result<OwnerCloseSummary, String> {
    if mavi_thread_of_owner(owner_key).is_none() {
        return Err("not a Manvi thread owner key".into());
    }
    let targets: Vec<(String, String)> = {
        let inner = state.orchestration.lock();
        inner
            .sessions
            .iter()
            .filter(|(_, rec)| !rec.ended && rec.parent_session_id.as_deref() == Some(owner_key))
            .map(|(id, rec)| (id.clone(), rec.repo_path.clone()))
            .collect()
    };
    let mut summary = OwnerCloseSummary {
        closed: 0,
        skipped_protected: 0,
    };
    let mut failures = Vec::new();
    for (id, repo_path) in targets {
        match crate::terminal::kill_session_as(
            state,
            &id,
            KillOrigin::StopChildren,
            Some(owner_key),
        ) {
            Ok(KillOutcome::Killed) => {
                state.orchestration.mark_ended(&id, None);
                ui.child_closed(TerminalChildClosedPayload {
                    id,
                    parent_session_id: owner_key.to_owned(),
                    repo_path,
                });
                summary.closed += 1;
            }
            Ok(KillOutcome::SkippedProtected) => summary.skipped_protected += 1,
            Err(error) => failures.push(format!("{id}: {error}")),
        }
    }
    if failures.is_empty() {
        Ok(summary)
    } else {
        Err(format!(
            "closed {}, left {} protected, and could not close {}: {}",
            summary.closed,
            summary.skipped_protected,
            failures.len(),
            failures.join("; ")
        ))
    }
}

/// Permission modes a spawned agent child may ask for: the shared table without
/// `bypass`, which no MCP caller can select.
pub const CHILD_PERMISSION_MODES: [&str; 5] =
    ["inspect", "ask", "edit", "auto_review", "preapproved"];

/// Allowed child launchers for `Spawn`.
pub const ALLOWED_CHILD_LAUNCHERS: [&str; 6] = ["shell", "claude", "agy", "codex", "manvi", "grok"];

/// A permission asked for and not yet seen to be answered.
struct Asked {
    /// The call it was asked about, when the report named one.
    subject: Option<String>,
    /// The agent session that asked, when the report named one.
    by: Option<String>,
}

/// Whether `notice` comes from the agent session `by`. A report that names
/// none, or a question whose asker is not known, matches nothing.
fn from_session(by: &Option<String>, notice: &crate::alerts::Notice) -> bool {
    by.is_some() && *by == notice.provider_session_id
}

/// One agent session that reports from a terminal.
struct AgentHere {
    session: String,
    /// When the turn it is in began, until it reports the end of it.
    turn: Option<Instant>,
    /// The shell had marked a command as running at its last prompt: the agent runs in it, unless
    /// it is in the background.
    in_command: bool,
    /// Whether it reported something since its start while the shell was at its line: it is in the
    /// background, whatever the shell runs later. `None` where it reported no start, because a
    /// second run of it cannot be told from the first then.
    in_background: Option<bool>,
    /// When a key that can interrupt an agent was last pressed in that turn. Claude Code reports no
    /// interruption, Codex does only from 0.150 on, and the key can also have closed a menu.
    interrupted: Option<Instant>,
    /// It reported that the turn it is in was interrupted, and nothing since.
    stopped: bool,
    /// The line was typed on, sent or cleared after that report. What this turn put back on the line is gone, and another
    /// Escape does not make it put anything there ([`AgentsHere::over_before`]).
    left: bool,
    /// What another agent reported, or the shell, says that this one may be gone or interrupted.
    /// The reports alone then no longer count it as at work ([`agent_reports_work`]).
    in_doubt: bool,
    /// The number of its last report that shows it in its turn ([`AgentsHere::reports`]).
    heard: u64,
    /// The number of its last prompt since it started, when it got one.
    prompted: Option<u64>,
    /// The person's line is its own, as far as can be told: it came, or got a prompt, while no
    /// other agent had the line, or got a second prompt while none that had it was in a turn.
    line: bool,
}

impl AgentHere {
    /// Whether its reports, and those of the others, say that it is in a turn.
    fn in_turn(&self) -> bool {
        self.turn.is_some() && !self.in_doubt
    }
}

/// The agent sessions that report from one terminal, in the order they came: the agent there, those
/// it started as tool calls or in the background, and those that ran there before or after it.
///
/// Each is in a turn from its own prompt to its own end of it. Where one that says nothing more
/// may be gone, that is only noted ([`AgentHere::in_doubt`]): whether it works on is then for the
/// session scan to say.
#[derive(Default)]
struct AgentsHere {
    list: Vec<AgentHere>,
    /// How many reports were taken in.
    reports: u64,
    /// Escape was pressed in a turn, and nothing since says that the turn went on or that a line
    /// was sent or cleared: the agent may have put the interrupted prompt back on the person's line.
    /// These are the sessions whose turn it may have been; empty when nothing is held back.
    prompt_put_back: Vec<String>,
    /// Those of [`Self::prompt_put_back`] whose turn was over before that Escape: it was reported
    /// interrupted, the line was typed on or cleared, and another agent got a prompt. They are held for only as long
    /// as another one is.
    over_before: Vec<String>,
    /// The last one that ended a turn without an entry here, as after a restart of the app in that
    /// turn, and the number of that report, behind those of up to [`MAX_AGENTS_HERE`] - 1 others.
    /// An agent that one of them ran in that turn may have been killed.
    ended_unknown: Vec<(String, u64)>,
}

impl AgentsHere {
    fn find(&mut self, session: &str) -> Option<&mut AgentHere> {
        self.list.iter_mut().find(|agent| agent.session == session)
    }

    fn any_in_turn(&self) -> bool {
        self.list.iter().any(AgentHere::in_turn)
    }

    /// Whether the line a person types on is that of `session`.
    fn has_line(&self, session: Option<&str>) -> bool {
        let mut holders = self.list.iter().filter(|agent| agent.line).peekable();
        holders.peek().is_none() || holders.any(|a| Some(a.session.as_str()) == session)
    }

    /// The entry of `session`, which is there.
    fn enter(&mut self, session: &str) -> &mut AgentHere {
        let at = self.list.iter().position(|a| a.session == session);
        let at = at.unwrap_or_else(|| {
            if self.list.len() >= MAX_AGENTS_HERE {
                self.forget_one();
            }
            // Either the turn went on and ran it, or the person sent something that started it. With
            // another agent at work beside it, that one may have run it, which says nothing.
            let held = &self.prompt_put_back;
            let beside = |a: &AgentHere| a.in_turn() && !held.contains(&a.session);
            if held.len() < 2 && !self.list.iter().any(beside) {
                self.prompt_put_back.clear();
                self.over_before.clear();
            }
            self.list.push(AgentHere {
                session: session.to_owned(),
                turn: None,
                in_command: false,
                in_background: None,
                interrupted: None,
                stopped: false,
                left: false,
                in_doubt: false,
                heard: 0,
                prompted: None,
                line: !self.list.iter().any(|agent| agent.line),
            });
            self.list.len() - 1
        });
        &mut self.list[at]
    }

    /// Makes room in a full list. The ones in no turn go first, then those whose turn is in doubt,
    /// and then the one that has the person's line, if it is in no turn. Of the rest, those not
    /// heard of for the longest go first: a killed agent reports nothing more. The one that has the
    /// line and the first one, which the others are likeliest to belong to, stay the longest, and
    /// so does the next one in a turn where the turn of the one that has the line is in doubt. Of
    /// those in no turn, one in the background stays longer than the others: a command that runs
    /// beside it when it gets its next prompt would else pass for its own.
    fn forget_one(&mut self) {
        let mut holders = self.list.iter().filter(|agent| agent.line);
        let doubted = holders.any(|agent| agent.turn.is_some() && agent.in_doubt);
        let heir = self
            .list
            .iter()
            .position(|agent| doubted && !agent.line && agent.in_turn());
        let order = |(n, agent): &(usize, &AgentHere)| {
            let kept = match (agent.turn.is_some(), agent.line) {
                (false, false) => 0,
                (true, false) if agent.in_doubt => 1,
                (false, true) => 2,
                (true, _) => 3,
            };
            let has_line = agent.line || Some(*n) == heir;
            let aside = agent.turn.is_none() && agent.in_background == Some(true);
            (kept, has_line, aside, *n == 0, agent.heard)
        };
        if let Some((over, _)) = self.list.iter().enumerate().min_by_key(order) {
            self.list.remove(over);
        }
    }

    /// A key that can interrupt an agent was pressed.
    fn key_pressed(&mut self, now: Instant) {
        for agent in self.list.iter_mut().filter(|a| a.turn.is_some()) {
            agent.interrupted = Some(now);
        }
    }

    /// The person pressed Escape with no dialog open. It was for the agent that has their line, if
    /// that is in a turn. A new conversation does not have the line in its first turn, so with no
    /// such agent it can have been for any that is in one, and for one that has the line and whose
    /// turn is only in doubt.
    fn escape_pressed(&mut self) {
        let has_line = self.list.iter().any(|agent| agent.line && agent.in_turn());
        for agent in &self.list {
            let meant = if agent.line {
                agent.turn.is_some()
            } else {
                !has_line && agent.in_turn()
            };
            if meant && !self.prompt_put_back.contains(&agent.session) {
                self.prompt_put_back.push(agent.session.clone());
                self.over_before.retain(|over| *over != agent.session);
                if agent.left && agent.in_doubt {
                    self.over_before.push(agent.session.clone());
                }
            }
        }
    }

    /// The person typed on the line, sent it or cleared it, or an agent did one of the last two:
    /// nothing that was put back is on it.
    fn line_typed_on(&mut self) {
        self.prompt_put_back.clear();
        self.over_before.clear();
        for agent in &mut self.list {
            agent.left |= agent.stopped;
        }
    }

    /// Agent `session` went on with its turn, ended it, or is gone: nothing of it is on the
    /// person's line. That says nothing about another agent that the Escape can have been for. It
    /// was not for one whose turn was over before, so with only such ones beside it, `session` is
    /// the one that it was for. With any other there, `session` may be an agent that this one ran.
    fn nothing_put_back_by(&mut self, session: &str) {
        let over = |held: &String| self.over_before.contains(held);
        let was_held = self
            .prompt_put_back
            .iter()
            .any(|h| h == session && !over(h));
        self.prompt_put_back.retain(|held| held != session);
        let held_over =
            |a: &AgentHere| over(&a.session) && self.prompt_put_back.contains(&a.session);
        if was_held
            && self
                .list
                .iter()
                .all(|a| a.session == session || held_over(a))
        {
            self.prompt_put_back.clear();
        }
        let held = &self.prompt_put_back;
        self.over_before.retain(|over| held.contains(over));
    }

    /// An agent pressed Escape. Text it sends next is submitted behind a prompt that Claude Code puts
    /// back, which it does only where the turn had reported nothing yet.
    fn escape_sent(&mut self) {
        for agent in &self.list {
            let unanswered = agent.turn.is_some() && agent.prompted == Some(agent.heard);
            if agent.line && unanswered && !self.prompt_put_back.contains(&agent.session) {
                self.prompt_put_back.push(agent.session.clone());
            }
        }
    }

    /// Whether an agent other than `session` is in its turn there and is sure to report the end of
    /// it. An interrupted one never does, nor one killed in a shell that did not mark its command.
    /// Where `session` is not known, as after a restart of the app in its turn, the other may be one
    /// that it ran and that was killed since. It can have run only one whose start was reported.
    fn works_beside(&self, session: &str, shell: bool, running: bool) -> bool {
        let is_known = self.list.iter().any(|agent| agent.session == session);
        let ended = self.ended_unknown.iter().find(|(s, _)| s == session);
        let since = ended.map_or(0, |(_, number)| *number);
        is_known
            && self.list.iter().any(|other| {
                other.session != session
                    && other.in_turn()
                    && (other.heard >= since || other.in_background.is_none())
                    && other.interrupted.is_none()
                    && (!shell || (other.in_command && running))
            })
    }

    /// Takes in what agent `session` reported, not a subagent of it. `runs_again` is set for an
    /// agent that reports no start: a second prompt of it can be a second run that goes on with the
    /// conversation of the first.
    fn note(&mut self, event: &str, session: &str, runs_again: bool, running: bool, now: Instant) {
        self.reports += 1;
        let number = self.reports;
        if let Some(agent) = self.find(session) {
            agent.in_background = agent.in_background.map(|known| known || !running);
        }
        match event {
            "session_start" => {
                let agent = self.enter(session);
                agent.stopped = false;
                agent.left = false;
                agent.prompted = None;
                agent.in_background = Some(!running);
            }
            "prompt_submitted" => {
                let agent = self.enter(session);
                let before = agent.prompted.replace(number);
                let first = before.is_none();
                // An agent run as a tool call gets one prompt and ends. With a second one in the
                // same run, whoever was not heard of since the first is no agent that runs it.
                let before = before.filter(|_| agent.line || !runs_again);
                for other in &mut self.list {
                    other.in_doubt |= other.session != session
                        && (other.interrupted.is_some() || before.is_some_and(|n| other.heard < n));
                }
                let mut holders = self.list.iter().filter(|a| a.line && a.session != session);
                let takes_line = holders.all(|holder| !first && !holder.in_turn());
                let agent = self.enter(session);
                agent.turn = Some(now);
                agent.in_command = running && agent.in_background != Some(true);
                agent.interrupted = None;
                agent.stopped = false;
                agent.left = false;
                agent.in_doubt = false;
                agent.heard = number;
                agent.line |= takes_line;
                self.nothing_put_back_by(session);
            }
            "tool_finished" | "permission_request" => {
                let Some(agent) = self.find(session).filter(|agent| agent.turn.is_some()) else {
                    return;
                };
                let stopped = event == "tool_finished"
                    && agent.interrupted.is_some_and(|at| {
                        now.saturating_duration_since(at) < INTERRUPTED_CALL_GRACE
                    });
                // It works on, and a key pressed before did not interrupt it. One that another left
                // running stays in doubt: should it be killed later, nothing would say so.
                if !stopped {
                    agent.interrupted = None;
                    agent.stopped = false;
                    agent.left = false;
                    agent.in_doubt &= !agent.line;
                    agent.heard = number;
                    self.nothing_put_back_by(session);
                }
            }
            // Codex says that the key did interrupt the turn. The prompt may be back on the line, so
            // nothing is let go for it.
            "turn_interrupted" => {
                // Then the last Escape was for this one, and what others do says nothing about it.
                self.over_before.clear();
                if let Some(agent) = self.find(session) {
                    // One this soon after a prompt can be late, and about the turn before it.
                    let settled = agent.turn.is_some_and(|began| {
                        now.saturating_duration_since(began) >= INTERRUPTION_REPORT_GRACE
                    });
                    agent.stopped |= settled && agent.interrupted.is_some();
                }
            }
            "turn_finished" | "agent_completed" | "idle_prompt" | "error" => {
                let Some(agent) = self.find(session) else {
                    if event != "idle_prompt" {
                        self.ended_unknown.retain(|(known, _)| known != session);
                        if self.ended_unknown.len() >= MAX_AGENTS_HERE {
                            self.ended_unknown.remove(0);
                        }
                        self.ended_unknown.push((session.to_owned(), number));
                    }
                    return;
                };
                let (turn, line) = (agent.turn.take(), agent.line);
                agent.interrupted = None;
                agent.stopped = false;
                agent.left = false;
                agent.in_doubt = false;
                // That an agent waits for the person is also said after an interruption.
                if event != "idle_prompt" {
                    self.nothing_put_back_by(session);
                }
                // What it ran as a tool call is over with the turn, also when it was killed. What it
                // left running in the background is not, now or in an earlier turn.
                if let Some(began) = turn {
                    for other in self.list.iter_mut().filter(|other| !other.line) {
                        other.in_doubt |= other.turn.is_some_and(|at| line || at >= began);
                    }
                }
            }
            _ => {}
        }
    }

    /// Agent `session` reported the end of its session. Whether it was in a turn.
    fn end(&mut self, session: &str) -> bool {
        let at = self.list.iter().position(|a| a.session == session);
        at.is_some_and(|at| {
            self.nothing_put_back_by(session);
            self.list.remove(at).turn.is_some()
        })
    }
}

/// Most agent sessions of one terminal that are kept in mind.
const MAX_AGENTS_HERE: usize = 16;

/// Metadata attached when [`spawn_at_with_isolation`] spawns an orchestrated child.
#[derive(Debug, Clone)]
pub(crate) struct ChildSpawnMeta {
    pub parent_session_id: String,
    pub launcher: String,
    pub title: Option<String>,
    pub name: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub outlive_parent: bool,
    pub pool_id: Option<String>,
    pub pool_token_hash: Option<[u8; 32]>,
}

/// Event payload emitted on [`CHILD_SPAWNED_EVENT`]. Matches
/// `TerminalChildSpawnedPayload` in `src/lib/terminal/agentEvents.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalChildSpawnedPayload {
    pub id: String,
    pub parent_session_id: String,
    pub repo_path: String,
    pub cwd: String,
    pub shell: String,
    pub launcher: String,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    pub split: bool,
    /// The sequence number this split child took from its parent (every split
    /// child has one, whether or not the report had a grid left for it: it
    /// takes a pane in the view either way). The view sends the highest it has
    /// laid out back with its next report (`set_split_child_grids`), so the
    /// backend can tell which children that report does not yet count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_grid_seq: Option<u64>,
}

/// Event payload emitted on [`OPEN_FILE_REQUEST_EVENT`]. Matches
/// `TerminalOpenFileRequestPayload` in `src/lib/terminal/agentEvents.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOpenFileRequestPayload {
    pub caller_session_id: String,
    pub repo_path: String,
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Event payload emitted on [`CHILD_CLOSED_EVENT`]. Matches
/// `TerminalChildClosedPayload` in `src/lib/terminal/agentEvents.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalChildClosedPayload {
    pub id: String,
    pub parent_session_id: String,
    pub repo_path: String,
}

/// Abstraction over UI event emission so real runs emit Tauri events while unit
/// tests inspect emitted payloads without constructing a Tauri `AppHandle`.
pub trait OrchestrateUiSink: Send + Sync {
    fn child_spawned(&self, payload: TerminalChildSpawnedPayload);
    fn child_closed(&self, payload: TerminalChildClosedPayload);
    fn open_file_requested(&self, payload: TerminalOpenFileRequestPayload);
    /// An agent started one that may do more than it can.
    fn started_beyond_caller(&self, _start: &crate::agent_start::Beyond) {}
    /// The live Mavi thread `key` of `repo`, where there is a page to have one.
    fn thread_caller(&self, _repo: &str, _key: &str) -> Option<crate::agent_start::Caller> {
        None
    }
    fn session_events(&self, state: &TerminalSessions) -> std::sync::Arc<dyn SessionEvents>;
}

/// Production UI sink backed by a Tauri `AppHandle`.
#[cfg(feature = "gui")]
pub struct AppOrchestrateUiSink<R: tauri::Runtime = tauri::Wry> {
    app: tauri::AppHandle<R>,
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> AppOrchestrateUiSink<R> {
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        Self { app }
    }
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> OrchestrateUiSink for AppOrchestrateUiSink<R> {
    fn child_spawned(&self, payload: TerminalChildSpawnedPayload) {
        if let Err(error) =
            crate::desktop::deliver_to_main(&self.app, CHILD_SPAWNED_EVENT, payload, false)
        {
            log::warn!(target: "terminal", "could not announce spawned child terminal: {error}");
        }
    }

    fn child_closed(&self, payload: TerminalChildClosedPayload) {
        if let Err(error) =
            crate::desktop::deliver_to_main(&self.app, CHILD_CLOSED_EVENT, payload, false)
        {
            log::warn!(target: "terminal", "could not announce closed child terminal: {error}");
        }
    }

    fn open_file_requested(&self, payload: TerminalOpenFileRequestPayload) {
        use tauri::Emitter as _;
        if let Err(error) = self.app.emit(OPEN_FILE_REQUEST_EVENT, payload) {
            log::warn!(target: "terminal", "could not announce terminal open-file request: {error}");
        }
    }

    fn started_beyond_caller(&self, start: &crate::agent_start::Beyond) {
        crate::desktop::announce_beyond_caller(&self.app, start);
    }

    fn thread_caller(&self, repo: &str, key: &str) -> Option<crate::agent_start::Caller> {
        crate::desktop::thread_caller(&self.app, repo, key)
    }

    fn session_events(&self, state: &TerminalSessions) -> std::sync::Arc<dyn SessionEvents> {
        std::sync::Arc::new(crate::terminal::AppEvents::new(
            &self.app,
            state.incidents.clone(),
            state.session_ledger.clone(),
        ))
    }
}

/// Headless [`OrchestrateUiSink`] used when MCP calls `orchestrate` without a
/// running desktop GUI (backed directly by `waylode-ptyd`).
#[cfg(all(unix, not(test)))]
pub(crate) struct HeadlessOrchestrateUiSink;

#[cfg(all(unix, not(test)))]
struct HeadlessSessionEvents {
    orchestration: Arc<OrchestrationRegistry>,
    session_ledger: Arc<crate::terminal::session_ledger::SessionLedger>,
}

#[cfg(all(unix, not(test)))]
impl SessionEvents for HeadlessSessionEvents {
    fn loss(&self, _payload: crate::terminal::TerminalLossPayload) {}

    fn notice(&self, notice: crate::alerts::Notice) {
        self.orchestration.note_hook_lifecycle(&notice);
    }

    fn scan_drops(&self, _dropped: u64) {}

    fn exit(&self, ended: crate::terminal::SessionEnded) {
        self.orchestration
            .mark_ended(&ended.payload.id, ended.payload.exit_code);
        let _ = self.session_ledger.record_exit(
            &ended.payload.id,
            crate::terminal::session_ledger::ExitFacts {
                ended_by_gitpulse: ended.ended_by_gitpulse,
                exit_code: ended.payload.exit_code,
                signal: None,
                error: None,
                reaped: false,
            },
        );
    }
}

#[cfg(all(unix, not(test)))]
impl OrchestrateUiSink for HeadlessOrchestrateUiSink {
    fn child_spawned(&self, _payload: TerminalChildSpawnedPayload) {}

    fn child_closed(&self, _payload: TerminalChildClosedPayload) {}

    fn open_file_requested(&self, _payload: TerminalOpenFileRequestPayload) {}

    fn session_events(&self, state: &TerminalSessions) -> std::sync::Arc<dyn SessionEvents> {
        Arc::new(HeadlessSessionEvents {
            orchestration: state.orchestration.clone(),
            session_ledger: state.session_ledger.clone(),
        })
    }
}

/// Tauri event telling a Mavi thread's page that one of its terminal children
/// needs the user, stopped needing them, or ended.
pub const MAVI_CHILD_STATE_EVENT: &str = "mavi-child-state";

/// Payload of [`MAVI_CHILD_STATE_EVENT`], snake_case on the wire. `state` is
/// `needs_input` (a dialog is open), `cleared` (it was answered while the
/// child lives), `done` (the child exited 0) or `ended` (any other end).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaviChildStatePayload {
    pub thread_id: String,
    pub child_session_id: String,
    pub title: Option<String>,
    pub state: String,
    pub detail: Option<String>,
    pub exit_code: Option<i32>,
}

/// Where [`MaviChildStatePayload`]s go. The app's sink emits a Tauri event;
/// tests record them.
pub trait ChildStateEmitter: Send + Sync {
    fn mavi_child_state(&self, payload: MaviChildStatePayload);
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> ChildStateEmitter for AppOrchestrateUiSink<R> {
    fn mavi_child_state(&self, payload: MaviChildStatePayload) {
        use tauri::Emitter as _;
        if let Err(error) = self.app.emit(MAVI_CHILD_STATE_EVENT, payload) {
            log::warn!(target: "terminal", "could not announce a Manvi child's state: {error}");
        }
    }
}

type ChildEmitterSlot = Mutex<Option<Arc<dyn ChildStateEmitter>>>;

fn emit_child_state(emitter: &ChildEmitterSlot, payload: Option<MaviChildStatePayload>) {
    let Some(payload) = payload else {
        return;
    };
    let sink = emitter
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(sink) = sink {
        sink.mavi_child_state(payload);
    }
}

/// The payload for a child owned by a Mavi thread, `None` for any other.
fn mavi_child_payload(
    session_id: &str,
    record: &OrchestratedRecord,
    state: &str,
    detail: Option<String>,
    exit_code: Option<i32>,
) -> Option<MaviChildStatePayload> {
    let thread = mavi_thread_of_owner(record.parent_session_id.as_deref()?)?;
    Some(MaviChildStatePayload {
        thread_id: thread.to_owned(),
        child_session_id: session_id.to_owned(),
        title: record.title.clone(),
        state: state.to_owned(),
        detail,
        exit_code,
    })
}

/// Mints a fresh 256-bit CSPRNG session capability token (`gpst_<64 lowercase hex>`).
pub(crate) fn mint_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("failed to generate terminal session token: {error}"))?;
    let mut out = String::with_capacity(FULL_TOKEN_LEN);
    out.push_str(SESSION_TOKEN_PREFIX);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

pub(crate) fn is_well_formed_token(token: &str) -> bool {
    let Some(hex) = token.strip_prefix(SESSION_TOKEN_PREFIX) else {
        return false;
    };
    hex.len() == HEX_TOKEN_LEN
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn hash_token(token: &str) -> Result<[u8; 32], String> {
    if !is_well_formed_token(token) {
        return Err(CREDENTIAL_REFUSAL.to_string());
    }
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

pub(crate) fn token_hash_hex(token: &str) -> Result<String, String> {
    let digest = hash_token(token)?;
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

#[cfg(unix)]
fn decode_token_hash_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        *slot = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Scrubs secrets via [`crate::ledger::redact::text`] and replaces any
/// `gpst_<64-hex>` capability token with `[REDACTED]`.
pub(crate) fn scrub_screen_text(raw: &str) -> String {
    let scrubbed = crate::ledger::redact::text(raw);
    scrub_session_tokens(&scrubbed)
}

const MIN_SCRUB_SESSION_TOKEN_HEX: usize = 16;

/// Where each capability token is in `input`.
pub(crate) fn session_token_spans(input: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    input
        .match_indices(SESSION_TOKEN_PREFIX)
        .filter_map(|(start, prefix)| {
            let body = start + prefix.len();
            let hex = input.as_bytes()[body..]
                .iter()
                .take(HEX_TOKEN_LEN)
                .take_while(|b| b.is_ascii_hexdigit())
                .count();
            (hex >= MIN_SCRUB_SESSION_TOKEN_HEX).then_some(start..body + hex)
        })
}

fn scrub_session_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for token in session_token_spans(input) {
        out.push_str(&input[copied..token.start]);
        out.push_str(crate::ledger::redact::REDACTED);
        copied = token.end;
    }
    out.push_str(&input[copied..]);
    out
}

fn nz_u16(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value.max(1)).expect("clamped >= 1")
}

fn discard_sink() -> OutputSink {
    OutputSink::from_fn(|_, _| Ok(()))
}

#[derive(Debug, Clone)]
pub(crate) struct RecordedCommandBlock {
    command: Option<String>,
    output: String,
    exit_code: Option<i32>,
    tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OscCaptureState {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BlockCapturePhase {
    #[default]
    Idle,
    Command,
    Output,
}

#[derive(Debug, Default)]
struct CommandBlockRecorder {
    osc_state: OscCaptureState,
    osc_buf: Vec<u8>,
    osc_overflow: bool,
    phase: BlockCapturePhase,
    cmd_buf: Vec<u8>,
    out_buf: Vec<u8>,
    pending_cmd: Option<String>,
    blocks: VecDeque<RecordedCommandBlock>,
    total_recorded: u64,
}

impl CommandBlockRecorder {
    fn render_fragment(raw: &[u8], rows: u16, cols: u16) -> String {
        if raw.is_empty() {
            return String::new();
        }
        let mut parser = vt100::Parser::new(
            nz_u16(rows.max(4)),
            nz_u16(cols.max(20)),
            PARSER_SCROLLBACK_ROWS,
        );
        parser.process(raw);
        let mut lines = extract_parser_logical_lines(&parser);
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        scrub_screen_text(&lines.join("\n"))
    }

    fn push_raw_byte(&mut self, byte: u8) {
        match self.phase {
            BlockCapturePhase::Idle => {}
            BlockCapturePhase::Command => {
                if self.cmd_buf.len() < MAX_BLOCK_CMD_BYTES {
                    self.cmd_buf.push(byte);
                }
            }
            BlockCapturePhase::Output => {
                if self.out_buf.len() < MAX_BLOCK_RAW_BYTES {
                    self.out_buf.push(byte);
                }
            }
        }
    }

    fn handle_osc(&mut self, cols: u16) {
        if self.osc_overflow {
            return;
        }
        let Ok(raw) = std::str::from_utf8(&self.osc_buf) else {
            return;
        };
        let Some(rest) = raw.strip_prefix("133;") else {
            return;
        };
        let mut parts = rest.trim().split(';');
        match parts.next() {
            Some("A") => {
                self.phase = BlockCapturePhase::Idle;
                self.cmd_buf.clear();
                self.pending_cmd = None;
            }
            Some("B") => {
                self.phase = BlockCapturePhase::Command;
                self.cmd_buf.clear();
                self.out_buf.clear();
                self.pending_cmd = None;
            }
            Some("C") => {
                if self.phase == BlockCapturePhase::Command && !self.cmd_buf.is_empty() {
                    let rendered = Self::render_fragment(&self.cmd_buf, 8, cols);
                    let trimmed = rendered
                        .lines()
                        .last()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    self.pending_cmd = trimmed;
                }
                self.cmd_buf.clear();
                self.out_buf.clear();
                self.phase = BlockCapturePhase::Output;
            }
            Some("D") => {
                if self.phase != BlockCapturePhase::Output {
                    return;
                }
                let exit_code = parts
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.parse::<i32>().ok());
                let tag = parts
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let mut output = Self::render_fragment(&self.out_buf, 24, cols);
                if output.len() > MAX_READ_BYTES {
                    let mut cut = output.len().saturating_sub(MAX_READ_BYTES);
                    while cut < output.len() && !output.is_char_boundary(cut) {
                        cut += 1;
                    }
                    output = output[cut..].to_string();
                }
                self.blocks.push_back(RecordedCommandBlock {
                    command: self.pending_cmd.take(),
                    output,
                    exit_code,
                    tag,
                });
                while self.blocks.len() > MAX_RECORDED_BLOCKS {
                    self.blocks.pop_front();
                }
                self.total_recorded = self.total_recorded.saturating_add(1);
                self.out_buf.clear();
                self.phase = BlockCapturePhase::Idle;
            }
            _ => {}
        }
    }

    fn feed(&mut self, bytes: &[u8], cols: u16) {
        for &byte in bytes {
            match self.osc_state {
                OscCaptureState::Ground => {
                    if byte == 0x1b {
                        self.osc_state = OscCaptureState::Esc;
                    } else {
                        self.push_raw_byte(byte);
                    }
                }
                OscCaptureState::Esc => {
                    if byte == b']' {
                        self.osc_state = OscCaptureState::Osc;
                        self.osc_buf.clear();
                        self.osc_overflow = false;
                    } else {
                        self.push_raw_byte(0x1b);
                        if byte == 0x1b {
                            // Keep Esc state for sequential ESC ESC bytes.
                        } else {
                            self.push_raw_byte(byte);
                            self.osc_state = OscCaptureState::Ground;
                        }
                    }
                }
                OscCaptureState::Osc => {
                    if byte == 0x07 {
                        self.handle_osc(cols);
                        self.osc_state = OscCaptureState::Ground;
                    } else if byte == 0x1b {
                        self.osc_state = OscCaptureState::OscEsc;
                    } else if self.osc_buf.len() < 512 {
                        self.osc_buf.push(byte);
                    } else {
                        self.osc_overflow = true;
                    }
                }
                OscCaptureState::OscEsc => {
                    if byte == b'\\' {
                        self.handle_osc(cols);
                        self.osc_state = OscCaptureState::Ground;
                    } else if byte == 0x1b {
                        self.push_osc_byte(0x1b);
                    } else {
                        self.push_osc_byte(0x1b);
                        self.push_osc_byte(byte);
                        self.osc_state = OscCaptureState::Osc;
                    }
                }
            }
        }
    }

    /// Forgets what the bytes dropped in a gap may have left half-read (an
    /// escape or OSC sequence) and keeps everything else: a command in flight
    /// keeps its phase, so its `133;D` after the gap still records the block
    /// (with the output the gap spared) instead of being ignored as stray.
    fn resync(&mut self) {
        self.osc_state = OscCaptureState::Ground;
        self.osc_buf.clear();
        self.osc_overflow = false;
    }

    fn push_osc_byte(&mut self, byte: u8) {
        if self.osc_buf.len() < 512 {
            self.osc_buf.push(byte);
        } else {
            self.osc_overflow = true;
        }
    }

    fn last_completed(&self) -> Option<&RecordedCommandBlock> {
        self.blocks.back()
    }

    fn find_by_tag(&self, tag: &str) -> Option<&RecordedCommandBlock> {
        self.blocks
            .iter()
            .rev()
            .find(|blk| blk.tag.as_deref() == Some(tag))
    }

    fn has_tag(&self, tag: &str) -> bool {
        self.find_by_tag(tag).is_some()
    }
}

/// What a shell an agent has just started still has to show before anything is
/// typed into it.
struct Startup {
    since: Instant,
    /// The key its integration reports its prompt with; `None` for a shell
    /// that reports none.
    prompt_key: Option<String>,
    /// The key has been seen. What the shell prints afterwards changes nothing.
    reported: bool,
    /// A `send` or `exec` has done its one wait.
    waited: bool,
}

impl Startup {
    /// Whether this shell reports its prompt and has not done so yet.
    fn prompt_unreported(&self) -> bool {
        self.prompt_key.is_some() && !self.reported
    }

    fn note_report(&mut self, key: Option<&str>) {
        self.reported |= key.is_some() && self.prompt_key.as_deref() == key;
    }
}

struct OrchestratedRecord {
    /// Set for a shell this app started for an agent.
    startup: Option<Startup>,
    /// What started this process reports its shell's prompt.
    host_reports_prompts: bool,
    token_hash: Option<[u8; 32]>,
    parent_session_id: Option<String>,
    repo_path: String,
    cwd: String,
    launcher: String,
    title: Option<String>,
    name: Option<String>,
    labels: BTreeMap<String, String>,
    outlive_parent: bool,
    pool_id: Option<String>,
    pool_token_hash: Option<[u8; 32]>,
    provider_session_id: Option<String>,
    last_human_input_ms: Option<u64>,
    human_dirty_prompt: bool,
    /// An agent's text reached the line and its Enter was held back.
    unsubmitted: bool,
    /// A hook of the agent in this session has reported since it started.
    hook_seen: bool,
    /// Set once a report has come that only a set of hooks carrying
    /// `PermissionRequest` sends (`session_start`, or the request itself), so
    /// that other reports from an older set do not count as its dialogs being
    /// seen.
    hooks_wired: bool,
    /// Permissions asked for (`PermissionRequest`) and not yet seen to be
    /// answered, each by the call it names. Holds input only: it raises no
    /// banner, since another hook may approve the call with no dialog.
    asked: Vec<Asked>,
    /// The agent session whose dialog `permission_prompt` reported, when it
    /// said which.
    prompted_by: Option<String>,
    /// The agent sessions whose hooks reported from this terminal, each with its own turn.
    agents: AgentsHere,
    /// The last status was reported by a hook that named no agent session, while the shell ran a
    /// command: it is over with that command, and no entry in `agents` tells so.
    #[cfg_attr(not(unix), allow(dead_code))]
    unnamed_in_command: bool,
    /// A person typed into the open dialog, so a digit may now be text.
    dialog_typed: bool,
    last_agent_input_ms: Option<u64>,
    needs_transcript_refresh: bool,
    rows: u16,
    cols: u16,
    /// The grids of the panes that would show this session's next split
    /// children, in spawn order, as the view last reported them
    /// (`set_split_child_grids`). That layout does not hold the children in
    /// `split_grid_unseen`, so a split child spawned takes the entry after
    /// them: children spawned back to back, before the view has laid the first
    /// one out, each start at their own pane's grid. Empty: the view would not
    /// split (cramped, full, hidden) or has said nothing; a child past the end
    /// starts at this session's own grid.
    split_child_grids: Vec<(u16, u16)>,
    /// The last sequence number given to a split child.
    split_grid_seq: u64,
    /// Every split child this session has spawned that the latest report does
    /// not count: in flight, or announced and not yet laid out by the view. A
    /// child takes the report's entry at this list's length, whether or not the
    /// report has one, so a failed spawn (which leaves the list) hands its
    /// place to the next child without any grid being put back.
    split_grid_unseen: Vec<SplitGridUnseen>,
    ended: bool,
    exit_code: Option<i32>,
    observed_bytes: u64,
    baseline_event_seq: u64,
    parser: Option<vt100::Parser>,
    #[cfg_attr(not(unix), allow(dead_code))]
    host_scanner: Option<crate::alerts::scan::Scanner>,
    blocks: Option<CommandBlockRecorder>,
    telemetry: SharedSessionTelemetry,
    rate_permit: Option<crate::workbench::rate_governor::RatePermit>,
    /// What the session is, minted at spawn ([`OrchestrationRegistry::bind_identity`]).
    /// Absent for a session restored from the terminal host, which carries no
    /// identity until the ledger does (spec 004 T-15).
    posture: Option<super::session_identity::SessionPosture>,
    isolation_posture: crate::isolation::policy::IsolationPosture,
    /// The permission mode it was started in, when Waylode chose one. Not kept
    /// by the terminal host: [`start_caller`] then asks the ledger.
    launch_mode: Option<String>,
}

/// The app's telemetry scanner over the output it mirrors from the terminal
/// host. It reads no agent dialogs: the host reads them (it sees every
/// session, attached or not) and says so in a notice, which
/// [`OrchestrationRegistry::note_prompt_notice`] takes.
fn host_scanner() -> crate::alerts::scan::Scanner {
    let mut scanner = crate::alerts::scan::Scanner::new();
    scanner.set_agent_prompts(false);
    scanner
}

#[cfg(unix)]
fn apply_scanner_telemetry(
    scanner: &mut crate::alerts::scan::Scanner,
    telemetry: &SharedSessionTelemetry,
    bytes: &[u8],
    mut startup: Option<&mut Startup>,
) {
    let _ = scanner.feed(bytes);
    let events = scanner.drain_telemetry();
    if events.is_empty() {
        return;
    }
    for event in &events {
        if let (Some(startup), crate::alerts::scan::TelemetryEvent::ShellPrompt(key)) =
            (startup.as_deref_mut(), event)
        {
            startup.note_report(Some(key));
        }
    }
    let (lock, cvar) = &**telemetry;
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (notify, _, _) = crate::terminal::apply_telemetry_events(&mut state, events);
    if notify {
        cvar.notify_all();
    }
}

#[derive(Default)]
struct RegistryInner {
    sessions: HashMap<String, OrchestratedRecord>,
    ended_children: VecDeque<String>,
    pool_hashes: HashMap<(String, String), [u8; 32]>,
}

/// Thread-safe registry of session capability tokens, Option A parent->child
/// lineage edges, and headless `vt100` screens for orchestrated child sessions.
///
/// Output is not parsed where it is delivered. [`Self::observe_output`] and
/// [`Self::observe_output_from_host`] queue it on [`ScreenFeed`] and return;
/// one `terminal-screen-parse` worker applies it to the screens, in order per
/// session, so a flood never holds the delivery thread (or another session's
/// reader) behind the registry lock while it is parsed. Readers call
/// [`Self::sync_screen`] to wait, bounded, for the screen to reach the bytes
/// already delivered, and `Read`/`Wait`/`Exec` replies carry a `screen` object
/// saying whether it is complete.
pub(crate) type ParentExitCloser = Arc<dyn Fn(&str, Vec<String>) + Send + Sync>;

#[derive(Default)]
pub struct OrchestrationRegistry {
    inner: Arc<Mutex<RegistryInner>>,
    changed: Arc<Condvar>,
    feed: Arc<ScreenFeed>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Where `mavi-child-state` goes; set once the app exists.
    child_emitter: Arc<ChildEmitterSlot>,
    /// Triggered out-of-band when a PTY parent exits with `!outlive_parent` children.
    parent_exit_closer: Mutex<Option<ParentExitCloser>>,
}

/// What a reader got from [`OrchestrationRegistry::sync_screen`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenSync {
    /// The screen reflects every byte that was delivered when the wait began
    /// (always true for a session with no screen).
    pub caught_up: bool,
}

impl Drop for OrchestrationRegistry {
    fn drop(&mut self) {
        self.feed.shutdown();
        let worker = self
            .worker
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

/// Applies one batch of a session's output to its screen, block recorder and
/// (for a host session) telemetry scanner. Holds the registry lock for that
/// one batch only (`BATCH_BYTES`), so a reader waits behind at most one.
fn apply_screen_batch(
    inner: &Mutex<RegistryInner>,
    feed: &ScreenFeed,
    batch: &Batch,
    child_emitter: &ChildEmitterSlot,
) {
    let mut guard = inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A reset since the batch was taken means a screen rebuilt from a replay
    // already covers these bytes.
    if !feed.is_current(batch) {
        return;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut dialog_over: Option<DialogOver> = None;
    if let Some(record) = guard.sessions.get_mut(&batch.session) {
        let (rows, cols) = (record.rows, record.cols);
        if record.parser.is_some() {
            if batch.resync {
                // Bytes were dropped (or a parse failed) ahead of this batch:
                // the old screen may be inside an escape sequence they opened,
                // so it is replaced rather than fed across the gap.
                record.parser = Some(vt100::Parser::new(
                    nz_u16(rows),
                    nz_u16(cols),
                    PARSER_SCROLLBACK_ROWS,
                ));
                if let Some(blocks) = record.blocks.as_mut() {
                    blocks.resync();
                }
                if record.host_scanner.is_some() {
                    record.host_scanner = Some(host_scanner());
                }
            }
            if let Some(parser) = record.parser.as_mut() {
                parser.process(&batch.bytes);
            }
            if let Some(blocks) = record.blocks.as_mut() {
                blocks.feed(&batch.bytes, cols);
            }
            record.observed_bytes = record
                .observed_bytes
                .saturating_add(batch.dropped_before)
                .saturating_add(batch.bytes.len() as u64);
            if !batch.bytes.is_empty() {
                if let Ok(mut tel) = record.telemetry.0.lock() {
                    tel.last_output_ms = clock_ms();
                }
            }
            #[cfg(unix)]
            {
                if batch.scan {
                    if let Some(scanner) = record.host_scanner.as_mut() {
                        apply_scanner_telemetry(
                            scanner,
                            &record.telemetry,
                            &batch.bytes,
                            record.startup.as_mut(),
                        );
                        dialog_over = doubt_killed_agents(&batch.session, record);
                    }
                }
            }
        }
    }
    feed.applied(batch);
    drop(guard);
    if let Some(over) = dialog_over {
        over.tell(child_emitter, true);
    }
}

/// Puts the turns of the agents in doubt that ran in a command of a shell that is back at its line.
/// One that was killed reported no end of its turn, its dialog is gone with it, and the next agent
/// there is not one that it started. One that was left running in the background works on.
#[cfg(unix)]
fn doubt_killed_agents(session_id: &str, record: &mut OrchestratedRecord) -> Option<DialogOver> {
    let mut tel = record
        .telemetry
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut left = Vec::new();
    // The status of an agent that names no session is all that is known of its turn.
    let mut lost_turn = record.unnamed_in_command && !tel.command_running;
    record.unnamed_in_command &= !lost_turn;
    for agent in &mut record.agents.list {
        if command_is_over(agent, &tel) {
            left.push(agent.session.clone());
            lost_turn |= agent.turn.is_some();
            agent.in_command = false;
            agent.in_doubt = true;
            agent.line = false;
        }
    }
    for session in &left {
        record.agents.nothing_put_back_by(session);
    }
    let says_work = tel.herdr_status.as_ref().is_some_and(|s| at_work(s.state));
    if lost_turn && says_work && !record.agents.any_in_turn() {
        crate::terminal::apply_telemetry_events(
            &mut tel,
            vec![crate::alerts::scan::TelemetryEvent::Osc7501Clear],
        );
        record.telemetry.1.notify_all();
    }
    drop(tel);
    if left.is_empty() {
        return None;
    }
    let agents = &record.agents.list;
    let stays = |by: &Option<String>| {
        by.as_ref()
            .is_some_and(|by| !left.contains(by) && agents.iter().any(|a| a.session == *by))
    };
    record.asked.retain(|asked| stays(&asked.by));
    if stays(&record.prompted_by) {
        return None;
    }
    record.prompted_by = None;
    record.dialog_typed = false;
    DialogOver::take(session_id, record)
}

fn run_screen_worker(
    inner: &Mutex<RegistryInner>,
    changed: &Condvar,
    feed: &ScreenFeed,
    child_emitter: &ChildEmitterSlot,
) {
    while let Some(batch) = feed.take() {
        let applied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            apply_screen_batch(inner, feed, &batch, child_emitter);
        }));
        if let Err(panic) = applied {
            // The batch is lost and the screen it was part of cannot be
            // trusted: readers see it as a gap, never as a clean screen.
            log::error!(
                target: "terminal",
                "a terminal screen parse panicked, the screen resyncs: {}",
                crate::supervisor::payload_text(panic.as_ref())
            );
            feed.failed(&batch);
        }
        changed.notify_all();
    }
}

/// `(parent_session_id, name, labels)` of a registered session.
pub(crate) type ListingMeta = (Option<String>, Option<String>, BTreeMap<String, String>);

impl OrchestrationRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts the screen worker the first time a session has a screen. A
    /// registry that never tracks one (most unit tests) never starts a thread.
    fn ensure_worker(&self) {
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if worker.is_some() {
            return;
        }
        let (inner, changed, feed) = (self.inner.clone(), self.changed.clone(), self.feed.clone());
        let child_emitter = self.child_emitter.clone();
        match crate::supervisor::spawn_service("terminal-screen-parse", move || {
            run_screen_worker(&inner, &changed, &feed, &child_emitter);
        }) {
            Ok(handle) => *worker = Some(handle),
            Err(error) => log::error!(
                target: "terminal",
                "the terminal screen worker could not start, screens will report lag: {error}"
            ),
        }
    }

    /// Waits, for at most `budget`, until `session_id`'s screen reflects every
    /// byte delivered when this was called. A flood that keeps arriving does
    /// not move the target, so the wait ends. `caught_up: false` means the
    /// budget ran out first; the caller answers from the screen it has and
    /// reports [`Self::screen_status`].
    pub(crate) fn sync_screen(&self, session_id: &str, budget: Duration) -> ScreenSync {
        let Some(target) = self.feed.lag(session_id).map(|lag| lag.delivered) else {
            return ScreenSync { caught_up: true };
        };
        let deadline = Instant::now() + budget;
        let mut inner = self.lock();
        loop {
            // The worker advances `parsed` while holding this lock, so a check
            // made under it cannot miss the wake-up that follows.
            let Some(Lag { parsed, .. }) = self.feed.lag(session_id) else {
                return ScreenSync { caught_up: true };
            };
            if parsed >= target {
                return ScreenSync { caught_up: true };
            }
            let now = Instant::now();
            if now >= deadline {
                return ScreenSync { caught_up: false };
            }
            let slice = (deadline - now).min(Duration::from_millis(50));
            inner = self
                .changed
                .wait_timeout(inner, slice)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    /// How complete `session_id`'s screen is right now, for a reply: `null`
    /// when the session has no screen, otherwise whether it reflects every
    /// byte delivered, how many it trails by, and how many bytes were dropped
    /// (making the screen a rebuild across a gap) since it was last replayed.
    pub(crate) fn screen_status(&self, session_id: &str) -> Value {
        match self.feed.lag(session_id) {
            Some(lag) => json!({
                "complete": lag.complete(),
                "lag_bytes": lag.lag_bytes(),
                "gap_bytes": lag.gap_bytes,
            }),
            None => Value::Null,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_session(
        &self,
        session_id: &str,
        token: &str,
        repo_path: &Path,
        cwd: &Path,
        launcher: &str,
        rows: u16,
        cols: u16,
        telemetry: SharedSessionTelemetry,
        child_meta: Option<ChildSpawnMeta>,
    ) -> Result<(), String> {
        let digest = hash_token(token)?;
        let canonical_repo = std::fs::canonicalize(repo_path)
            .unwrap_or_else(|_| repo_path.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let size = bounded_pty_size(rows, cols);
        let (
            parent_session_id,
            effective_launcher,
            title,
            name,
            labels,
            outlive_parent,
            pool_id,
            pool_token_hash,
        ) = match child_meta {
            Some(meta) => (
                Some(meta.parent_session_id),
                meta.launcher,
                meta.title,
                meta.name,
                meta.labels,
                meta.outlive_parent,
                meta.pool_id,
                meta.pool_token_hash,
            ),
            None => (
                None,
                launcher.to_owned(),
                None,
                None,
                BTreeMap::new(),
                false,
                None,
                None,
            ),
        };
        let track_screen = parent_session_id.is_some() || effective_launcher == "shell";
        let parser = track_screen.then(|| {
            vt100::Parser::new(nz_u16(size.rows), nz_u16(size.cols), PARSER_SCROLLBACK_ROWS)
        });
        let host_scanner = track_screen.then(host_scanner);
        let blocks = track_screen.then(CommandBlockRecorder::default);
        let mut inner = self.lock();
        inner.sessions.insert(
            session_id.to_owned(),
            OrchestratedRecord {
                startup: None,
                host_reports_prompts: false,
                token_hash: Some(digest),
                parent_session_id,
                repo_path: canonical_repo,
                cwd: cwd.to_string_lossy().into_owned(),
                launcher: effective_launcher,
                title,
                name,
                labels,
                outlive_parent,
                pool_id,
                pool_token_hash,
                provider_session_id: None,
                last_human_input_ms: None,
                human_dirty_prompt: false,
                unsubmitted: false,
                hook_seen: false,
                hooks_wired: false,
                asked: Vec::new(),
                prompted_by: None,
                agents: AgentsHere::default(),
                unnamed_in_command: false,
                dialog_typed: false,
                last_agent_input_ms: None,
                needs_transcript_refresh: false,
                rows: size.rows,
                cols: size.cols,
                split_child_grids: Vec::new(),
                split_grid_seq: 0,
                split_grid_unseen: Vec::new(),
                ended: false,
                exit_code: None,
                observed_bytes: 0,
                baseline_event_seq: 0,
                parser,
                host_scanner,
                blocks,
                telemetry,
                rate_permit: None,
                posture: None,
                isolation_posture: crate::isolation::policy::IsolationPosture::Native,
                launch_mode: None,
            },
        );
        if track_screen {
            self.feed.register(session_id);
        } else {
            self.feed.forget(session_id);
        }
        drop(inner);
        if track_screen {
            self.ensure_worker();
        }
        self.changed.notify_all();
        Ok(())
    }

    /// Binds the identity minted at spawn to its registered session.
    pub(crate) fn bind_identity(
        &self,
        session_id: &str,
        identity: super::session_identity::SessionIdentity,
    ) {
        if let Some(record) = self.lock().sessions.get_mut(session_id) {
            record.posture = Some(super::session_identity::SessionPosture::new(identity));
        }
    }

    /// The identity a session was minted with, when it has one.
    pub(crate) fn identity_of(
        &self,
        session_id: &str,
    ) -> Option<super::session_identity::SessionIdentity> {
        self.lock()
            .sessions
            .get(session_id)
            .and_then(|record| record.posture.as_ref())
            .map(|posture| posture.identity.clone())
    }

    pub(crate) fn set_session_isolation_posture(
        &self,
        session_id: &str,
        posture: crate::isolation::policy::IsolationPosture,
    ) {
        let mut inner = self.lock();
        if let Some(rec) = inner.sessions.get_mut(session_id) {
            rec.isolation_posture = posture;
        }
    }

    pub(crate) fn set_session_launch_mode(&self, session_id: &str, mode: Option<String>) {
        if let Some(rec) = self.lock().sessions.get_mut(session_id) {
            rec.launch_mode = mode;
        }
    }

    #[cfg(test)]
    pub(crate) fn session_isolation_posture(
        &self,
        session_id: &str,
    ) -> Option<crate::isolation::policy::IsolationPosture> {
        self.lock()
            .sessions
            .get(session_id)
            .map(|rec| rec.isolation_posture)
    }

    pub(crate) fn notify_changed(&self) {
        self.changed.notify_all();
    }

    /// Resets an orchestrated child's `vt100` screen right before `gitpulse-ptyd`
    /// streams its ring replay on `Attach`, `AttachTracked`, or reconnect so
    /// replayed bytes never duplicate onto an already-populated grid.
    #[cfg(unix)]
    pub(crate) fn reset_parser_for_attach_replay(&self, session_id: &str, rows: u16, cols: u16) {
        let size = bounded_pty_size(rows, cols);
        let mut inner = self.lock();
        if let Some(record) = inner.sessions.get_mut(session_id) {
            record.rows = size.rows;
            record.cols = size.cols;
            if record.parser.is_some() {
                record.parser = Some(vt100::Parser::new(
                    nz_u16(size.rows),
                    nz_u16(size.cols),
                    PARSER_SCROLLBACK_ROWS,
                ));
                if record.blocks.is_some() {
                    record.blocks = Some(CommandBlockRecorder::default());
                }
                record.observed_bytes = 0;
                // Queued bytes predate the replay and are covered by it.
                self.feed.reset(session_id);
                self.changed.notify_all();
            }
        }
    }

    /// Restores parent/child lineage, RAM-only caller capability token digests,
    /// and OSC telemetry from `gitpulse-ptyd` across app restarts or socket
    /// reconnects.
    #[cfg(unix)]
    pub(crate) fn adopt_hosted_sessions(&self, snapshots: &[crate::terminal::HostedSessionMeta]) {
        if snapshots.is_empty() {
            return;
        }
        let mut inner = self.lock();
        let mut tracked = false;
        for snap in snapshots {
            let size = bounded_pty_size(snap.rows, snap.cols);
            let canonical_repo = std::fs::canonicalize(&snap.repo)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| snap.repo.clone());
            let decoded_hash = snap
                .token_hash_hex
                .as_deref()
                .and_then(decode_token_hash_hex);
            if let Some(existing) = inner.sessions.get_mut(&snap.session_id) {
                existing.rows = size.rows;
                existing.cols = size.cols;
                if existing.token_hash.is_none() && !existing.ended {
                    existing.token_hash = decoded_hash;
                }
                if existing.parent_session_id.is_none() {
                    existing.parent_session_id = snap.parent_session_id.clone();
                }
                existing.isolation_posture = snap.isolation_posture;
                let mut tel = existing
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if snap.telemetry.event_seq >= tel.event_seq {
                    *tel = snap.telemetry.clone();
                }
                continue;
            }
            let effective_launcher = snap
                .child_launcher
                .clone()
                .unwrap_or_else(|| snap.launcher.clone());
            let is_child = snap.parent_session_id.is_some();
            let track_screen = is_child || effective_launcher == "shell";
            if track_screen {
                self.feed.register(&snap.session_id);
                tracked = true;
            }
            let host_scanner = track_screen.then(host_scanner);
            let telemetry = crate::terminal::new_shared_telemetry();
            *telemetry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = snap.telemetry.clone();
            inner.sessions.insert(
                snap.session_id.clone(),
                OrchestratedRecord {
                    startup: None,
                    host_reports_prompts: false,
                    token_hash: decoded_hash,
                    parent_session_id: snap.parent_session_id.clone(),
                    repo_path: canonical_repo,
                    cwd: snap.cwd.clone(),
                    launcher: effective_launcher,
                    title: snap.child_title.clone(),
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                    provider_session_id: None,
                    last_human_input_ms: None,
                    human_dirty_prompt: false,
                    unsubmitted: false,
                    hook_seen: false,
                    hooks_wired: false,
                    asked: Vec::new(),
                    prompted_by: None,
                    agents: AgentsHere::default(),
                    unnamed_in_command: false,
                    dialog_typed: false,
                    last_agent_input_ms: None,
                    needs_transcript_refresh: false,
                    rows: size.rows,
                    cols: size.cols,
                    split_child_grids: Vec::new(),
                    split_grid_seq: 0,
                    split_grid_unseen: Vec::new(),
                    ended: snap.telemetry.ended,
                    exit_code: snap.telemetry.last_exit_code,
                    observed_bytes: 0,
                    baseline_event_seq: snap.telemetry.event_seq,
                    parser: track_screen.then(|| {
                        vt100::Parser::new(
                            nz_u16(size.rows),
                            nz_u16(size.cols),
                            PARSER_SCROLLBACK_ROWS,
                        )
                    }),
                    host_scanner,
                    blocks: track_screen.then(CommandBlockRecorder::default),
                    telemetry,
                    rate_permit: None,
                    posture: None,
                    isolation_posture: snap.isolation_posture,
                    launch_mode: None,
                },
            );
        }
        drop(inner);
        if tracked {
            self.ensure_worker();
        }
        self.changed.notify_all();
    }

    /// Returns the [`ListingMeta`] stored for `session_id` so UI session
    /// listings reflect granted parentage and aliases.
    pub(crate) fn listing_meta(&self, session_id: &str) -> Option<ListingMeta> {
        let inner = self.lock();
        inner.sessions.get(session_id).map(|r| {
            (
                r.parent_session_id.clone(),
                r.name.clone(),
                r.labels.clone(),
            )
        })
    }

    pub(crate) fn telemetry_for(&self, session_id: &str) -> Option<SharedSessionTelemetry> {
        self.lock()
            .sessions
            .get(session_id)
            .map(|r| r.telemetry.clone())
    }

    pub(crate) fn remove_aborted(&self, session_id: &str) {
        self.lock().sessions.remove(session_id);
        self.feed.forget(session_id);
        self.changed.notify_all();
    }

    /// Queues raw PTY output bytes for an orchestrated child's or shell's
    /// `vt100` screen and returns at once; the screen worker applies them and
    /// wakes any parent `Wait` caller. No-op for sessions with no screen.
    pub(crate) fn observe_output(&self, session_id: &str, bytes: &[u8]) {
        self.feed.push(session_id, bytes, false);
    }

    /// Queues raw PTY output bytes arriving from `gitpulse-ptyd` (`HostClient`)
    /// for both the child's `vt100` screen and its OSC telemetry scanner so
    /// `gitpulse-ptyd` and in-process sessions expose identical `Wait`/`Read`
    /// telemetry. Returns at once, like [`Self::observe_output`].
    #[cfg(unix)]
    pub(crate) fn observe_output_from_host(&self, session_id: &str, bytes: &[u8]) {
        self.feed.push(session_id, bytes, true);
    }

    /// Keeps an orchestrated child's `vt100` grid dimensions aligned with PTY resizes.
    pub(crate) fn resize(&self, session_id: &str, rows: u16, cols: u16) {
        let size = bounded_pty_size(rows, cols);
        let mut inner = self.lock();
        if let Some(record) = inner.sessions.get_mut(session_id) {
            record.rows = size.rows;
            record.cols = size.cols;
            if let Some(parser) = record.parser.as_mut() {
                parser
                    .screen_mut()
                    .set_size(nz_u16(size.rows), nz_u16(size.cols));
            }
        }
    }

    /// Records the grids the view will give `session_id`'s next split children,
    /// in spawn order, replacing what it said before; empty says it will give
    /// none. Only the first `MAX_SPLIT_CHILD_HINTS` are kept. A session this
    /// registry does not know answers `false`: the report is for a session that
    /// is gone, or one the registry has not adopted yet, and the view must send
    /// it again.
    ///
    /// `seen_seq` is the highest `split_grid_seq` below which the view has laid
    /// out every child of this session (0: none), and `seen_seqs` the ones it
    /// has laid out above it: two spawns can be announced out of order, so one
    /// high-water mark cannot describe a gap. The report was computed from a
    /// layout holding exactly those children, so a split child outside them,
    /// whose event the view has not handled yet, is a pane the report counts
    /// as free: the next child takes the entry after that many
    /// (`child_spawn_grid`). One announced longer ago than
    /// `SPLIT_GRID_UNSEEN_TTL` is not counted (its event is lost, or the view
    /// reloaded and starts counting again).
    #[cfg(test)]
    pub(crate) fn set_split_child_grids(
        &self,
        session_id: &str,
        grids: &[(u16, u16)],
        seen_seq: u64,
    ) -> bool {
        self.set_split_child_grids_seen(session_id, grids, seen_seq, &[])
    }

    /// `set_split_child_grids` with the seqs the view has laid out above `seen_seq`.
    pub(crate) fn set_split_child_grids_seen(
        &self,
        session_id: &str,
        grids: &[(u16, u16)],
        seen_seq: u64,
        seen_seqs: &[u64],
    ) -> bool {
        let mut inner = self.lock();
        let Some(record) = inner.sessions.get_mut(session_id) else {
            return false;
        };
        record
            .split_grid_unseen
            .retain(|unseen| unseen.seq > seen_seq && !seen_seqs.contains(&unseen.seq));
        record.expire_split_grid_unseen();
        record.split_child_grids = grids
            .iter()
            .take(MAX_SPLIT_CHILD_HINTS)
            .map(|&(rows, cols)| {
                let size = bounded_pty_size(rows, cols);
                (size.rows, size.cols)
            })
            .collect();
        true
    }

    /// Takes a place for a split child of `session_id`: the entry of the
    /// latest report after the children it does not count, if it has one.
    fn take_split_child_slot(&self, session_id: &str) -> Option<(u64, Option<(u16, u16)>)> {
        let mut inner = self.lock();
        let record = inner.sessions.get_mut(session_id)?;
        let grid = record
            .split_child_grids
            .get(record.split_grid_unseen.len())
            .copied();
        record.split_grid_seq += 1;
        let seq = record.split_grid_seq;
        record.split_grid_unseen.push(SplitGridUnseen {
            seq,
            announced_at: None,
        });
        record.bound_split_grid_unseen();
        Some((seq, grid))
    }

    /// The view is about to be told of the child that took `seq`.
    fn announce_split_child(&self, session_id: &str, seq: u64) {
        if let Some(record) = self.lock().sessions.get_mut(session_id) {
            if let Some(unseen) = record
                .split_grid_unseen
                .iter_mut()
                .find(|unseen| unseen.seq == seq)
            {
                unseen.announced_at = Some(Instant::now());
            }
        }
    }

    /// A child that never reached the view is not laid out, so no report is
    /// waiting on it: its place goes to the next child.
    fn forget_split_child(&self, session_id: &str, seq: u64) {
        if let Some(record) = self.lock().sessions.get_mut(session_id) {
            record.split_grid_unseen.retain(|unseen| unseen.seq != seq);
        }
    }

    /// Revokes `session_id`'s caller token immediately on exit. Non-child
    /// sessions are removed once exited; orchestrated children retain their
    /// final `vt100` screen (bounded to `MAX_ENDED_CHILDREN`) so their parent
    /// can complete a post-exit `wait` or `read`.
    pub(crate) fn mark_ended(&self, session_id: &str, exit_code: Option<i32>) {
        let mut inner = self.lock();
        let mut announce = None;
        let mut succeeded_launcher: Option<String> = None;
        let (retain, released_permit) = match inner.sessions.get_mut(session_id) {
            Some(record) => {
                if !record.ended {
                    let state = if exit_code == Some(0) {
                        "done"
                    } else {
                        "ended"
                    };
                    announce = mavi_child_payload(session_id, record, state, None, exit_code);
                }
                let permit = record.rate_permit.take();
                if exit_code == Some(0) && record.launcher != "shell" {
                    succeeded_launcher = Some(record.launcher.clone());
                }
                record.token_hash = None;
                record.ended = true;
                record.exit_code = exit_code;
                // Nobody can answer a dialog in a session that is gone.
                crate::terminal::clear_agent_prompt(
                    &mut record
                        .telemetry
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                (
                    record.parent_session_id.is_some() || record.launcher == "shell",
                    permit,
                )
            }
            None => return,
        };
        if retain {
            if !inner.ended_children.iter().any(|id| id == session_id) {
                inner.ended_children.push_back(session_id.to_owned());
            }
            while inner.ended_children.len() > MAX_ENDED_CHILDREN {
                if let Some(evicted) = inner.ended_children.pop_front() {
                    if inner.sessions.get(&evicted).is_some_and(|rec| {
                        rec.ended && (rec.parent_session_id.is_some() || rec.launcher == "shell")
                    }) {
                        inner.sessions.remove(&evicted);
                        self.feed.forget(&evicted);
                    }
                }
            }
        } else {
            inner.sessions.remove(session_id);
            self.feed.forget(session_id);
        }
        let children_to_close: Vec<String> = inner
            .sessions
            .iter()
            .filter(|(_, rec)| {
                !rec.ended
                    && !rec.outlive_parent
                    && rec.parent_session_id.as_deref() == Some(session_id)
            })
            .map(|(cid, _)| cid.clone())
            .collect();
        drop(inner);
        drop(released_permit);
        if let Some(launcher) = succeeded_launcher {
            crate::workbench::rate_governor::RateGovernor::shared().record_success(&launcher);
        }
        self.changed.notify_all();
        emit_child_state(&self.child_emitter, announce);
        if !children_to_close.is_empty() {
            let closer = self
                .parent_exit_closer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(closer) = closer {
                closer(session_id, children_to_close);
            }
        }
    }

    /// Registers an out-of-band teardown handler run when a PTY parent exits
    /// with active `!outlive_parent` children.
    pub(crate) fn set_parent_exit_closer(&self, closer: ParentExitCloser) {
        *self
            .parent_exit_closer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(closer);
    }

    /// Marks `session_id` so the next reader refreshes its screen from the host
    /// transcript even if the session was re-attached mid-session.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn mark_needs_transcript_refresh(&self, session_id: &str) {
        let mut inner = self.lock();
        if let Some(rec) = inner.sessions.get_mut(session_id) {
            rec.needs_transcript_refresh = true;
        }
    }

    /// Where `mavi-child-state` events go. Called once, when the app exists.
    pub(crate) fn set_child_state_emitter(&self, emitter: Arc<dyn ChildStateEmitter>) {
        *self
            .child_emitter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(emitter);
    }

    /// Keystrokes written to `session_id`'s PTY with explicit input origin.
    /// Only human input dismisses a standing prompt dialog or activates the
    /// active-human-typing guard.
    pub(crate) fn note_input_with_origin(
        &self,
        session_id: &str,
        bytes: &[u8],
        origin: InputOrigin,
    ) {
        let now = clock_ms();
        let mut answered = false;
        {
            let mut inner = self.lock();
            if let Some(rec) = inner.sessions.get_mut(session_id) {
                // Enter or Ctrl-C ends the line a held-back Enter left.
                if bytes.iter().any(|b| matches!(b, b'\r' | b'\n' | 0x03)) {
                    rec.unsubmitted = false;
                }
                if interrupts_agent(bytes) {
                    rec.agents.key_pressed(Instant::now());
                }
                match origin {
                    InputOrigin::Human => {
                        rec.last_human_input_ms = Some(now);
                        // Keys into an open dialog leave nothing on the line.
                        // One releases it only where a single question is open
                        // and the key can end it; with more, only reports do.
                        let open = !rec.asked.is_empty()
                            || rec
                                .telemetry
                                .0
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .agent_prompt
                                .is_some();
                        if open {
                            let ends = crate::terminal::ends_dialog(bytes, rec.launcher == "codex")
                                    // After other keys a field may be open, where
                                    // only Enter and Escape are not text.
                                    && !(rec.dialog_typed
                                        && bytes.first().is_some_and(u8::is_ascii_alphanumeric));
                            if ends && rec.asked.len() <= 1 {
                                rec.asked.clear();
                                rec.prompted_by = None;
                                rec.dialog_typed = false;
                                answered = true;
                            } else if !ends && crate::terminal::moves_in_dialog(bytes) {
                                rec.dialog_typed = true;
                            }
                        } else if is_escape(bytes) {
                            rec.agents.escape_pressed();
                        } else if let Some(dirty) = line_after(bytes, rec.launcher == "shell") {
                            rec.human_dirty_prompt = dirty;
                            rec.agents.line_typed_on();
                        }
                    }
                    InputOrigin::Orchestrator | InputOrigin::PeerWake => {
                        rec.last_agent_input_ms = Some(now);
                        if is_escape(bytes) && rec.launcher == "claude" {
                            rec.agents.escape_sent();
                        } else if line_after(bytes, false) == Some(false) {
                            rec.agents.line_typed_on();
                        }
                    }
                }
            }
        }
        if answered {
            self.clear_prompt(session_id, true);
        }
    }

    /// Keystrokes written to `session_id`'s PTY by a human. Production callers
    /// name their origin through [`Self::note_input_with_origin`]; this is the
    /// human-typed shorthand the unit tests drive.
    #[cfg(all(test, unix))]
    pub(crate) fn note_input(&self, session_id: &str, bytes: &[u8]) {
        self.note_input_with_origin(session_id, bytes, InputOrigin::Human);
    }

    /// Returns `false` if a human is actively typing, the prompt line is dirty,
    /// the child ended, or an interactive agent prompt is blocking input.
    pub(crate) fn can_deliver_peer_wake(&self, session_id: &str) -> bool {
        let now = clock_ms();
        let inner = self.lock();
        let Some(rec) = inner.sessions.get(session_id) else {
            return false;
        };
        let tel = rec
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        typing_hold(rec, &tel, now).is_none()
    }

    /// Records the agent's canonical conversation UUID (e.g. Claude/Agy session
    /// UUID) when emitted via hook/meta. Only the Unix terminal host records it.
    #[cfg(unix)]
    pub(crate) fn note_agent_meta(
        &self,
        session_id: &str,
        meta: &crate::terminal::AgentSessionMeta,
    ) {
        if !crate::workbench::terminal_command::is_canonical_uuid(&meta.conversation_id) {
            return;
        }
        let canonical = meta.conversation_id.trim().to_ascii_lowercase();
        let changed = {
            let mut inner = self.lock();
            if let Some(rec) = inner.sessions.get_mut(session_id) {
                if rec.provider_session_id.as_deref() != Some(canonical.as_str()) {
                    rec.provider_session_id = Some(canonical);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if changed {
            self.changed.notify_all();
        }
    }

    /// Updates prompt + lifecycle telemetry from all hook events emitted on
    /// [`crate::alerts::bridge::HOOK_CHANNEL`] and prompt scanner notices.
    pub(crate) fn note_hook_lifecycle(&self, notice: &crate::alerts::Notice) {
        self.note_prompt_notice(notice);
        if notice.channel != crate::alerts::bridge::HOOK_CHANNEL {
            return;
        }
        let Some(event_name) = notice.event else {
            return;
        };
        if !self.note_hook_hold(notice, event_name) {
            return;
        }
        let mut events = Vec::new();
        let set_boot_ready = true;
        let mut clear_dirty_prompt = false;
        match event_name {
            "session_start" => {}
            "prompt_submitted" => {
                clear_dirty_prompt = true;
                events.push(crate::alerts::scan::TelemetryEvent::Osc7501(
                    crate::alerts::scan::HerdrStatus {
                        state: crate::alerts::scan::HerdrState::Working,
                        detail: notice.detail.clone(),
                    },
                ));
            }
            "turn_finished" | "agent_completed" => {
                events.push(crate::alerts::scan::TelemetryEvent::Osc7501(
                    crate::alerts::scan::HerdrStatus {
                        state: crate::alerts::scan::HerdrState::Done,
                        detail: notice.detail.clone(),
                    },
                ));
            }
            "idle_prompt" => {
                events.push(crate::alerts::scan::TelemetryEvent::Osc7501(
                    crate::alerts::scan::HerdrStatus {
                        state: crate::alerts::scan::HerdrState::Idle,
                        detail: notice.detail.clone(),
                    },
                ));
            }
            "agent_needs_input" | "elicitation_dialog" | "elicitation_url_dialog" => {
                events.push(crate::alerts::scan::TelemetryEvent::AgentPrompt {
                    detail: notice.detail.clone().unwrap_or_default(),
                });
            }
            "permission_prompt" | "permission_request" => {}
            "error" => {
                events.push(crate::alerts::scan::TelemetryEvent::Osc7501(
                    crate::alerts::scan::HerdrStatus {
                        state: crate::alerts::scan::HerdrState::Error,
                        detail: notice.detail.clone(),
                    },
                ));
            }
            _ => return,
        }
        {
            let mut inner = self.lock();
            let Some(rec) = inner.sessions.get_mut(&notice.key) else {
                return;
            };
            if rec.ended {
                return;
            }
            // Only the child's own session says its line was taken.
            let agent = notice.provider_session_id.as_deref();
            if clear_dirty_prompt && rec.agents.has_line(agent) {
                rec.human_dirty_prompt = false;
            }
            let (lock, cvar) = &*rec.telemetry;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if set_boot_ready {
                state.boot_ready = true;
            }
            // How the turn of one agent ended is not how the terminal stands while another there is
            // still in its own: a wait would take that for the end of both.
            let ends_turn = matches!(
                event_name,
                "turn_finished" | "agent_completed" | "idle_prompt" | "error"
            );
            let shell = rec.launcher == "shell";
            let works_on = |agent| rec.agents.works_beside(agent, shell, state.command_running);
            if ends_turn && agent.is_some_and(works_on) {
                events.clear();
            }
            if !events.is_empty() {
                rec.unnamed_in_command = agent.is_none() && state.command_running;
                crate::terminal::apply_telemetry_events(&mut state, events);
            }
            cvar.notify_all();
        }
        self.changed.notify_all();
    }

    /// What a hook report says about the input a session is held from: a
    /// permission asked for holds it, and the call running, a new prompt, the
    /// end of the turn or of the session let it go, when the session that asked
    /// says so. Nothing times it out. `false` when another session's question
    /// is open, so that the report says nothing about this child's state.
    fn note_hook_hold(&self, notice: &crate::alerts::Notice, event_name: &str) -> bool {
        let (over, own) = {
            let mut inner = self.lock();
            let Some(rec) = inner.sessions.get_mut(&notice.key) else {
                return false;
            };
            rec.hook_seen = true;
            if matches!(event_name, "session_start" | "permission_request") {
                rec.hooks_wired = true;
            }
            let agent = notice.provider_session_id.as_deref();
            if let Some(agent) = agent.filter(|_| !notice.subagent) {
                let running = rec.telemetry.0.lock().is_ok_and(|tel| tel.command_running);
                // Only Antigravity says whether it is fully idle, and it reports no start.
                let runs_again = notice.fully_idle.is_some();
                rec.agents
                    .note(event_name, agent, runs_again, running, Instant::now());
            }
            let over = match event_name {
                "permission_request" => {
                    rec.asked.push(Asked {
                        subject: notice.subject.clone(),
                        by: notice.provider_session_id.clone(),
                    });
                    rec.dialog_typed = false;
                    false
                }
                "tool_finished" => {
                    let answered = rec.asked.iter().position(|asked| {
                        from_session(&asked.by, notice)
                            && crate::alerts::tool_run_answers(
                                asked.subject.as_deref(),
                                notice.subject.as_deref(),
                                true,
                                notice.subagent,
                            )
                    });
                    answered.is_some_and(|at| {
                        rec.asked.remove(at);
                        rec.asked.is_empty()
                    })
                }
                "prompt_submitted" | "turn_finished" | "error" | "session_ended"
                    if !notice.subagent =>
                {
                    rec.asked.retain(|asked| !from_session(&asked.by, notice));
                    // What comes to this terminal next has to report itself.
                    if event_name == "session_ended" {
                        rec.hook_seen = false;
                        if agent.is_some_and(|agent| rec.agents.end(agent)) {
                            // Interrupted, it reported no end of its turn: an agent that is gone
                            // is not at work. How a turn that did end went is still news.
                            let (lock, cvar) = &*rec.telemetry;
                            let mut tel = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if tel.herdr_status.as_ref().is_some_and(|s| at_work(s.state)) {
                                if rec.agents.any_in_turn() {
                                    // Another one there is still in its own turn.
                                    tel.herdr_status = Some(crate::alerts::scan::HerdrStatus {
                                        state: crate::alerts::scan::HerdrState::Working,
                                        detail: None,
                                    });
                                } else {
                                    crate::terminal::apply_telemetry_events(
                                        &mut tel,
                                        vec![crate::alerts::scan::TelemetryEvent::Osc7501Clear],
                                    );
                                    cvar.notify_all();
                                }
                            }
                        }
                    }
                    // A dialog whose session is not known was read off the
                    // screen.
                    rec.asked.is_empty()
                        && (rec.prompted_by.is_none() || from_session(&rec.prompted_by, notice))
                }
                _ => false,
            };
            if over {
                rec.prompted_by = None;
                rec.dialog_typed = false;
            }
            let others = |by: &Option<String>| by.is_some() && !from_session(by, notice);
            let held_by_another =
                others(&rec.prompted_by) || rec.asked.iter().any(|asked| others(&asked.by));
            (over, !held_by_another)
        };
        if over {
            self.clear_prompt(&notice.key, false);
        }
        own
    }

    /// Explicitly grants an existing user-opened terminal session to a live
    /// parent session inside the same repository family (with optional alias).
    pub(crate) fn grant_session_to_parent(
        &self,
        session_id: &str,
        parent_session_id: &str,
        canonical_repo: &str,
        alias: Option<&str>,
    ) -> Result<(), String> {
        if !is_session_id(session_id) || !is_session_id(parent_session_id) {
            return Err("invalid session id".into());
        }
        if session_id == parent_session_id {
            return Err("cannot grant a session to itself".into());
        }
        let clean_alias = match alias.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                if !is_valid_child_name(name) {
                    return Err(format!(
                        "invalid child alias '{name}'; expected 1..={MAX_CHILD_NAME_BYTES} chars of [A-Za-z0-9_-] and not 'all' or a session id"
                    ));
                }
                Some(name.to_owned())
            }
            None => None,
        };
        let mut track_screen = false;
        {
            let mut inner = self.lock();
            let Some(parent) = inner.sessions.get(parent_session_id) else {
                return Err(format!("parent session '{parent_session_id}' not found"));
            };
            if parent.ended || !same_repo_family(&parent.repo_path, canonical_repo) {
                return Err("parent session is ended or belongs to another repository".into());
            }
            // Prevent cycles and excessive depth.
            let mut depth = 1usize;
            let mut cursor = parent.parent_session_id.clone();
            let mut seen = BTreeSet::new();
            while let Some(key) = cursor {
                if key == session_id {
                    return Err("granting would create a parent/child cycle".into());
                }
                if !seen.insert(key.clone()) || depth >= MAX_ORCHESTRATE_DEPTH {
                    return Err(format!(
                        "child terminal nesting depth limit ({MAX_ORCHESTRATE_DEPTH}) reached"
                    ));
                }
                depth += 1;
                cursor = inner
                    .sessions
                    .get(&key)
                    .and_then(|r| r.parent_session_id.clone());
            }
            let active_children = inner
                .sessions
                .values()
                .filter(|r| {
                    !r.ended
                        && r.parent_session_id.as_deref() == Some(parent_session_id)
                        && !r.parent_session_id.as_deref().is_some_and(owner_is_dead)
                })
                .count();
            if active_children >= MAX_CHILDREN_PER_PARENT {
                return Err(format!(
                    "parent session already has {active_children} active children (limit {MAX_CHILDREN_PER_PARENT})"
                ));
            }
            if let Some(ref name) = clean_alias {
                let clash = inner.sessions.iter().any(|(cid, r)| {
                    cid != session_id
                        && !r.ended
                        && r.parent_session_id.as_deref() == Some(parent_session_id)
                        && r.name.as_deref() == Some(name.as_str())
                });
                if clash {
                    return Err(format!(
                        "child name '{name}' is already in use under parent session"
                    ));
                }
            }
            let Some(rec) = inner.sessions.get_mut(session_id) else {
                return Err(format!("target session '{session_id}' not found"));
            };
            if rec.ended || !same_repo_family(&rec.repo_path, canonical_repo) {
                return Err("target session is ended or belongs to another repository".into());
            }
            rec.parent_session_id = Some(parent_session_id.to_owned());
            if let Some(name) = clean_alias {
                rec.name = Some(name);
            }
            if rec.parser.is_none() {
                let size = bounded_pty_size(rec.rows, rec.cols);
                rec.parser = Some(vt100::Parser::new(
                    nz_u16(size.rows),
                    nz_u16(size.cols),
                    PARSER_SCROLLBACK_ROWS,
                ));
                rec.host_scanner = Some(host_scanner());
                rec.blocks = Some(CommandBlockRecorder::default());
                rec.needs_transcript_refresh = true;
                self.feed.register(session_id);
                track_screen = true;
            }
        }
        if track_screen {
            self.ensure_worker();
        }
        self.changed.notify_all();
        Ok(())
    }

    /// A hook reported the agent working again in `session_id`: a dialog read
    /// off its screen is no longer open. Live hook traffic reaches
    /// [`Self::clear_prompt`] through [`Self::note_hook_lifecycle`]'s
    /// `prompt_submitted` arm; this names the banner-resolving form for tests.
    #[cfg(all(test, unix))]
    pub(crate) fn note_hook_resolution(&self, session_id: &str) {
        self.clear_prompt(session_id, true);
    }

    /// Drops the dialog read off `session_id`'s screen, wakes waiters, resolves
    /// the banner and tells the Mavi page. Nothing happens when none is open.
    fn clear_prompt(&self, session_id: &str, resolve_banner: bool) {
        let over = self
            .lock()
            .sessions
            .get(session_id)
            .and_then(|record| DialogOver::take(session_id, record));
        if let Some(over) = over {
            self.changed.notify_all();
            over.tell(&self.child_emitter, resolve_banner);
        }
    }

    /// A session is waiting on the person (or no longer is), said in a notice:
    /// either the terminal host read the dialog off the screen (agy, which has
    /// no hook for it), or the agent's own hook reported it (Claude, Codex).
    /// Records it in the session's telemetry so `wait` and `read` can say so,
    /// and tells the Mavi page. Bells, OSC sequences and other channels carry
    /// no dialog and are ignored.
    pub(crate) fn note_prompt_notice(&self, notice: &crate::alerts::Notice) {
        if notice.channel != crate::alerts::bridge::SCREEN_CHANNEL
            && notice.channel != crate::alerts::bridge::HOOK_CHANNEL
        {
            return;
        }
        match notice.event {
            Some("permission_prompt") => {
                let announce = {
                    let inner = self.lock();
                    let Some(record) = inner.sessions.get(&notice.key) else {
                        return;
                    };
                    if record.ended {
                        return;
                    }
                    let (lock, cvar) = &*record.telemetry;
                    let mut state = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let before = state.last_prompt_event_seq;
                    crate::terminal::apply_telemetry_events(
                        &mut state,
                        vec![crate::alerts::scan::TelemetryEvent::AgentPrompt {
                            detail: notice.detail.clone().unwrap_or_default(),
                        }],
                    );
                    if state.last_prompt_event_seq == before {
                        return;
                    }
                    cvar.notify_all();
                    let detail = state.agent_prompt.as_ref().and_then(|p| p.detail.clone());
                    mavi_child_payload(&notice.key, record, "needs_input", detail, None)
                };
                if let Some(record) = self.lock().sessions.get_mut(&notice.key) {
                    record.prompted_by.clone_from(&notice.provider_session_id);
                }
                self.changed.notify_all();
                emit_child_state(&self.child_emitter, announce);
            }
            // A hook's report is weighed by `note_hook_hold`, against who asked.
            Some("prompt_submitted") if notice.channel == crate::alerts::bridge::SCREEN_CHANNEL => {
                self.clear_prompt(&notice.key, false);
            }
            _ => {}
        }
    }

    /// The child was started by something that gives its shell the integration
    /// that reports a prompt.
    pub(crate) fn note_host_reports_prompts(&self, session_id: &str) {
        if let Some(record) = self.lock().sessions.get_mut(session_id) {
            record.host_reports_prompts = true;
        }
    }

    /// Registers a synthetic parent session for hermetic unit/contract tests
    /// that exercise orchestration without spawning a second outer PTY.
    #[cfg(test)]
    pub(crate) fn register_test_parent(&self, session_id: &str, repo_path: &Path) -> String {
        let token = mint_session_token().expect("token");
        self.register_session(
            session_id,
            &token,
            repo_path,
            repo_path,
            "claude",
            24,
            80,
            crate::terminal::new_shared_telemetry(),
            None,
        )
        .expect("register test parent");
        token
    }
}

/// A dialog that was open in a session and is not any more, and who is still to be told.
struct DialogOver {
    session_id: String,
    announce: Option<MaviChildStatePayload>,
    place: Option<String>,
}

impl DialogOver {
    /// Drops the dialog from the telemetry of `record`. `None` when none was open.
    fn take(session_id: &str, record: &OrchestratedRecord) -> Option<Self> {
        let cleared = crate::terminal::clear_agent_prompt(
            &mut record
                .telemetry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        cleared.then(|| Self {
            session_id: session_id.to_owned(),
            announce: (!record.ended)
                .then(|| mavi_child_payload(session_id, record, "cleared", None, None))
                .flatten(),
            place: Path::new(&record.cwd)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        })
    }

    /// Resolves the banner and tells the Mavi page. The registry lock is not held.
    fn tell(self, child_emitter: &ChildEmitterSlot, resolve_banner: bool) {
        if resolve_banner {
            crate::alerts::offer(crate::alerts::bridge::screen_prompt_notice(
                &self.session_id,
                crate::terminal::agent_launcher("agy").unwrap_or("Antigravity"),
                self.place,
                "prompt_submitted",
                None,
            ));
        }
        emit_child_state(child_emitter, self.announce);
    }
}

/// What a `Spawn` of an agent launcher may choose beyond the prompt. Every
/// field is optional; absent means the launch default (`ask` mode, the user's
/// configured model, no extra settings).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentLaunchOptions {
    /// A model id the launcher accepts (`--model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A permission mode from the shared table, never `bypass`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Repo-relative path of an existing settings file (`--settings`), for
    /// `claude` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<String>,
    /// Canonical native conversation UUID to resume (`claude --resume <uuid>`
    /// or `agy --conversation <uuid>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_conversation_id: Option<String>,
    /// Waylode session ledger row id whose bound native conversation UUID
    /// should be resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_row_id: Option<String>,
}

/// Wire request carried inside `desktop::instance::Request::TerminalOrchestrate`.
///
/// `Spawn` carries every launch option inline, which is what makes the enum
/// large. The value is built once per request and moved, never stored in bulk,
/// and boxing a variant of an internally tagged enum would change the call
/// sites of every constructor and every match arm for no saving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum OrchestrateCall {
    Spawn {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launcher: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        split: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cols: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentLaunchOptions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        labels: Option<BTreeMap<String, String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outlive_parent: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolate_worktree: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pool_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_files: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_symbols: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
    },
    Exec {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep_open: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        split: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_lines: Option<usize>,
    },
    OpenFile {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        column: Option<u32>,
    },
    List {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_repo_shells: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Wait {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_session_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_for_ready: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quiesce_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_for_idle: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seq: Option<u64>,
    },
    Read {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        child_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_lines: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_lines: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grep: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_command_only: Option<bool>,
    },
    Send {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        child_session_id: String,
        #[serde(default)]
        input: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        append_newline: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submit: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_idle: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_raw_multiline: Option<bool>,
    },
    Close {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        child_session_id: String,
    },
    AdoptPool {
        repo_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_caller_id: Option<String>,
        pool_id: String,
        pool_token: String,
    },
}

pub(crate) fn is_valid_child_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CHILD_NAME_BYTES
        && name != "all"
        && !is_session_id(name)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn validate_labels(labels: &BTreeMap<String, String>) -> Result<(), String> {
    if labels.len() > MAX_CHILD_LABELS {
        return Err(format!(
            "orchestrate labels exceed limit ({MAX_CHILD_LABELS})"
        ));
    }
    for (k, v) in labels {
        let kt = k.trim();
        if kt.is_empty() || kt.len() > MAX_CHILD_LABEL_KEY_BYTES || k.chars().any(char::is_control)
        {
            return Err("orchestrate label key is empty, too long, or has control chars".into());
        }
        if v.len() > MAX_CHILD_LABEL_VAL_BYTES || v.chars().any(char::is_control) {
            return Err("orchestrate label value is too long or has control chars".into());
        }
    }
    Ok(())
}

fn validate_pool_id(pool_id: &str) -> Result<(), String> {
    if pool_id.is_empty()
        || pool_id.len() > MAX_CHILD_NAME_BYTES
        || !pool_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("orchestrate pool_id must be 1..=64 chars of [A-Za-z0-9_-]".into());
    }
    Ok(())
}

fn validate_pool_token(pool_token: &str) -> Result<(), String> {
    if pool_token.len() < 16 || pool_token.len() > 128 || pool_token.chars().any(char::is_control) {
        return Err("orchestrate pool_token is invalid".into());
    }
    Ok(())
}

fn validate_worktree_branch(branch: &str) -> Result<(), String> {
    let trimmed = branch.trim();
    if trimmed.is_empty()
        || trimmed.len() > 120
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.starts_with('-')
    {
        return Err("orchestrate worktree_branch is invalid".into());
    }
    Ok(())
}

fn send_key_bytes(key: &str) -> Result<&'static [u8], String> {
    match key.trim().to_ascii_lowercase().as_str() {
        "ctrl+c" | "ctrl-c" => Ok(b"\x03"),
        "ctrl+d" | "ctrl-d" => Ok(b"\x04"),
        "enter" | "return" => Ok(b"\r"),
        "escape" | "esc" => Ok(b"\x1b"),
        "tab" => Ok(b"\t"),
        "shift+tab" | "shift-tab" | "backtab" => Ok(b"\x1b[Z"),
        "up" => Ok(b"\x1b[A"),
        "down" => Ok(b"\x1b[B"),
        "right" => Ok(b"\x1b[C"),
        "left" => Ok(b"\x1b[D"),
        other => Err(format!(
            "unsupported key {other:?}; expected one of ctrl+c, ctrl+d, enter, escape, tab, shift+tab, up, down, left, right"
        )),
    }
}

/// Every byte one `send` writes: the body, then the Enter that follows it once
/// the paste has settled.
type SendWire = (Vec<u8>, Option<&'static [u8]>);

/// What `send` writes for this request. A body that is one Ctrl-C or Ctrl-D is
/// all of it: nothing follows, whatever `submit` says.
fn send_wire(
    input: String,
    key: Option<&'static [u8]>,
    submit: Option<bool>,
    agent: bool,
    bracketed_paste: bool,
    allow_raw: bool,
) -> Result<SendWire, String> {
    if key.is_none() && input == "\x03" {
        return Ok((input.into_bytes(), None));
    }
    let want_submit = submit.unwrap_or(key.is_none());
    let tail = want_submit.then_some(b"\r".as_slice());
    if let Some(key) = key {
        let tail = tail.filter(|_| !matches!(key, b"\x03" | b"\x04"));
        return Ok((key.to_vec(), tail));
    }
    let clean_body = input.trim_end_matches(&['\r', '\n'][..]);
    if bracketed_paste && !allow_raw {
        let mut framed = Vec::with_capacity(clean_body.len() + 12);
        framed.extend_from_slice(b"\x1b[200~");
        framed.extend_from_slice(clean_body.as_bytes());
        framed.extend_from_slice(b"\x1b[201~");
        return Ok((framed, tail));
    }
    if agent {
        if (input.contains('\n') || input.contains('\r')) && !allow_raw {
            return Err(
                "child agent has not enabled bracketed paste mode (?2004h); send single-line input or pass allow_raw_multiline: true"
                    .into(),
            );
        }
        return Ok((clean_body.as_bytes().to_vec(), tail));
    }
    let mut wire = input;
    if want_submit && !wire.ends_with('\n') && !wire.ends_with('\r') {
        wire.push('\n');
    }
    Ok((enter_endings(wire, cfg!(windows)).into_bytes(), None))
}

fn resolve_child_target(
    inner: &RegistryInner,
    caller_key: &str,
    target: &str,
    canonical_repo: &str,
) -> Result<String, String> {
    if is_session_id(target) {
        return Ok(target.to_owned());
    }
    let mut active_matches: Vec<&str> = Vec::new();
    let mut ended_matches: Vec<&str> = Vec::new();
    for (cid, rec) in &inner.sessions {
        if rec.parent_session_id.as_deref() == Some(caller_key)
            && same_repo_family(&rec.repo_path, canonical_repo)
            && rec.name.as_deref() == Some(target)
        {
            if rec.ended {
                ended_matches.push(cid.as_str());
            } else {
                active_matches.push(cid.as_str());
            }
        }
    }
    if active_matches.len() == 1 {
        return Ok(active_matches[0].to_owned());
    }
    if active_matches.len() > 1 {
        return Err(format!(
            "ambiguous child alias '{target}'; pass explicit child_session_id"
        ));
    }
    if ended_matches.len() == 1 {
        return Ok(ended_matches[0].to_owned());
    }
    if ended_matches.len() > 1 {
        return Err(format!(
            "ambiguous ended child alias '{target}'; pass explicit child_session_id"
        ));
    }
    Err(LINEAGE_REFUSAL.to_string())
}

pub(crate) fn close_children_on_parent_exit(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    parent_session_id: &str,
    child_ids: &[String],
) {
    for child_id in child_ids {
        let info = {
            let inner = state.orchestration.lock();
            inner.sessions.get(child_id).and_then(|rec| {
                (!rec.ended
                    && !rec.outlive_parent
                    && rec.parent_session_id.as_deref() == Some(parent_session_id))
                .then(|| rec.repo_path.clone())
            })
        };
        if let Some(repo_path) = info {
            let _ = close_child_internal(
                state,
                ui,
                parent_session_id,
                child_id,
                &repo_path,
                KillOrigin::StopChildren,
            );
        }
    }
}

impl OrchestrateCall {
    /// The MCP tool this call is the wire form of.
    pub fn tool_name(&self) -> &'static str {
        match self {
            Self::Spawn { .. } => "waylode_terminal_spawn",
            Self::Exec { .. } => "waylode_terminal_exec",
            Self::OpenFile { .. } => "waylode_terminal_open_file",
            Self::List { .. } => "waylode_terminal_list",
            Self::Wait { .. } => "waylode_terminal_wait",
            Self::Read { .. } => "waylode_terminal_read",
            Self::Send { .. } => "waylode_terminal_send",
            Self::Close { .. } => "waylode_terminal_close",
            Self::AdoptPool { .. } => "waylode_terminal_adopt_pool",
        }
    }

    /// Socket reply deadline for `Secondary` callers (`timeout_ms + 5s` on `Wait`
    /// and `Exec`, and on an `Exec` the wait for the shell's first prompt on
    /// top: [`FIRST_PROMPT_WAIT`] in a child that is already running,
    /// [`NEW_SHELL_WAIT`] in the one it starts).
    pub fn reply_deadline(&self) -> Duration {
        match self {
            Self::Wait { timeout_ms, .. } | Self::Exec { timeout_ms, .. } => {
                let bounded = timeout_ms
                    .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
                    .clamp(1, MAX_WAIT_TIMEOUT_MS);
                let first_prompt = match self {
                    Self::Exec {
                        child_session_id: Some(_),
                        ..
                    } => FIRST_PROMPT_WAIT,
                    Self::Exec { .. } => NEW_SHELL_WAIT,
                    _ => Duration::ZERO,
                };
                Duration::from_millis(bounded)
                    .saturating_add(first_prompt)
                    .saturating_add(Duration::from_secs(5))
            }
            Self::Spawn {
                command: Some(_), ..
            } => Duration::from_secs(12).saturating_add(NEW_SHELL_WAIT),
            _ => Duration::from_secs(12),
        }
    }

    /// Structural wire validation run at the socket boundary before dispatch.
    pub fn validate(&self) -> Result<(), String> {
        let check_common = |repo: &str,
                            sid: Option<&str>,
                            tok: Option<&str>,
                            ext: Option<&str>|
         -> Result<(), String> {
            if repo.is_empty()
                || repo.len() > 4096
                || repo.contains('\0')
                || !Path::new(repo).is_absolute()
            {
                return Err("orchestrate repo_path must be an absolute path".into());
            }
            if sid.is_some() != tok.is_some() {
                return Err(
                    "orchestrate caller_session_id and caller_token must be provided together"
                        .into(),
                );
            }
            if let (Some(sid), Some(tok)) = (sid, tok) {
                if sid.is_empty() || sid.len() > 64 || sid.chars().any(char::is_control) {
                    return Err("orchestrate caller_session_id is invalid".into());
                }
                if tok.is_empty() || tok.len() > 128 || tok.chars().any(char::is_control) {
                    return Err("orchestrate caller_token is invalid".into());
                }
            } else {
                let Some(ext) = ext else {
                    return Err(CREDENTIAL_REFUSAL.into());
                };
                if !is_valid_external_caller_id(ext) {
                    return Err(CREDENTIAL_REFUSAL.into());
                }
            }
            Ok(())
        };
        let check_child = |cid: &str| -> Result<(), String> {
            if cid.is_empty() || cid.len() > 64 || cid.chars().any(char::is_control) {
                return Err("orchestrate child_session_id is invalid".into());
            }
            Ok(())
        };
        let check_pattern = |pat: &str, label: &str| -> Result<(), String> {
            if pat.is_empty() || pat.len() > MAX_PATTERN_BYTES || pat.contains('\0') {
                return Err(format!("orchestrate {label} is empty or exceeds 512 bytes"));
            }
            Ok(())
        };

        match self {
            Self::Spawn {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                launcher,
                cwd,
                command,
                prompt,
                title,
                agent,
                name,
                labels,
                worktree_branch,
                pool_id,
                ..
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                if let Some(l) = launcher {
                    if !ALLOWED_CHILD_LAUNCHERS.contains(&l.trim()) {
                        return Err(format!(
                            "unsupported launcher '{l}'; expected one of {}",
                            ALLOWED_CHILD_LAUNCHERS.join(", ")
                        ));
                    }
                }
                if let Some(dir) = cwd {
                    if dir.len() > 1024 || dir.contains('\0') {
                        return Err("orchestrate cwd is invalid".into());
                    }
                }
                if let Some(cmd) = command {
                    if cmd.is_empty() || cmd.len() > MAX_SEND_BYTES {
                        return Err("orchestrate command is empty or exceeds 16 KiB".into());
                    }
                }
                if let Some(p) = prompt {
                    if p.is_empty() || p.len() > MAX_PROMPT_BYTES || p.contains('\0') {
                        return Err("orchestrate prompt is empty or exceeds 8 KiB".into());
                    }
                }
                if let Some(t) = title {
                    if t.len() > MAX_CHILD_TITLE_BYTES || t.chars().any(char::is_control) {
                        return Err(
                            "orchestrate title exceeds 120 bytes or has control chars".into()
                        );
                    }
                }
                if let Some(n) = name {
                    if !is_valid_child_name(n.trim()) {
                        return Err(format!(
                            "orchestrate name '{n}' is invalid; expected 1..={MAX_CHILD_NAME_BYTES} chars of [A-Za-z0-9_-] and not 'all' or a session id"
                        ));
                    }
                }
                if let Some(lmap) = labels {
                    validate_labels(lmap)?;
                }
                if let Some(branch) = worktree_branch {
                    validate_worktree_branch(branch)?;
                }
                if let Some(pid) = pool_id {
                    validate_pool_id(pid)?;
                }
                if let Some(opts) = agent {
                    if opts.resume_conversation_id.is_some() && opts.resume_row_id.is_some() {
                        return Err(
                            "specify at most one of agent.resume_conversation_id or agent.resume_row_id"
                                .into(),
                        );
                    }
                }
                Ok(())
            }
            Self::Exec {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id,
                cwd,
                command,
                timeout_ms,
                pattern,
                title,
                max_lines,
                ..
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                if let Some(cid) = child_session_id {
                    check_child(cid)?;
                }
                if let Some(dir) = cwd {
                    if dir.len() > 1024 || dir.contains('\0') {
                        return Err("orchestrate cwd is invalid".into());
                    }
                }
                if command.is_empty() || command.len() > MAX_SEND_BYTES {
                    return Err("orchestrate command is empty or exceeds 16 KiB".into());
                }
                if timeout_ms.is_some_and(|ms| ms == 0 || ms > MAX_WAIT_TIMEOUT_MS) {
                    return Err(format!(
                        "orchestrate timeout_ms must be in 1..={MAX_WAIT_TIMEOUT_MS}"
                    ));
                }
                if let Some(pat) = pattern {
                    check_pattern(pat, "pattern")?;
                }
                if let Some(t) = title {
                    if t.len() > MAX_CHILD_TITLE_BYTES || t.chars().any(char::is_control) {
                        return Err(
                            "orchestrate title exceeds 120 bytes or has control chars".into()
                        );
                    }
                }
                if max_lines.is_some_and(|n| n == 0 || n > MAX_READ_LINES) {
                    return Err(format!(
                        "orchestrate max_lines must be in 1..={MAX_READ_LINES}"
                    ));
                }
                Ok(())
            }
            Self::OpenFile {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                path,
                line,
                column,
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                let candidate = Path::new(path);
                if path.trim().is_empty()
                    || path.len() > 4096
                    || path.contains('\0')
                    || candidate.is_absolute()
                    || candidate.components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )
                    })
                {
                    return Err(
                        "orchestrate file path must be a non-empty repository-relative path without '..'"
                            .into(),
                    );
                }
                if line.is_some_and(|l| l == 0 || l > 1_000_000) {
                    return Err("orchestrate line must be in 1..=1000000".into());
                }
                if column.is_some_and(|c| c == 0 || c > 10_000) {
                    return Err("orchestrate column must be in 1..=10000".into());
                }
                Ok(())
            }
            Self::List {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                ..
            } => check_common(
                repo_path,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
            ),
            Self::Wait {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id,
                child_session_ids,
                mode,
                quiesce_ms,
                timeout_ms,
                pattern,
                ..
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                match (child_session_id.as_deref(), child_session_ids.as_deref()) {
                    (Some(cid), None) => check_child(cid)?,
                    (None, Some(cids)) => {
                        if cids.is_empty() || cids.len() > MAX_FANIN_CHILDREN {
                            return Err(format!(
                                "orchestrate child_session_ids must contain 1..={MAX_FANIN_CHILDREN} entries"
                            ));
                        }
                        for cid in cids {
                            check_child(cid)?;
                        }
                    }
                    (Some(_), Some(_)) => {
                        return Err(
                            "specify either child_session_id or child_session_ids, not both".into(),
                        );
                    }
                    (None, None) => {
                        return Err("wait requires child_session_id or child_session_ids".into());
                    }
                }
                if let Some(m) = mode {
                    if !matches!(m.as_str(), "any" | "all" | "ready") {
                        return Err(format!(
                            "unsupported wait mode {m:?}; expected 'any', 'all', or 'ready'"
                        ));
                    }
                }
                if quiesce_ms.is_some_and(|ms| ms > MAX_QUIESCE_MS) {
                    return Err(format!(
                        "orchestrate quiesce_ms must be in 0..={MAX_QUIESCE_MS}"
                    ));
                }
                if timeout_ms.is_some_and(|ms| ms == 0 || ms > MAX_WAIT_TIMEOUT_MS) {
                    return Err(format!(
                        "orchestrate timeout_ms must be in 1..={MAX_WAIT_TIMEOUT_MS}"
                    ));
                }
                if let Some(pat) = pattern {
                    check_pattern(pat, "pattern")?;
                }
                Ok(())
            }
            Self::Read {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id,
                max_lines,
                offset_lines,
                grep,
                ..
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                check_child(child_session_id)?;
                if max_lines.is_some_and(|n| n == 0 || n > MAX_READ_LINES) {
                    return Err(format!(
                        "orchestrate max_lines must be in 1..={MAX_READ_LINES}"
                    ));
                }
                if offset_lines.is_some_and(|o| o > PARSER_SCROLLBACK_ROWS) {
                    return Err(format!(
                        "orchestrate offset_lines must be in 0..={PARSER_SCROLLBACK_ROWS}"
                    ));
                }
                if let Some(pat) = grep {
                    check_pattern(pat, "grep")?;
                }
                Ok(())
            }
            Self::Send {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id,
                input,
                key,
                ..
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                check_child(child_session_id)?;
                if let Some(k) = key {
                    let _ = send_key_bytes(k)?;
                    if !input.is_empty() {
                        return Err("send accepts either input or key, not both".into());
                    }
                } else if input.is_empty() || input.len() > MAX_SEND_BYTES {
                    return Err("orchestrate input is empty or exceeds 16 KiB".into());
                }
                Ok(())
            }
            Self::Close {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id,
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                check_child(child_session_id)
            }
            Self::AdoptPool {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                pool_id,
                pool_token,
            } => {
                check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                )?;
                validate_pool_id(pool_id)?;
                validate_pool_token(pool_token)
            }
        }
    }
}

fn validate_child_input_bytes(input: &str) -> Result<(), String> {
    if input.is_empty() || input.len() > MAX_SEND_BYTES {
        return Err(format!(
            "child terminal input must be 1..={MAX_SEND_BYTES} bytes"
        ));
    }
    if input == "\x03" {
        return Ok(());
    }
    for ch in input.chars() {
        let code = ch as u32;
        if code == 0x00 {
            return Err("NUL bytes are not permitted in child terminal input".into());
        }
        if code == 0x1b {
            return Err(
                "ANSI/OSC escape bytes (0x1b) are not permitted in child terminal input".into(),
            );
        }
        if code == 0x1a {
            return Err("Ctrl+Z suspend (0x1a) is not permitted in child terminal input".into());
        }
        if (code < 0x20 && !matches!(code, 0x09 | 0x0a | 0x0d)) || code == 0x7f {
            return Err(format!(
                "control byte (0x{code:02x}) is not permitted in child terminal input"
            ));
        }
        if (0x80..=0x9f).contains(&code) {
            return Err(format!(
                "C1 control character (U+{code:04X}) is not permitted in child terminal input"
            ));
        }
    }
    Ok(())
}

/// What a terminal tool answers where this build has no terminals.
pub const TERMINALS_UNSUPPORTED: &str = "No terminals here: on Linux and Windows they belong to the Waylode desktop build, and this is a headless one";

/// Refuses in a build with no terminals to orchestrate. macOS has them, and on
/// Linux and Windows the desktop build does; the headless build, which has no
/// app, does not.
pub fn require_terminals() -> Result<(), &'static str> {
    let supported = cfg!(target_os = "macos")
        || cfg!(all(
            feature = "gui",
            any(target_os = "linux", target_os = "windows")
        ));
    supported.then_some(()).ok_or(TERMINALS_UNSUPPORTED)
}

/// Whether this system says what a session's agent is doing: hook reports
/// ([`crate::alerts::bridge`]), shell integration's command marks and the
/// terminal's foreground group. Windows offers none of the three.
fn sees_agent_state() -> bool {
    #[cfg(test)]
    if AGENT_STATE_UNSEEN.with(std::cell::Cell::get) {
        return false;
    }
    cfg!(unix)
}

#[cfg(test)]
thread_local! {
    /// Answers this thread's calls as a system that sees no agent state does,
    /// so that a Mac tests those answers too.
    pub(crate) static AGENT_STATE_UNSEEN: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether the shell of `session_id` runs a program; `None` when that cannot
/// be read. Asked only where [`sees_agent_state`] is false.
fn program_running(state: &TerminalSessions, session_id: &str) -> Option<bool> {
    #[cfg(windows)]
    {
        crate::terminal::engine_program_running(state, session_id)
    }
    #[cfg(not(windows))]
    {
        let _ = (state, session_id);
        None
    }
}

/// Whether the shell itself is waiting at its line; anything less certain
/// counts as no.
fn at_line(
    busy: Option<bool>,
    name: Option<&str>,
    agent: Option<&str>,
    beside: Option<bool>,
) -> bool {
    busy == Some(false)
        && beside == Some(false)
        && agent.is_none()
        && name.is_some_and(|name| posix_shell(name.strip_prefix('-').unwrap_or(name)))
}

/// Whether the shell of a child is seen waiting at its line. Not seen and not
/// readable answer alike.
fn shell_at_line(state: &TerminalSessions, session_id: &str) -> bool {
    shell_at_line_after(state, session_id, false)
}

/// [`shell_at_line`]. `prompted`: the shell itself has reported its first
/// prompt, so what shares its process group is a job its start-up files left
/// running, or part of drawing that prompt.
fn shell_at_line_after(state: &TerminalSessions, session_id: &str, prompted: bool) -> bool {
    #[cfg(test)]
    if let Some(at_line) = AT_LINE.with(std::cell::Cell::get) {
        return at_line;
    }
    if !sees_agent_state() {
        return program_running(state, session_id) == Some(false);
    }
    let Ok(front) = foreground_fast(state, session_id) else {
        return false;
    };
    let Ok(context) = crate::terminal::session_context(state, session_id) else {
        return false;
    };
    at_line(
        front.busy,
        front.process.as_deref(),
        context.agent.as_deref(),
        if prompted {
            Some(false)
        } else {
            context.beside
        },
    )
}

#[cfg(test)]
thread_local! {
    /// What this thread's calls find of any shell being at its line.
    static AT_LINE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Types into this thread's new shells as into contained ones, which need
    /// a container runtime to start.
    static AS_CONTAINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Text is typed only where Waylode can tell what will receive it.
fn refuse_unseen_dialog(
    state: &TerminalSessions,
    session_id: &str,
    launcher: &str,
    reported: bool,
) -> Result<(), String> {
    if launcher == "shell" {
        return if shell_at_line(state, session_id) {
            Ok(())
        } else {
            Err("child_state_unseen: a program is, or may be, in front of this shell, so only ctrl+c and ctrl+d are sent to it. A shell that was just started, or whose command is still running, answers this too: wait and send again. To answer a program's question, run it with exec and give the answer on its standard input (printf 'y\\n' | cmd), or ask the person to type in the tab".into())
        };
    }
    if launcher == "agy"
        || (sees_agent_state() && matches!(launcher, "claude" | "codex") && reported)
    {
        return Ok(());
    }
    // Manvi takes no opening prompt; its `run` takes the task and asks nothing.
    let way = if launcher == "manvi" {
        "Run the task in a shell child with exec (manvi run -p '…'), which asks no questions and refuses what would need approval, or ask the person to type in the tab"
    } else {
        "Give the task in `prompt` when spawning, or ask the person to type in the tab"
    };
    Err(format!(
        "child_state_unseen: Waylode does not type into this '{launcher}' session (ctrl+c is still sent). {way}"
    ))
}

/// Whether the keystrokes can interrupt an agent's turn: Escape or Ctrl-C, also as a terminal that
/// reports keys by number sends them.
fn interrupts_agent(bytes: &[u8]) -> bool {
    bytes.contains(&0x03) || is_escape(bytes) || matches!(bytes, b"\x1b[99;5u")
}

/// Whether the keystrokes are Escape alone, in either spelling.
fn is_escape(bytes: &[u8]) -> bool {
    matches!(bytes, b"\x1b" | b"\x1b[27u")
}

/// Whether a person's keystrokes leave something on the line: `None` when they
/// change nothing about that.
fn line_after(bytes: &[u8], shell: bool) -> Option<bool> {
    let ends_line = |b: &u8| matches!(b, b'\r' | b'\n' | 0x03 | 0x15);
    // A paste holds its line endings until Enter is pressed after it.
    if bytes.windows(6).any(|w| w == b"\x1b[200~") && !bytes.ends_with(b"\r") {
        return Some(true);
    }
    // Escape alone types nothing. What an agent may do about it: [`AgentsHere::prompt_put_back`].
    if is_escape(bytes) {
        return None;
    }
    let ended = bytes.iter().rposition(ends_line);
    let rest = &bytes[ended.map_or(0, |at| at + 1)..];
    // In a shell, Up and Down bring a line back from history.
    let recalled = shell
        && rest
            .windows(3)
            .any(|w| matches!(w, b"\x1b[A" | b"\x1b[B" | b"\x1bOA" | b"\x1bOB"));
    if recalled || crate::terminal::input_answers_prompt(rest) {
        return Some(true);
    }
    ended.map(|_| false)
}

/// Why nothing may be typed into this child now, going by its record: it has
/// ended, a dialog is open in it, or a person is typing there.
fn typing_hold(
    rec: &OrchestratedRecord,
    tel: &crate::terminal::SessionTelemetry,
    now_ms: u64,
) -> Option<&'static str> {
    if rec.ended || tel.ended {
        return Some("child terminal session has already ended");
    }
    if tel.agent_prompt.is_some() || !rec.asked.is_empty() {
        return Some(
            "child_needs_human_input: child session is blocked waiting on a human approval or prompt dialog",
        );
    }
    if rec.unsubmitted {
        return Some(
            "input_pending: text an earlier send wrote is still on the line, not submitted; send key ctrl+c first",
        );
    }
    let typing = rec.human_dirty_prompt
        || rec
            .last_human_input_ms
            .is_some_and(|ms| now_ms.saturating_sub(ms) < HUMAN_TYPING_GRACE_MS);
    if typing {
        return Some("human_typing_active: a human user is actively typing in this child terminal");
    }
    (!rec.agents.prompt_put_back.is_empty()).then_some(
        "input_pending: Escape was pressed in a turn, and the agent may have put that prompt back on its line, where this would be submitted behind it; read the terminal, and if the agent is not at work send key ctrl+c first",
    )
}

/// How long the first `send` into a shell just started waits for its prompt.
const FIRST_PROMPT_WAIT: Duration = Duration::from_secs(5);
/// How long an `exec` waits for the prompt of the shell it started itself.
/// Longer than [`FIRST_PROMPT_WAIT`]: that shell is closed when it does not
/// come, so there is no sending again, and start-up files that load version
/// managers take seconds.
const NEW_SHELL_WAIT: Duration = Duration::from_secs(15);
/// The most an `exec` that starts its own shell takes, from the start of that
/// shell to its answer. An MCP call is answered with a time-out after 60 s
/// ([`crate::mcp::DEFAULT_CALL_BUDGET_MS`]), and that answer names no child: the
/// caller could neither wait for the command nor close its shell.
const NEW_SHELL_EXEC_LIMIT: Duration = Duration::from_secs(55);

/// The `timeout_ms` left for the command of an `exec` whose own shell was
/// started `since` ago, so that the answer keeps to [`NEW_SHELL_EXEC_LIMIT`].
fn new_shell_timeout_ms(timeout_ms: Option<u64>, since: Duration) -> u64 {
    let left = NEW_SHELL_EXEC_LIMIT.saturating_sub(since).as_millis();
    timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .min(u64::try_from(left).unwrap_or(u64::MAX))
        .max(1)
}

/// How long after its start a shell counts as just started.
const JUST_STARTED: Duration = Duration::from_secs(30);

const NO_PROMPT: &str = "child_state_unseen: this shell has not shown its first prompt, so only ctrl+c and ctrl+d are sent to it. Wait and send again; if something in its start-up files is asking a question, ask the person to answer it in the tab. If a start-up file replaces the shell with another one, agents cannot type here";

/// Why an `exec` did not run in the shell it had started for it.
const NEW_SHELL_NO_PROMPT: &str = "child_state_unseen: the new shell did not get to its first prompt, or a program its start-up files run is still in front of it, so the command was not run and that shell was closed. If something in its start-up files is asking a question, open a shell with waylode_terminal_spawn, ask the person to answer it in the tab, then exec with that child_session_id. If a start-up file replaces the shell with another one, agents cannot type here";

/// Holds a `send` or `exec` into a shell that was just started until it is at its first
/// prompt, once per terminal and for [`FIRST_PROMPT_WAIT`] at most. It decides
/// nothing: [`refuse_typing`] does, afterwards. No lock is held while it
/// sleeps, and it ends with the terminal, or with whatever else holds typing.
fn await_first_prompt(state: &TerminalSessions, session_id: &str) {
    let until = Instant::now() + FIRST_PROMPT_WAIT;
    loop {
        let _ = settle_screen(state, session_id, Duration::ZERO);
        let ready = {
            let now_ms = clock_ms();
            let inner = state.orchestration.lock();
            let Some(rec) = inner.sessions.get(session_id) else {
                return;
            };
            let Some(startup) = rec.startup.as_ref() else {
                return;
            };
            if startup.waited || startup.since.elapsed() >= JUST_STARTED {
                return;
            }
            let tel = rec
                .telemetry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if tel.ended || typing_hold(rec, &tel, now_ms).is_some() {
                return;
            }
            // A shell that reports no prompt has printed one by the time it
            // is at its line.
            match startup.prompt_key {
                Some(_) => startup.reported,
                None => tel.last_output_ms > 0 || rec.observed_bytes > 0,
            }
        };
        if (ready && shell_at_line(state, session_id)) || Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if let Some(startup) = state
        .orchestration
        .lock()
        .sessions
        .get_mut(session_id)
        .and_then(|rec| rec.startup.as_mut())
    {
        startup.waited = true;
    }
}

/// Whether the shell an `exec` has just started may be given its command.
/// Less strict than [`refuse_typing`] where that would refuse a healthy shell
/// for good: a job its start-up files leave running does not count once the
/// shell has reported its prompt.
fn refuse_new_shell(
    state: &TerminalSessions,
    parent_key: &str,
    session_id: &str,
    canonical_repo: &str,
) -> Result<(), String> {
    let prompted = {
        let now_ms = clock_ms();
        let inner = state.orchestration.lock();
        let rec = authorize_child(&inner, parent_key, session_id, canonical_repo)?;
        let tel = rec
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(why) = typing_hold(rec, &tel, now_ms) {
            return Err(why.into());
        }
        // A terminal host from before prompts were reported says nothing about
        // a start: its shells are typed into as they always were.
        let Some(startup) = rec.startup.as_ref() else {
            return Ok(());
        };
        let silent = tel.last_output_ms == 0 && rec.observed_bytes == 0;
        if startup.prompt_unreported() || (startup.prompt_key.is_none() && silent) {
            return Err(NO_PROMPT.into());
        }
        startup.reported
    };
    if shell_at_line_after(state, session_id, prompted) {
        Ok(())
    } else {
        Err(NO_PROMPT.into())
    }
}

/// Whether a new shell refused with `why` may still come to its prompt: it is
/// starting, or a person is typing, such as the answer its start-up files want.
fn may_come_to_its_prompt(why: &str) -> bool {
    why.starts_with("child_state_unseen") || why.starts_with("human_typing_active")
}

/// Whether a caller may type into a child that is already running. `send` and
/// `exec` both ask here, immediately before they write; a peer wake asks the
/// same [`typing_hold`].
fn refuse_typing(
    state: &TerminalSessions,
    parent_key: &str,
    session_id: &str,
    canonical_repo: &str,
    end_of_input: bool,
) -> Result<(), String> {
    let (launcher, reported) = {
        let now_ms = clock_ms();
        let inner = state.orchestration.lock();
        let rec = authorize_child(&inner, parent_key, session_id, canonical_repo)?;
        let tel = rec
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(why) = typing_hold(rec, &tel, now_ms) {
            return Err(why.into());
        }
        // Ctrl-D ends what is in front; anything else waits for the prompt.
        if !end_of_input && rec.startup.as_ref().is_some_and(Startup::prompt_unreported) {
            return Err(NO_PROMPT.into());
        }
        (rec.launcher.clone(), rec.hook_seen && rec.hooks_wired)
    };
    // Ctrl-D, like Ctrl-C, ends the program in front of a shell.
    if launcher == "shell" {
        if end_of_input {
            return Ok(());
        }
        if !child_shell_is_posix() {
            return Err(SEND_NEEDS_POSIX.into());
        }
    }
    // Outside the lock: this may read the process table.
    refuse_unseen_dialog(state, session_id, &launcher, reported)
}

const IN_PIECES: &str = "shell_input_in_pieces: a shell takes a command only whole and with its Enter; send the whole line with submit (or use exec, on macOS and Linux)";
const LINE_KEY: &str = "shell_key_refused: enter, escape, tab and the arrows are not sent to a shell; send the whole line (or use exec, on macOS and Linux)";

/// What a shell child may be typed: a whole command with its Enter, which the
/// policy judges, or a Ctrl-C or Ctrl-D. Whether the shell is there to take it
/// is [`refuse_unseen_dialog`]'s question.
fn refuse_shell_input(
    input: &str,
    key: Option<&[u8]>,
    submit: Option<bool>,
    pasted: bool,
) -> Result<(), String> {
    match key {
        Some(b"\x03" | b"\x04") => Ok(()),
        Some(_) => Err(LINE_KEY.into()),
        None if submit == Some(false) => Err(IN_PIECES.into()),
        None if input.trim().is_empty() => Err(LINE_KEY.into()),
        None => refuse_shell_text(input, pasted),
    }
}

const EXEC_NEEDS_POSIX: &str = "exec_unsupported: this shell isn't supported; exec needs sh, bash, zsh, dash or ksh. Spawn with command, then wait and read";
const SEND_NEEDS_POSIX: &str = "shell_unsupported: this shell isn't supported; send types only into sh, bash, zsh, dash or ksh, and ctrl+c and ctrl+d. Spawn with command, then wait and read";
/// Decodes an `exec` command.
const PRINTF: &str = "/usr/bin/printf";

/// Whether `shell`, as the system names it, reads the POSIX language that the
/// exec wrapper and the command policy are written for.
fn posix_shell(shell: &str) -> bool {
    let name = shell
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shell)
        .to_ascii_lowercase();
    matches!(
        name.strip_suffix(".exe").unwrap_or(&name),
        "bash" | "sh" | "zsh" | "dash" | "ksh"
    )
}

/// Whether the shell an agent's child runs is one. Every such child runs the
/// system's default shell.
fn child_shell_is_posix() -> bool {
    posix_shell(&crate::terminal::default_shell())
}

/// `text` as it is typed at a shell: on Windows each line ends with what the
/// Enter key sends.
fn enter_endings(text: String, windows: bool) -> String {
    if windows {
        text.replace("\r\n", "\r").replace('\n', "\r")
    } else {
        text
    }
}

/// Why this text may not be typed at a shell as it stands.
fn refuse_shell_text(text: &str, pasted: bool) -> Result<(), String> {
    refuse_definition(text)?;
    let cmd = cfg!(windows) && !child_shell_is_posix();
    match shell_text::refusal(text, cmd, pasted) {
        Some(why) => Err(format!(
            "shell_input_refused: {why}; exec runs it as written (macOS and Linux)"
        )),
        None => Ok(()),
    }
}

/// Why `text` may not be run at all: it changes what a later command runs, or
/// leaves something to run.
fn refuse_definition(text: &str) -> Result<(), String> {
    match shell_text::definition(text) {
        Some(why) => Err(format!(
            "shell_input_refused: {why}; nothing was run. Write the file with your own file tool and run it afterwards; short content can go as a quoted argument (printf '%s' '…' > file)"
        )),
        None => Ok(()),
    }
}

/// Writes `body`, then `tail` once `settle` returns, asking `check` immediately
/// before each, so that what opened or who started typing in the meantime still
/// holds the write back. An error carries whether `body` had already gone.
fn write_checked(
    body: &[u8],
    tail: Option<&[u8]>,
    mut check: impl FnMut() -> Result<(), String>,
    mut write: impl FnMut(&[u8]) -> Result<(), String>,
    settle: impl FnOnce(),
) -> Result<(), (String, bool)> {
    check().map_err(|why| (why, false))?;
    write(body).map_err(|why| (why, false))?;
    let Some(tail) = tail else {
        return Ok(());
    };
    settle();
    check()
        .and_then(|()| write(tail))
        .map_err(|why| (why, true))
}

/// Where no command marks say so, a shell counts as busy unless it is seen to
/// run nothing.
fn busy_unmarked(state: &TerminalSessions, session_id: &str, launcher: &str) -> bool {
    !sees_agent_state() && launcher == "shell" && program_running(state, session_id) != Some(false)
}

/// Whether an agent in terminal `session_id` is at work by what was reported from there and what
/// the session scan `seen` says of it: one is in a turn, whatever another reports, a dialog waits
/// for an answer, or the terminal itself shows an agent working or blocked. A `send` with
/// `if_idle` and a close that is not forced both ask here.
///
/// Often no hook runs when a turn is interrupted or an agent is killed, so a turn can outlast its
/// agent, and the reports of others cannot tell that for certain. Of a turn that they put in doubt,
/// the scan says whether it goes on; of any other, whether it is over, unless a question is still
/// open.
fn agent_reports_work(
    session_id: &str,
    rec: &OrchestratedRecord,
    tel: &crate::terminal::SessionTelemetry,
    seen: &AgentsInTerminals,
) -> bool {
    use crate::alerts::scan::HerdrState;
    let status = tel.herdr_status.as_ref().is_some_and(|h| {
        // Where a hook set it, a turn began, and that is judged below.
        at_work(h.state) && !(h.state == HerdrState::Working && rec.agents.any_in_turn())
    });
    let in_turn = rec.agents.list.iter().any(|agent| {
        agent.turn.is_some_and(|since| {
            if agent.in_doubt || command_is_over(agent, tel) {
                seen.is_at_work(session_id, &agent.session)
            } else {
                !(rec.asked.is_empty() && seen.is_over(session_id, &agent.session, since))
            }
        })
    });
    tel.agent_prompt.is_some() || status || in_turn
}

fn at_work(state: crate::alerts::scan::HerdrState) -> bool {
    use crate::alerts::scan::HerdrState;
    matches!(state, HerdrState::Working | HerdrState::Blocked)
}

/// Whether the command that `agent` ran in is over. Where the shell marked none as running when the
/// agent's turn began, it cannot tell: the agent runs in the background, or the shell, or another
/// one inside it, marks its prompts only.
fn command_is_over(agent: &AgentHere, tel: &crate::terminal::SessionTelemetry) -> bool {
    agent.in_command && !tel.command_running
}

/// How long after a key interrupted a turn the calls that it stopped may still report their end.
/// Codex runs Claude Code's hooks file, which reports those like any other call that finished.
const INTERRUPTED_CALL_GRACE: Duration = Duration::from_secs(3);

/// How long after a prompt a report that a turn was interrupted can still be about the turn before
/// it. Codex ends that hook after three seconds at the latest.
const INTERRUPTION_REPORT_GRACE: Duration = Duration::from_secs(5);

/// How long after a hook reported the start of a turn the session scan is not believed when it
/// calls that session idle: Claude Code writes its session list on its own time, after the hook.
const TURN_START_GRACE: Duration = Duration::from_secs(10);

/// The agents that run in the terminals of a repository.
#[derive(Default)]
struct AgentsInTerminals {
    /// Those not known to be idle: terminal, peer id and session.
    at_work: Vec<(String, String, Option<String>)>,
    /// Terminal and session of those in no turn, whatever they reported last: the session scan
    /// itself found them between turns, or their process is gone.
    over: BTreeSet<(String, String)>,
    /// When the scan began; `None` when there was none.
    looked_at: Option<Instant>,
}

impl AgentsInTerminals {
    /// The peer id of an agent in terminal `session_id` that is not known to be idle.
    fn in_terminal(&self, session_id: &str) -> Option<&str> {
        let mut there = self.at_work.iter().filter(|(at, ..)| at == session_id);
        there.next().map(|(_, peer, _)| peer.as_str())
    }

    /// Whether agent session `agent` was seen running in terminal `session_id` and not idle.
    fn is_at_work(&self, session_id: &str, agent: &str) -> bool {
        self.at_work.iter().any(|(at, _, session)| {
            at == session_id
                && session
                    .as_deref()
                    .is_some_and(|session| session.eq_ignore_ascii_case(agent))
        })
    }

    /// Whether agent session `agent` in terminal `session_id` was seen idle or gone, late enough
    /// after it reported at `since` that a turn began.
    fn is_over(&self, session_id: &str, agent: &str, since: Instant) -> bool {
        self.looked_at
            .is_some_and(|at| at.saturating_duration_since(since) >= TURN_START_GRACE)
            && self
                .over
                .contains(&(session_id.to_owned(), agent.to_ascii_lowercase()))
    }
}

/// The terminals of the repository that a running agent is in, by what it does.
///
/// A tab launched straight into an agent has no shell to mark a command as
/// running, so its telemetry can read as idle through a whole turn. The peer
/// listing has the terminal from the session scan where it sees the agent, and
/// for Claude Code the state too, else from what its hooks or registration
/// recorded. An agent that reports nothing counts as at work.
fn agents_in_terminals(
    state: &TerminalSessions,
    repo_path: &str,
) -> Result<AgentsInTerminals, String> {
    let interrupted: BTreeSet<(String, String)> = {
        let inner = state.orchestration.lock();
        let agents = inner
            .sessions
            .iter()
            .flat_map(|(id, rec)| rec.agents.list.iter().map(move |agent| (id, agent)));
        agents
            .filter(|(_, agent)| agent.interrupted.is_some())
            .map(|(id, agent)| (id.clone(), agent.session.to_ascii_lowercase()))
            .collect()
    };
    let looked_at = Some(Instant::now());
    let listing = crate::engine::agent_bus::list_reconciled_peers_reporting(repo_path)
        .map_err(|err| format!("cannot tell whether an agent is at work: {}", err.message()))?;
    let session_of = |peer_id: &str| {
        listing
            .peers
            .iter()
            .find(|p| p.record.peer_id == peer_id)
            .and_then(|p| p.record.provider_session_id.as_deref())
    };
    // What the scan saw, not what a record says, and of the session the record names, not of one
    // its process went on to.
    let seen_idle = listing
        .peers
        .iter()
        .filter(|p| p.is_idle())
        .filter_map(|p| {
            let seen = p.seen.as_ref().filter(|seen| {
                seen.turn_state.is_some() && !seen.outlives_session && !seen.leftover
            })?;
            Some((
                seen.terminal_session_id.as_deref()?,
                p.record.provider_session_id.as_deref()?,
            ))
        });
    // A session open in two tabs is one peer, and either tab can be the busy one.
    let second_idle = listing
        .second_processes
        .iter()
        .filter(|second| second.idle)
        .filter_map(|second| {
            Some((
                second.terminal_session_id.as_deref()?,
                session_of(&second.peer_id)?,
            ))
        });
    // Killed, on its own or with the agent that ran it. The process its hooks recorded was looked
    // for; one that no scan could see is not known to be gone.
    let gone = listing
        .peers
        .iter()
        .filter(|p| matches!(p.liveness.as_str(), "exited" | "resumable") && !p.is_running())
        .filter(|p| p.record.pid.is_some() && p.record.proc_start_ns.is_some())
        .filter_map(|p| Some((p.terminal()?, p.record.provider_session_id.as_deref()?)));
    let over = seen_idle
        .chain(second_idle)
        .chain(gone)
        .map(|(terminal, agent)| (terminal.to_owned(), agent.to_ascii_lowercase()))
        .collect();
    // An interrupted turn has no end in the record. Where the same process has reported from another
    // session since, it is not in that turn any more. Antigravity reports a turn that was cancelled,
    // and one process of it can run several conversations at once.
    let went_on = |p: &crate::engine::agent_bus::ReconciledPeer| {
        let session = p.terminal().zip(p.record.provider_session_id.as_deref());
        let session = session.map(|(at, agent)| (at.to_owned(), agent.to_ascii_lowercase()));
        p.process()
            .filter(|(_, start)| start.is_some())
            .filter(|_| session.is_some_and(|session| interrupted.contains(&session)))
            .filter(|_| p.record.provider != "agy")
            .is_some_and(|process| {
                listing.peers.iter().any(|later| {
                    later.liveness == "live"
                        && later.process() == Some(process)
                        && later.terminal() == p.terminal()
                        && later.record.updated_at_ms > p.record.updated_at_ms
                })
            })
    };
    let second = listing
        .second_processes
        .iter()
        .filter(|second| !second.idle)
        .filter_map(|second| {
            Some((
                second.terminal_session_id.clone()?,
                second.peer_id.clone(),
                session_of(&second.peer_id).map(str::to_owned),
            ))
        });
    let at_work = listing
        .peers
        .iter()
        .filter(|p| matches!(p.liveness.as_str(), "live" | "unknown") && !p.is_idle())
        .filter(|&p| !went_on(p))
        .filter_map(|p| {
            Some((
                p.terminal()?.to_owned(),
                p.record.peer_id.clone(),
                p.record.provider_session_id.clone(),
            ))
        })
        .chain(second)
        .collect();
    Ok(AgentsInTerminals {
        at_work,
        over,
        looked_at,
    })
}

/// Judges `text` as a shell would run it: each line, and where there is more
/// than one, the whole.
/// A carriage return ends a line, as it does when typed. The flag is true only
/// when something was judged and every judgment was complete.
fn gate_lines(cwd: &str, text: &str) -> Result<(bool, Option<String>), String> {
    gate_lines_with(cwd, text, crate::hooks::gate_child_command)
}

/// The ledger action of a command an agent had this app run in a child shell.
///
/// Not `session.command`: that one means a transcript import wrote the row
/// (`ingest::transcript::ACTIONS`), and the import's watermark and the reflog
/// attribution both read it as such.
const CHILD_COMMAND_ACTION: &str = "session.child_command";

/// How a child command came out, as its ledger row keeps it.
enum ChildCommandEnd {
    /// The gate refused it, for this reason; no byte reached the child.
    Blocked(String),
    /// The write did not complete, for this reason.
    NotWritten(String),
    /// It was written and nobody waited for it.
    Written,
    /// It was written and waited for. `None` where no exit code was seen.
    Waited {
        exit_code: Option<i32>,
        timed_out: bool,
    },
}

struct ChildCommand {
    /// The checkout the child works in.
    repository: String,
    /// `None` when the command was refused before there was a child.
    child_session_id: Option<String>,
    parent_session_id: String,
    operation: &'static str,
    command: String,
    gate_checked: bool,
    gate_notice: Option<String>,
}

impl ChildCommand {
    /// Records the command on a thread of its own, as `session.spawn` is: the
    /// caller never waits on Git or on the ledger, and a row that could not be
    /// written is counted there and refuses nothing.
    fn record(self, end: ChildCommandEnd) {
        let work = move || {
            let _ = crate::ledger::record(self.draft(end));
        };
        if let Err(error) = crate::supervisor::spawn_one_of_many(
            "child-command-ledger",
            "child command ledger record",
            work,
        ) {
            log::warn!(target: "terminal", "{CHILD_COMMAND_ACTION} was not recorded: {error}");
        }
    }

    fn draft(self, end: ChildCommandEnd) -> crate::ledger::Draft {
        use crate::ledger::{bindings, ActorKind, Outcome};
        let address = bindings::repository_address(&self.repository).ok();
        let repo_path = address
            .as_ref()
            .map_or_else(|| self.repository.clone(), |a| a.anchor.clone());
        let worktree_path = address
            .as_ref()
            .and_then(|a| (a.worktree != a.anchor).then(|| a.worktree.clone()));
        let task_id =
            address.and_then(|a| bindings::resolve(&a.anchor, &a.worktree).ok().flatten());

        // The ledger has no outcome for "unknown". As on an imported row, a
        // command whose end was not seen is `ok`; `result` says it was not.
        let (outcome, result, why, exit_code) = match end {
            ChildCommandEnd::Blocked(why) => (Outcome::Blocked, "blocked", Some(why), None),
            ChildCommandEnd::NotWritten(why) => (Outcome::Failed, "not_written", Some(why), None),
            ChildCommandEnd::Written => (Outcome::Ok, "unobserved", None, None),
            ChildCommandEnd::Waited {
                exit_code: Some(code),
                ..
            } => match code {
                0 => (Outcome::Ok, "ok", None, Some(0)),
                _ => (Outcome::Failed, "error", None, Some(code)),
            },
            ChildCommandEnd::Waited {
                exit_code: None,
                timed_out: true,
            } => (Outcome::Ok, "timed_out", None, None),
            ChildCommandEnd::Waited {
                exit_code: None,
                timed_out: false,
            } => (Outcome::Ok, "unobserved", None, None),
        };
        let mut detail = json!({
            "source": "orchestrate",
            "operation": self.operation,
            "parent_session_id": self.parent_session_id,
            "result": result,
            "gate_checked": self.gate_checked,
        });
        if let Some(notice) = self.gate_notice {
            detail["gate_notice"] = scrub_session_tokens(&notice).into();
        }
        if let Some(why) = why {
            detail["reason"] = scrub_session_tokens(&why).into();
        }
        if let Some(code) = exit_code {
            detail["exit_code"] = code.into();
        }
        crate::ledger::Draft {
            repo_path,
            worktree_path,
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some(self.parent_session_id),
            session_id: self.child_session_id,
            task_id,
            action: CHILD_COMMAND_ACTION.to_string(),
            object: Some(scrub_session_tokens(&self.command)),
            outcome: Some(outcome),
            detail_json: Some(detail.to_string()),
            ..Default::default()
        }
    }
}

/// [`gate_lines`] with the judge of one command named.
fn gate_lines_with(
    cwd: &str,
    text: &str,
    judge: impl Fn(&str, &str) -> Result<Option<String>, String>,
) -> Result<(bool, Option<String>), String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let whole = (lines.len() > 1).then(|| text.trim());
    let mut notices: Vec<String> = Vec::new();
    let mut checked_all = !lines.is_empty();
    for command in lines.into_iter().chain(whole) {
        if let Some(notice) = judge(cwd, command)? {
            if notice.contains("UNGATED") {
                checked_all = false;
            }
            if !notices.contains(&notice) {
                notices.push(notice);
            }
        }
    }
    let combined = (!notices.is_empty()).then(|| notices.join("\n"));
    Ok((checked_all, combined))
}

fn admit_trusted_repo(repo_path: &str) -> Result<crate::repository_trust::TrustedRepoRoot, String> {
    let trusted = crate::repository_trust::TrustedRepoRoot::require(Path::new(repo_path))
        .map_err(|e| e.into_message())?;
    let _ = validate_repo(repo_path).map_err(|e| e.into_message())?;
    Ok(trusted)
}

fn canonical_trusted_repo(repo_path: &str) -> Result<std::path::PathBuf, String> {
    admit_trusted_repo(repo_path).map(|trusted| trusted.path().to_path_buf())
}

/// Returns `true` when two checkout paths are identical or belong to the same
/// Git repository family (identical canonical `git-common-dir`).
pub(crate) fn same_repo_family(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let common = |p: &str| {
        crate::engine::git_cli::resolve_git_common_dir(Path::new(p))
            .ok()
            .map(|c| std::fs::canonicalize(&c).unwrap_or(c))
    };
    match (common(a), common(b)) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}

/// Resolves a requested child `cwd` against `repo_buf` OR any registered git
/// worktree belonging to the same repository family (including `layout: "sibling"`
/// worktrees outside `repo_buf`). Returns `(worktree_root, optional_rel_subpath, resolved_cwd)`.
fn resolve_repo_family_cwd(
    repo_buf: &Path,
    requested: &str,
) -> Result<(std::path::PathBuf, Option<String>, std::path::PathBuf), String> {
    if let Ok(resolved) = sandbox_join_canonical(repo_buf, requested) {
        if resolved.is_dir() {
            let rel = resolved
                .strip_prefix(repo_buf)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().into_owned());
            return Ok((repo_buf.to_path_buf(), rel, resolved));
        }
    }
    let raw = Path::new(requested);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        repo_buf.join(raw)
    };
    let canonical = std::fs::canonicalize(&candidate).map_err(|_| {
        "requested child cwd is not an existing directory inside repo_path or a registered worktree of this repository".to_string()
    })?;
    if !canonical.is_dir() {
        return Err(
            "requested child cwd is not an existing directory inside repo_path or a registered worktree of this repository"
                .into(),
        );
    }
    let repo_common = crate::engine::git_cli::resolve_git_common_dir(repo_buf)
        .ok()
        .map(|c| std::fs::canonicalize(&c).unwrap_or(c));
    let repo_str = repo_buf.to_string_lossy();
    if let Ok(worktrees) = crate::engine::worktree::list_worktrees_lite(&repo_str) {
        for wt in worktrees {
            let wt_canon = std::fs::canonicalize(Path::new(&wt.path))
                .unwrap_or_else(|_| std::path::PathBuf::from(&wt.path));
            if canonical == wt_canon || canonical.starts_with(&wt_canon) {
                let wt_common = crate::engine::git_cli::resolve_git_common_dir(&wt_canon)
                    .ok()
                    .map(|c| std::fs::canonicalize(&c).unwrap_or(c));
                if repo_common.is_some() && wt_common == repo_common {
                    let rel = canonical
                        .strip_prefix(&wt_canon)
                        .ok()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.to_string_lossy().into_owned());
                    return Ok((wt_canon, rel, canonical));
                }
            }
        }
    }
    Err(
        "requested child cwd escapes repo_path and does not target a registered git worktree of this repository"
            .into(),
    )
}

/// [`canonical_trusted_repo`] for the three terminal reads (`list`, `read`,
/// `wait`), which only look at the registry: an inert repository is admitted
/// too. Every call that starts, writes to, closes or opens something stays on
/// [`canonical_trusted_repo`].
pub(crate) fn canonical_readable_repo(repo_path: &str) -> Result<std::path::PathBuf, String> {
    crate::repository_trust::require_git_safe(Path::new(repo_path))
        .map_err(|e| e.into_message())?;
    let validated =
        crate::engine::git_cli::validate_repo_git_safe(repo_path).map_err(|e| e.into_message())?;
    Ok(std::fs::canonicalize(&validated).unwrap_or(validated))
}

#[derive(Debug, Clone)]
enum CallerIdentity {
    Session {
        id: String,
        posture: crate::isolation::policy::IsolationPosture,
    },
    External(String),
}

impl CallerIdentity {
    fn parent_key(&self) -> &str {
        match self {
            Self::Session { id, .. } | Self::External(id) => id.as_str(),
        }
    }

    fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    fn isolation_posture(
        &self,
        effective: crate::isolation::policy::IsolationPosture,
    ) -> crate::isolation::policy::IsolationPosture {
        match self {
            Self::Session { posture, .. } => *posture,
            // No session, so no sandbox of its own: it is held to what the host
            // is configured for rather than assumed to be unconfined.
            Self::External(_) => effective,
        }
    }
}

pub(crate) fn enforce_child_spawn_posture(
    parent: crate::isolation::policy::IsolationPosture,
    child: crate::isolation::policy::IsolationPosture,
) -> Result<(), String> {
    if !crate::isolation::policy::can_spawn_child(parent, child) {
        return Err(format!(
            "monotonic isolation violation: session at '{}' posture cannot spawn a '{}' child",
            parent.as_str(),
            child.as_str()
        ));
    }
    Ok(())
}

pub(crate) fn authorize_host_mutation(
    posture: crate::isolation::policy::IsolationPosture,
    operation: &str,
) -> Result<(), String> {
    if !crate::isolation::policy::can_execute_host_mutation(posture) {
        return Err(format!(
            "isolation violation: session at '{}' posture cannot execute unsandboxed host operation '{operation}'",
            posture.as_str()
        ));
    }
    Ok(())
}

fn authorize_caller(
    registry: &OrchestrationRegistry,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
    external_caller_id: Option<&str>,
    canonical_repo: &str,
) -> Result<CallerIdentity, String> {
    if caller_session_id.is_some() != caller_token.is_some() {
        return Err(CREDENTIAL_REFUSAL.to_string());
    }
    if let (Some(sid), Some(tok)) = (caller_session_id, caller_token) {
        if !is_session_id(sid) {
            return Err(CREDENTIAL_REFUSAL.to_string());
        }
        let provided = hash_token(tok)?;
        let inner = registry.lock();
        let Some(record) = inner.sessions.get(sid) else {
            return Err(CREDENTIAL_REFUSAL.to_string());
        };
        if record.ended || !same_repo_family(&record.repo_path, canonical_repo) {
            return Err(CREDENTIAL_REFUSAL.to_string());
        }
        let Some(stored) = &record.token_hash else {
            return Err(CREDENTIAL_REFUSAL.to_string());
        };
        if !ct_eq_32(stored, &provided) {
            return Err(CREDENTIAL_REFUSAL.to_string());
        }
        return Ok(CallerIdentity::Session {
            id: sid.to_owned(),
            posture: record.isolation_posture,
        });
    }

    let Some(ext) = external_caller_id else {
        return Err(CREDENTIAL_REFUSAL.to_string());
    };
    if !is_valid_external_caller_id(ext) {
        return Err(CREDENTIAL_REFUSAL.to_string());
    }
    Ok(CallerIdentity::External(ext.to_owned()))
}

/// The terminal session a kickoff says asked for it, once its token is checked.
/// The session may belong to another repository than the one it starts an agent
/// in: this is about who asks and what they may do, not about access to a child.
pub(crate) fn kickoff_caller(
    state: &TerminalSessions,
    repo_path: &str,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
) -> Result<crate::agent_start::Caller, String> {
    canonical_trusted_repo(repo_path)?;
    let own_repo = {
        let inner = state.orchestration.lock();
        caller_session_id
            .and_then(|id| inner.sessions.get(id))
            .map(|record| record.repo_path.clone())
            .unwrap_or_default()
    };
    let caller = authorize_caller(
        &state.orchestration,
        caller_session_id,
        caller_token,
        None,
        &own_repo,
    )?;
    Ok(session_caller(state, caller.parent_key()))
}

/// The agent and mode the live session `id` was started with.
fn session_caller(state: &TerminalSessions, id: &str) -> crate::agent_start::Caller {
    let recorded = state
        .orchestration
        .lock()
        .sessions
        .get(id)
        .map(|rec| (rec.launcher.clone(), rec.launch_mode.clone()));
    let (launcher, mode) = recorded.unwrap_or_default();
    // A session the app took back after a restart is known only to the ledger.
    let mode = mode.or_else(|| state.session_ledger.brief(id).and_then(|row| row.mode));
    crate::agent_start::Caller::session(launcher, mode)
}

/// Decides the permission mode a child terminal starts in, before anything is
/// made for it, and puts it in `agent` when it is not what was asked for.
/// Returns what the person is told once it started.
fn decide_child_start(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    caller: &CallerIdentity,
    canonical_repo: &str,
    launcher: Option<&str>,
    agent: &mut Option<AgentLaunchOptions>,
) -> Result<Option<crate::agent_start::Beyond>, String> {
    // What a child starts in when it names no mode (`build_agent_child_args`).
    const CHILD_DEFAULT: &str = "ask";
    let launcher = launcher.map(str::trim).unwrap_or_default();
    if launcher.is_empty() || launcher == "shell" {
        return Ok(None);
    }
    let hold = crate::tool_config::agent_starts().holds_to_caller();
    let who = match caller {
        CallerIdentity::Session { id, .. } => session_caller(state, id),
        CallerIdentity::External(id) => mavi_thread_of_owner(id)
            .and_then(|key| ui.thread_caller(canonical_repo, key))
            .unwrap_or_default(),
    };
    crate::agent_start::refuse_thread_without_delegation(&who, hold)?;
    if !matches!(launcher, "claude" | "agy" | "codex" | "grok") {
        // It takes no mode, so it cannot be started in a smaller one.
        if hold {
            crate::agent_start::resolve(Some(CHILD_DEFAULT), CHILD_DEFAULT, launcher, &who, true)?;
        }
        return Ok(None);
    }
    let requested = agent.as_ref().and_then(|options| options.mode.clone());
    if requested
        .as_deref()
        .is_some_and(|mode| !CHILD_PERMISSION_MODES.contains(&mode))
    {
        // Refused as an unknown mode when its arguments are built.
        return Ok(None);
    }
    let decision =
        crate::agent_start::resolve(requested.as_deref(), CHILD_DEFAULT, launcher, &who, hold)?;
    if decision.mode != requested.as_deref().unwrap_or(CHILD_DEFAULT) {
        agent.get_or_insert_with(Default::default).mode = Some(decision.mode);
    }
    Ok(decision.beyond)
}

fn authorize_child<'a>(
    inner: &'a RegistryInner,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
) -> Result<&'a OrchestratedRecord, String> {
    if !is_session_id(child_session_id) || child_session_id == caller_key {
        return Err(LINEAGE_REFUSAL.to_string());
    }
    let Some(record) = inner.sessions.get(child_session_id) else {
        return Err(LINEAGE_REFUSAL.to_string());
    };
    if record.parent_session_id.as_deref() != Some(caller_key)
        || !same_repo_family(&record.repo_path, canonical_repo)
    {
        return Err(LINEAGE_REFUSAL.to_string());
    }
    Ok(record)
}

fn authorize_readable_session<'a>(
    inner: &'a RegistryInner,
    caller_key: &str,
    target_session_id: &str,
    canonical_repo: &str,
    allow_repo_shells: bool,
) -> Result<(&'a OrchestratedRecord, bool), String> {
    if !is_session_id(target_session_id) || target_session_id == caller_key {
        return Err(LINEAGE_REFUSAL.to_string());
    }
    let Some(record) = inner.sessions.get(target_session_id) else {
        return Err(LINEAGE_REFUSAL.to_string());
    };
    if !same_repo_family(&record.repo_path, canonical_repo) {
        return Err(LINEAGE_REFUSAL.to_string());
    }
    if record.parent_session_id.as_deref() == Some(caller_key) {
        return Ok((record, true));
    }
    if allow_repo_shells && record.parent_session_id.is_none() && record.launcher == "shell" {
        return Ok((record, false));
    }
    Err(LINEAGE_REFUSAL.to_string())
}

/// The largest settings file a spawn may pass on, and the largest object it may
/// become for `claude`, which takes it inline: Linux allows 128 KiB for one
/// argument, and the launch adds its own settings to it.
const MAX_SETTINGS_FILE_BYTES: u64 = 64 * 1024;

/// Settings a `claude` child may be given that only switch how it thinks, what
/// it shows or what it writes under a commit. Each takes `true` or `false`.
const CHILD_SETTING_SWITCHES: [&str; 5] = [
    "alwaysThinkingEnabled",
    "autoCompactEnabled",
    "includeCoAuthoredBy",
    "showThinkingSummaries",
    "verbose",
];

/// The tool and the path of a rule for Claude Code's file tools, `Tool(path)`.
fn file_rule(rule: &str) -> Option<(&str, &str)> {
    let (tool, rest) = rule.split_once('(')?;
    let path = rest.strip_suffix(')')?;
    matches!(
        tool.trim(),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Glob" | "Grep" | "Cd"
    )
    .then_some((tool, path))
}

/// Whether `rule` takes the paths it names out of the rules listed before it.
fn is_carve_out(rule: &str) -> bool {
    file_rule(rule).is_some_and(|(_, path)| path.trim_start().starts_with('!'))
}

/// Whether `rule` has the form `Tool` or `Tool(content)`.
fn is_permission_rule(rule: &str) -> bool {
    let tool = match rule.split_once('(') {
        Some((tool, content)) if content.ends_with(')') => tool,
        Some(_) => return false,
        None => rule,
    };
    !tool.trim().is_empty() && !tool.contains(')') && !rule.contains(char::is_control)
}

/// The rules in `list`, the value of a `deny` or `ask` key, for use inline.
///
/// Claude Code reads `/path` in a rule from where the settings came from, which
/// inline settings do not have, so `folder` is written into such a rule. The
/// other forms mean the same wherever they stand.
fn inline_permission_rules(list: &Value, folder: &Path) -> Result<Vec<String>, String> {
    let Value::Array(list) = list else {
        return Err("is not a list of permission rules".into());
    };
    list.iter()
        .map(|entry| {
            let rule = entry
                .as_str()
                .filter(|rule| is_permission_rule(rule))
                .ok_or_else(|| {
                    let shown: String = entry.to_string().chars().take(120).collect();
                    format!("holds {shown}, which is not a permission rule")
                })?;
            match file_rule(rule) {
                Some((tool, path)) if path.starts_with('/') && !path.starts_with("//") => {
                    let folder = crate::isolation::provider_sandbox::claude_rule_folder(folder)
                        .map_err(|why| format!("holds {rule}, which cannot be kept: {why}"))?;
                    Ok(format!("{tool}({folder}{path})"))
                }
                _ => Ok(rule.to_owned()),
            }
        })
        .collect()
}

/// The settings a `claude` child starts with, from the text of the file its
/// caller named. `folder` is where that file is.
///
/// Only what is listed here passes: the model controls a launch has anyway, a
/// few switches, and `permissions` that take away. Whatever else Claude Code
/// reads, now or later, is refused by name: a program to run, an environment, a
/// sign-in, a server or plugin, the sandbox. `allow` rules are among it. A child
/// gets no more than its caller has, and Waylode knows only the mode a caller
/// was started in, not which rules it runs under, so it cannot tell that an
/// `allow` rule stays within them.
fn claude_child_settings(text: &str, folder: &Path) -> Result<Value, String> {
    let unavailable = |key: &str, instead: &str| {
        let key: String = key.chars().take(64).collect();
        format!("sets {key:?}, which is not available over MCP{instead}")
    };
    let mistyped = |key: &str| format!("has a value for {key:?} that Claude Code does not take");
    let text_of = |key: &str, value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| mistyped(key))
    };

    let parsed = crate::engine::conflict_resolver::json_without_duplicate_keys(text)
        .map_err(|e| format!("must hold one JSON object: {e}"))?;
    let Value::Object(mut settings) = parsed else {
        return Err("must hold one JSON object".into());
    };
    let mut models = crate::tool_config::ModelChoice::default();
    for (key, value) in &mut settings {
        match key.as_str() {
            "$schema" => {
                text_of(key, value)?;
            }
            "model" => models.model = Some(text_of(key, value)?),
            "effortLevel" => models.effort = Some(text_of(key, value)?),
            "advisorModel" => models.advisor = Some(text_of(key, value)?),
            "fallbackModel" => {
                let list = value.as_array().ok_or_else(|| mistyped(key))?;
                models.fallback = Some(
                    list.iter()
                        .map(|model| text_of(key, model))
                        .collect::<Result<_, _>>()?,
                );
            }
            "permissions" => {
                let permissions = value.as_object_mut().ok_or_else(|| mistyped(key))?;
                for (name, value) in permissions {
                    let key = format!("permissions.{name}");
                    match name.as_str() {
                        "deny" | "ask" => {
                            let rules = inline_permission_rules(value, folder)
                                .map_err(|why| format!("has {key:?}, which {why}"))?;
                            if let Some(rule) = rules.iter().find(|rule| is_carve_out(rule)) {
                                return Err(format!(
                                    "has {rule} in {key:?}; a rule that takes paths out of other rules is not available over MCP"
                                ));
                            }
                            *value = Value::from(rules);
                        }
                        "allow" if value.as_array().is_some_and(Vec::is_empty) => {}
                        "allow" => {
                            return Err(unavailable(
                                &key,
                                ": an agent gets no more permissions than the one that starts it. The person can allow it in their own Claude Code settings",
                            ))
                        }
                        "defaultMode" => {
                            return Err(unavailable(&key, "; choose the permission mode with mode"))
                        }
                        "disableBypassPermissionsMode" if value.as_str() == Some("disable") => {}
                        "disableBypassPermissionsMode" => return Err(mistyped(&key)),
                        _ => return Err(unavailable(&key, "")),
                    }
                }
            }
            switch if CHILD_SETTING_SWITCHES.contains(&switch) => {
                if !value.is_boolean() {
                    return Err(mistyped(key));
                }
            }
            _ => return Err(unavailable(key, "")),
        }
    }
    crate::workbench::terminal_command::validate_model_choice("claude", &models)?;
    Ok(Value::Object(settings))
}

/// `--settings <value>` for a spawned agent, from a repo-relative file that
/// must already exist inside the repository (symlinks resolve first, and one
/// that leaves the repository is refused).
///
/// Claude Code takes the object inline: what was checked is what it gets,
/// whatever becomes of the file, and its launch's own `--settings` (the
/// notification channel, the command gate's hook) can be folded into it
/// rather than dropped, which is what a bare file path would cause. What the
/// object may hold is [`claude_child_settings`]'s to say. No other agent gets a
/// settings file: what one may change there has not been settled, and `model`
/// and `mode` choose what a caller may.
///
/// `lane` is the worktree the child will work in when it is not `repo_root`. It
/// need not exist yet. A rule relative to the settings file means the same
/// folder there.
fn settings_flags(
    launcher: &str,
    relative: &str,
    repo_root: &Path,
    lane: Option<&Path>,
) -> Result<Vec<String>, String> {
    if launcher != "claude" {
        let instead = match launcher {
            "agy" | "codex" | "grok" => {
                "; choose its model with model and its permission mode with mode"
            }
            _ => "",
        };
        return Err(format!(
            "settings applies only to the claude launcher, not to {launcher}{instead}"
        ));
    }
    let path = sandbox_join_canonical(repo_root, relative.trim())?;
    let meta = std::fs::metadata(&path)
        .map_err(|_| format!("settings file {relative} does not exist inside the repository"))?;
    if !meta.is_file() {
        return Err(format!("settings {relative} is not a file"));
    }
    if meta.len() > MAX_SETTINGS_FILE_BYTES {
        return Err(format!(
            "settings file {relative} is larger than {MAX_SETTINGS_FILE_BYTES} bytes"
        ));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("settings file {relative} is not readable text: {e}"))?;
    let folder = path.parent().unwrap_or(repo_root);
    let folder = match lane {
        None => folder.to_path_buf(),
        Some(lane) => {
            let within = repo_root
                .canonicalize()
                .ok()
                .and_then(|root| folder.strip_prefix(root).ok())
                .ok_or_else(|| format!("settings file {relative} is not inside the repository"))?;
            lane.join(within)
        }
    };
    let settings = claude_child_settings(&text, &folder)
        .map_err(|why| format!("settings file {relative} {why}"))?
        .to_string();
    if settings.len() as u64 > MAX_SETTINGS_FILE_BYTES {
        return Err(format!(
            "settings file {relative} is larger than {MAX_SETTINGS_FILE_BYTES} bytes with the folders of its rules written out"
        ));
    }
    Ok(vec!["--settings".to_string(), settings])
}

/// The arguments of an agent child. `settings` is what [`settings_flags`] made
/// of the file `options` names.
fn build_agent_child_args(
    launcher: &str,
    prompt: Option<&str>,
    options: &AgentLaunchOptions,
    settings: Vec<String>,
    resolved_resume_id: Option<&str>,
    repo_root: &Path,
    found: &crate::workbench::claude_hook::HookInjection,
) -> Result<Option<Vec<String>>, String> {
    // The mode is validated against the shared table here, and `bypass` is not
    // in the list a spawn may pick from, so it stays unreachable: it would also
    // need an acknowledgement, and `apply_permission_mode` is never given one.
    let mode = match options.mode.as_deref() {
        None => "ask",
        Some(mode) if CHILD_PERMISSION_MODES.contains(&mode) => mode,
        Some(other) => {
            return Err(format!(
                "unsupported permission mode {other:?}; expected one of {} (bypass is never available over MCP)",
                CHILD_PERMISSION_MODES.join(", ")
            ))
        }
    };
    // `manvi` takes no permission-mode flag.
    let mode = if matches!(launcher, "claude" | "agy" | "codex" | "grok") {
        Some(mode)
    } else if options.mode.is_some() {
        return Err(format!("{launcher} does not take a permission mode"));
    } else {
        None
    };

    let defaults = crate::tool_config::agent_defaults();
    let model_choice = match options.model.as_deref() {
        Some(model) => {
            let mut choice = defaults.model_for(launcher).cloned().unwrap_or_default();
            choice.model = Some(model.to_owned());
            crate::workbench::terminal_command::validate_model_choice(launcher, &choice)?;
            Some(choice)
        }
        None => defaults.model_for(launcher).cloned(),
    };

    let mut leading = settings;
    if let Some(resume_id) = resolved_resume_id.map(str::trim).filter(|s| !s.is_empty()) {
        let resume_flags =
            crate::workbench::terminal_command::resume(launcher, resume_id, repo_root)?;
        leading.extend(resume_flags);
    }
    let prompt_args = match prompt.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => {
            leading.extend(crate::workbench::terminal_command::prompt_args(
                launcher, text,
            )?);
            Some(leading)
        }
        None => (!leading.is_empty()).then_some(leading),
    };
    let sources = defaults.claude_setting_sources_arg();
    let hook = crate::workbench::claude_hook::launch_from(launcher, found);
    let with_flags = crate::workbench::terminal_command::with_launch_flags(
        Some(launcher),
        &crate::workbench::terminal_command::LaunchOptions {
            notify: crate::tool_config::session_alerts().configure_agents,
            setting_sources: sources.as_deref(),
            model: model_choice.as_ref(),
            hook: hook.binary(),
        },
        prompt_args,
    )?;
    crate::workbench::terminal_command::apply_permission_mode(
        Some(launcher),
        mode,
        false,
        with_flags,
    )
}

/// Brings `session_id`'s screen up to what has been delivered (waiting at most
/// `budget` for the screen worker) and, for a detached host session, refreshes
/// it from the host's transcript. Every reader calls this before it looks.
fn settle_screen(state: &TerminalSessions, session_id: &str, budget: Duration) -> ScreenSync {
    let sync = state.orchestration.sync_screen(session_id, budget);
    // A refresh applies transcript bytes on top of the screen (or rebuilds it
    // and drops what is queued): done while bytes are still queued it would
    // apply some twice or lose them, so a lagging screen is left to its feed.
    #[cfg(unix)]
    {
        if sync.caught_up {
            refresh_detached_host_screen(state, session_id);
        }
    }
    sync
}

/// The last `printed` bytes a session printed, out of the saved output `raw`:
/// `None` when they are not its last `printed` bytes, or may not be.
///
/// The host counts what was printed and saves it with the secrets taken out, so
/// the two are the same length only where nothing was. A gap marker is in the
/// saved output, and what it stands for only in the count.
#[cfg(unix)]
fn as_printed<'a>(
    tail: &crate::terminal::TranscriptTail,
    raw: &'a [u8],
    printed: u64,
) -> Option<&'a [u8]> {
    let mask = crate::ledger::redact::REDACTED.as_bytes();
    if printed == 0 || tail.gap_markers > 0 || tail.unrecorded_bytes > 0 {
        return None;
    }
    // One cut in two by the start of the tail is before all of these bytes.
    let from = raw.len().checked_sub(usize::try_from(printed).ok()?)?;
    let masked = raw.windows(mask.len()).any(|bytes| bytes == mask);
    let whole = tail.total_bytes == raw.len() as u64;
    (!masked && (from >= mask.len() || whole)).then(|| &raw[from..])
}

#[cfg(unix)]
fn refresh_detached_host_screen(state: &TerminalSessions, child_session_id: &str) {
    let host = &state.host;
    let (dims, seen_bytes) = {
        let inner = state.orchestration.lock();
        let Some(rec) = inner.sessions.get(child_session_id) else {
            return;
        };
        if rec.parser.is_none() {
            return;
        }
        ((rec.rows, rec.cols), rec.observed_bytes)
    };
    let mut remote_tel_synced = false;
    if let Ok(Some(remote_tel)) = host.telemetry(child_session_id) {
        remote_tel_synced = true;
        let mut inner = state.orchestration.lock();
        if let Some(rec) = inner.sessions.get_mut(child_session_id) {
            if let Some(startup) = rec.startup.as_mut() {
                startup.note_report(remote_tel.prompt_key.as_deref());
            }
            let (lock, cvar) = &*rec.telemetry;
            let mut local_tel = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The host reads no dialogs off the screen (the app does, from the
            // output it mirrors), so what the app holds about one survives the sync.
            let mut merged = remote_tel;
            merged.agent_prompt = local_tel.agent_prompt.clone();
            merged.last_prompt_event_seq = local_tel.last_prompt_event_seq;
            merged.ended = local_tel.ended || merged.ended;
            merged.boot_ready = local_tel.boot_ready || merged.boot_ready;
            merged.last_output_ms = merged.last_output_ms.max(local_tel.last_output_ms);
            if local_tel.last_herdr_event_seq > merged.last_herdr_event_seq {
                merged.herdr_status = local_tel.herdr_status.clone();
                merged.last_herdr_event_seq = local_tel.last_herdr_event_seq;
                merged.event_seq = merged.event_seq.max(local_tel.event_seq);
            }
            if local_tel.event_seq > merged.event_seq || local_tel.bracketed_paste_mode {
                merged.bracketed_paste_mode =
                    local_tel.bracketed_paste_mode || merged.bracketed_paste_mode;
            }
            if merged != *local_tel {
                *local_tel = merged;
                cvar.notify_all();
            }
        }
    }
    if host.is_attached(child_session_id) && seen_bytes > 0 {
        let needs_refresh = state
            .orchestration
            .lock()
            .sessions
            .get(child_session_id)
            .is_some_and(|rec| rec.needs_transcript_refresh);
        if !needs_refresh {
            return;
        }
    }
    if let Ok(crate::terminal::TranscriptRead::Found(tail)) = host.transcript(
        child_session_id,
        crate::terminal::MAX_TRANSCRIPT_TAIL_BYTES,
        false,
        None,
    ) {
        show_saved_output(state, child_session_id, &tail, dims, remote_tel_synced);
    }
}

/// Brings the session's screen up to its saved output.
#[cfg(unix)]
fn show_saved_output(
    state: &TerminalSessions,
    child_session_id: &str,
    tail: &crate::terminal::TranscriptTail,
    dims: (u16, u16),
    remote_tel_synced: bool,
) {
    let stream_pos = if tail.total_bytes > 0 {
        tail.total_bytes
    } else {
        tail.retained
    };
    if let Some(rec) = state
        .orchestration
        .lock()
        .sessions
        .get_mut(child_session_id)
    {
        let seen = rec.observed_bytes;
        if stream_pos <= seen && (seen > 0 || tail.bytes == 0) && tail.live {
            rec.needs_transcript_refresh = false;
            return;
        }
    }
    if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&tail.data_b64) {
        let mut inner = state.orchestration.lock();
        if let Some(rec) = inner.sessions.get_mut(child_session_id) {
            rec.needs_transcript_refresh = false;
            let current_seen = rec.observed_bytes;
            if !raw.is_empty() && stream_pos >= current_seen {
                let delta = stream_pos - current_seen;
                let suffix = (current_seen > 0 && rec.parser.is_some())
                    .then(|| as_printed(tail, &raw, delta))
                    .flatten();
                if delta == 0 && current_seen > 0 {
                    // Nothing was printed that the screen does not show.
                } else if let Some(suffix) = suffix {
                    let cols = rec.cols;
                    if let Some(parser) = rec.parser.as_mut() {
                        parser.process(suffix);
                    }
                    if let Some(blocks) = rec.blocks.as_mut() {
                        blocks.feed(suffix, cols);
                    }
                    if !remote_tel_synced {
                        if let Some(scanner) = rec.host_scanner.as_mut() {
                            apply_scanner_telemetry(
                                scanner,
                                &rec.telemetry,
                                suffix,
                                rec.startup.as_mut(),
                            );
                        }
                    }
                } else {
                    // The screen is rebuilt whole from the transcript, which
                    // covers whatever was still queued for the old one.
                    state.orchestration.feed.reset(child_session_id);
                    let mut parser =
                        vt100::Parser::new(nz_u16(dims.0), nz_u16(dims.1), PARSER_SCROLLBACK_ROWS);
                    parser.process(&raw);
                    rec.parser = Some(parser);
                    let mut blocks = CommandBlockRecorder::default();
                    blocks.feed(&raw, dims.1);
                    rec.blocks = Some(blocks);
                    if !remote_tel_synced {
                        let mut scanner = host_scanner();
                        apply_scanner_telemetry(
                            &mut scanner,
                            &rec.telemetry,
                            &raw,
                            rec.startup.as_mut(),
                        );
                        rec.host_scanner = Some(scanner);
                    }
                }
                // What was printed, not what is saved of it.
                rec.observed_bytes = stream_pos;
            }
            if !tail.live {
                rec.ended = true;
            }
        }
    }
}

fn extract_parser_logical_lines(parser: &vt100::Parser) -> Vec<String> {
    let mut logical_lines: Vec<String> = Vec::new();
    let mut screen = parser.screen().clone();
    let (rows_nz, cols_nz) = screen.size();
    let viewport_rows = usize::from(rows_nz.get());
    let cols = cols_nz.get();
    let sb_len = screen.scrollback_len();
    let total_physical_rows = sb_len + viewport_rows;
    let mut next_global_row = 0usize;
    let mut pending = String::new();

    while next_global_row < total_physical_rows {
        let (offset, skip) = if next_global_row <= sb_len {
            (sb_len - next_global_row, 0usize)
        } else {
            (0usize, next_global_row - sb_len)
        };
        screen.set_scrollback(offset);
        let window_rows: Vec<(String, bool)> = screen
            .rows(0, cols)
            .enumerate()
            .map(|(r, text)| (text, screen.row_wrapped(r as u16)))
            .collect();
        let count = window_rows.len().saturating_sub(skip);
        if count == 0 {
            break;
        }
        for (text, wrapped) in window_rows.into_iter().skip(skip) {
            pending.push_str(&text);
            if !wrapped {
                logical_lines.push(std::mem::take(&mut pending));
            }
        }
        next_global_row += count;
    }
    if !pending.is_empty() {
        logical_lines.push(pending);
    }
    logical_lines
}

fn select_scrubbed_lines(
    scrubbed_lines: Vec<String>,
    max_lines: usize,
    offset_lines: usize,
    grep: Option<&str>,
) -> (String, usize, usize, bool) {
    let matched: Vec<String> = match grep {
        Some(pat) => scrubbed_lines
            .into_iter()
            .filter(|line| line.contains(pat))
            .collect(),
        None => scrubbed_lines,
    };
    let total_lines = matched.len();
    let cap = max_lines.clamp(1, MAX_READ_LINES);
    let offset = offset_lines.min(total_lines);
    let end = total_lines.saturating_sub(offset);
    let start = end.saturating_sub(cap);
    let mut truncated = start > 0;
    let mut text = matched[start..end].join("\n");
    if text.len() > MAX_READ_BYTES {
        truncated = true;
        let mut cut = text.len().saturating_sub(MAX_READ_BYTES);
        while cut < text.len() && !text.is_char_boundary(cut) {
            cut += 1;
        }
        text = text[cut..].to_string();
    }
    let lines_returned = if text.is_empty() {
        0
    } else {
        text.lines().count()
    };
    (text, lines_returned, total_lines, truncated)
}

fn render_redacted_screen_filtered(
    record: &OrchestratedRecord,
    max_lines: usize,
    offset_lines: usize,
    grep: Option<&str>,
) -> (String, usize, usize, bool) {
    let mut logical_lines = record
        .parser
        .as_ref()
        .map(extract_parser_logical_lines)
        .unwrap_or_default();

    while logical_lines
        .last()
        .is_some_and(|line| line.trim().is_empty())
    {
        logical_lines.pop();
    }
    // Redact before `grep` so secret substrings can never become a grep oracle.
    let scrubbed = scrub_screen_text(&logical_lines.join("\n"));
    let scrubbed_lines: Vec<String> = if scrubbed.is_empty() {
        Vec::new()
    } else {
        scrubbed.lines().map(str::to_owned).collect()
    };
    select_scrubbed_lines(scrubbed_lines, max_lines, offset_lines, grep)
}

fn render_redacted_screen(
    record: &OrchestratedRecord,
    max_lines: usize,
) -> (String, usize, usize, bool) {
    render_redacted_screen_filtered(record, max_lines, 0, None)
}

fn herdr_state_str(status: &Option<crate::alerts::scan::HerdrStatus>) -> Option<String> {
    status.as_ref().map(|h| h.state.as_str().to_owned())
}

/// The line `exec` types. The command travels encoded so the shell receives it
/// byte for byte.
fn encode_exec_wrapper(command: &str, exec_tag: &str, exit_after: bool) -> String {
    let mut encoded = String::with_capacity(command.len() + 16);
    for byte in command.bytes() {
        match byte {
            b' '..=b'~' if !matches!(byte, b'\\' | b'\'' | b'!' | b'^') => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("\\0{byte:03o}")),
        }
    }
    let body = format!("eval \"$({PRINTF} '%b' '{encoded}')\"");
    if exit_after {
        format!(
            "printf '\\033]133;C\\007'; {body}; __gp_ec=$?; printf '\\033]133;D;%d;%s\\007' \"$__gp_ec\" \"{exec_tag}\"; exit \"$__gp_ec\"\n"
        )
    } else {
        format!(
            "printf '\\033]133;C\\007'; {body}; __gp_ec=$?; printf '\\033]133;D;%d;%s\\007' \"$__gp_ec\" \"{exec_tag}\"\n"
        )
    }
}

struct SpawnParams {
    agent: Option<AgentLaunchOptions>,
    launcher: Option<String>,
    cwd: Option<String>,
    command: Option<String>,
    prompt: Option<String>,
    title: Option<String>,
    split: Option<bool>,
    rows: Option<u16>,
    cols: Option<u16>,
    name: Option<String>,
    labels: Option<BTreeMap<String, String>>,
    outlive_parent: Option<bool>,
    isolate_worktree: Option<bool>,
    worktree_branch: Option<String>,
    pool_id: Option<String>,
}

struct SpawnResult {
    canonical_repo: String,
    child_session_id: String,
    launcher: String,
    cwd: String,
    split: bool,
    gate_checked: bool,
    gate_notice: Option<String>,
    name: Option<String>,
    labels: BTreeMap<String, String>,
    outlive_parent: bool,
    pool_id: Option<String>,
    pool_token: Option<String>,
    ledger_row_id: Option<String>,
    provider_session_id: Option<String>,
    load_warning: Option<String>,
    shared_cwd_warning: Option<String>,
    /// The event sequence from before the first command, 0 without one.
    baseline_seq: u64,
    /// Whether a shell's first command was typed; none without one.
    command_sent: Option<bool>,
    command_error: Option<String>,
    /// Whether what is in front of the new shell can be told, so that typing
    /// into it waits for its first prompt.
    waits_for_prompt: bool,
}

/// How a command is typed into a shell.
#[derive(Clone, Copy)]
enum Typing {
    /// One that has been running: refused unless it waits at its line.
    Running,
    /// One that was just started: asked again until this time.
    New { prompt_by: Instant },
    /// A new one nobody can look into, such as a contained one: at once.
    Blind,
}

/// How many split children's grids a session keeps at once (`set_split_child_grids`).
const MAX_SPLIT_CHILD_HINTS: usize = 4;

/// How long an announced split child waits for the view to report it laid out
/// before the next report stops counting it (the event is in flight for
/// milliseconds). A child still spawning is counted for as long as it takes.
const SPLIT_GRID_UNSEEN_TTL: Duration = Duration::from_secs(5);

/// How many split children a session counts as not laid out at once; the
/// oldest are forgotten past it.
pub(crate) const MAX_SPLIT_GRID_UNSEEN: usize = 64;

/// A split child the latest report does not count (`SessionRecord::split_grid_unseen`).
struct SplitGridUnseen {
    seq: u64,
    /// When the view was told of the child; `None` while it is still spawning.
    announced_at: Option<Instant>,
}

impl OrchestratedRecord {
    /// Stops counting the children whose event the view has had `SPLIT_GRID_UNSEEN_TTL`
    /// to report. Only a report does this, never a take: without a report the
    /// list is the old one, and the child's pane is still the one it took.
    fn expire_split_grid_unseen(&mut self) {
        self.split_grid_unseen.retain(|unseen| {
            unseen
                .announced_at
                .is_none_or(|at| at.elapsed() < SPLIT_GRID_UNSEEN_TTL)
        });
    }

    /// Forgets the oldest children past `MAX_SPLIT_GRID_UNSEEN`.
    fn bound_split_grid_unseen(&mut self) {
        let excess = self
            .split_grid_unseen
            .len()
            .saturating_sub(MAX_SPLIT_GRID_UNSEEN);
        self.split_grid_unseen.drain(..excess);
    }
}

#[cfg(test)]
thread_local! {
    /// Makes `spawn_child_internal` fail at the last point before it announces
    /// the child, where writing the first command can fail for real.
    pub(crate) static FAIL_BEFORE_ANNOUNCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A place in the view's layout for a split child that is not yet in the view,
/// and the grid the report named for it, if it had one. The place is given up
/// when the claim is dropped unspent (a spawn that failed, or a failure after
/// it that left the child unannounced), so the view's layout and the count
/// stay in step; `spend` is called once the view is told of the child.
struct SplitGridClaim<'a> {
    state: &'a TerminalSessions,
    session_id: String,
    grid: Option<(u16, u16)>,
    seq: u64,
    spent: bool,
}

impl SplitGridClaim<'_> {
    fn spend(&mut self) {
        self.spent = true;
        self.state
            .orchestration
            .announce_split_child(&self.session_id, self.seq);
    }
}

impl Drop for SplitGridClaim<'_> {
    fn drop(&mut self) {
        if !self.spent {
            self.state
                .orchestration
                .forget_split_child(&self.session_id, self.seq);
        }
    }
}

/// The grid an orchestrated child is spawned at, and the report entry it took.
/// A caller's explicit size wins. A child that will be split beside its calling
/// session starts at the grid of the latest report's entry after the split
/// children that report does not yet count (so the next split child starts at
/// the next pane's grid, and one past the reported list starts at its
/// parent's, not at a pane that is already taken); every other child starts at the size its calling session's
/// pane has now, the same panel at the same size. Every split child gets a
/// claim, with an entry or not: it takes a pane in the view either way. The
/// claim gives its place up unless spent (see `SplitGridClaim`).
/// Spawning at a fixed default and letting the adopting view resize it sent the
/// child a `SIGWINCH` and a full repaint of its screen on every adoption.
fn child_spawn_grid<'a>(
    state: &'a TerminalSessions,
    caller: &CallerIdentity,
    split: bool,
    rows: Option<u16>,
    cols: Option<u16>,
) -> ((u16, u16), Option<SplitGridClaim<'a>>) {
    let (parent, taken) = match caller {
        CallerIdentity::Session { id, .. } => {
            let taken = if split {
                state
                    .orchestration
                    .take_split_child_slot(id)
                    .map(|(seq, grid)| SplitGridClaim {
                        state,
                        session_id: id.clone(),
                        grid,
                        seq,
                        spent: false,
                    })
            } else {
                None
            };
            let parent = state
                .orchestration
                .lock()
                .sessions
                .get(id)
                .map(|rec| (rec.rows, rec.cols));
            (parent, taken)
        }
        CallerIdentity::External(_) => (None, None),
    };
    let from = taken.as_ref().and_then(|claim| claim.grid).or(parent);
    (
        (
            rows.or(from.map(|(r, _)| r)).unwrap_or(DEFAULT_CHILD_ROWS),
            cols.or(from.map(|(_, c)| c)).unwrap_or(DEFAULT_CHILD_COLS),
        ),
        taken,
    )
}

fn acquire_agent_launch_permit(
    launcher: &str,
    governor: &crate::workbench::rate_governor::RateGovernor,
    timeout: Duration,
) -> Result<Option<crate::workbench::rate_governor::RatePermit>, String> {
    if launcher == "shell" {
        return Ok(None);
    }
    governor
        .acquire_within(launcher, timeout)
        .map(Some)
        .map_err(|wait| format!("swarm rate governor throttled {launcher} spawn: {wait}"))
}

#[cfg_attr(not(test), allow(dead_code))]
fn record_agent_output_rate_limit(
    launcher: &str,
    text: &str,
    governor: &crate::workbench::rate_governor::RateGovernor,
) -> Option<Duration> {
    if launcher == "shell" {
        return None;
    }
    let hint = crate::workbench::rate_governor::RateGovernor::detect_rate_limit_signal(text)?;
    Some(governor.record_rate_limit(launcher, (!hint.is_zero()).then_some(hint)))
}

fn spawn_child_internal(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    caller: &CallerIdentity,
    trusted_repo: &crate::repository_trust::TrustedRepoRoot,
    repo_buf: &Path,
    canonical_repo: &str,
    params: SpawnParams,
) -> Result<SpawnResult, String> {
    {
        let inner = state.orchestration.lock();
        // A child whose standalone owner process is gone is orphaned, not
        // active: it stays open for the user to close, but it must not keep
        // the next orchestrator out. One probe per distinct owner.
        let mut dead_owners: HashMap<String, bool> = HashMap::new();
        let mut counts_toward_caps = |rec: &OrchestratedRecord| {
            !rec.ended
                && rec.parent_session_id.as_deref().is_some_and(|owner| {
                    let dead = match dead_owners.get(owner) {
                        Some(known) => *known,
                        None => {
                            let probed = owner_is_dead(owner);
                            dead_owners.insert(owner.to_owned(), probed);
                            probed
                        }
                    };
                    !dead
                })
        };
        let nesting_depth = {
            let mut depth = 0usize;
            let mut cursor = Some(caller.parent_key().to_owned());
            let mut seen = std::collections::HashSet::new();
            while let Some(key) = cursor {
                if !seen.insert(key.clone()) || depth >= MAX_ORCHESTRATE_DEPTH {
                    break;
                }
                if let Some(parent) = inner
                    .sessions
                    .get(&key)
                    .and_then(|rec| rec.parent_session_id.clone())
                {
                    depth += 1;
                    cursor = Some(parent);
                } else {
                    break;
                }
            }
            depth
        };
        if nesting_depth >= MAX_ORCHESTRATE_DEPTH {
            return Err(format!(
                "child terminal nesting depth limit ({MAX_ORCHESTRATE_DEPTH}) reached; cannot spawn nested grandchild sessions"
            ));
        }
        let active_total_children = inner
            .sessions
            .values()
            .filter(|rec| rec.parent_session_id.is_some() && counts_toward_caps(rec))
            .count();
        if active_total_children >= MAX_TOTAL_ORCHESTRATED_CHILDREN {
            return Err(format!(
                "orchestrated terminal children already reached global limit ({active_total_children}/{MAX_TOTAL_ORCHESTRATED_CHILDREN}); close an existing child before spawning another"
            ));
        }
        let active_children = inner
            .sessions
            .values()
            .filter(|rec| {
                rec.parent_session_id.as_deref() == Some(caller.parent_key())
                    && counts_toward_caps(rec)
            })
            .count();
        if active_children >= MAX_CHILDREN_PER_PARENT {
            return Err(format!(
                "parent terminal session already has {active_children} active child sessions (limit {MAX_CHILDREN_PER_PARENT}); wait for or close an existing child before spawning another"
            ));
        }
        if caller.is_external() {
            let active_external = inner
                .sessions
                .values()
                .filter(|rec| {
                    rec.parent_session_id
                        .as_deref()
                        .is_some_and(is_valid_external_caller_id)
                        && counts_toward_caps(rec)
                })
                .count();
            if active_external >= MAX_EXTERNAL_ORCHESTRATED_CHILDREN {
                return Err(format!(
                    "external terminal orchestrators already have {active_external} active child sessions (limit {MAX_EXTERNAL_ORCHESTRATED_CHILDREN}); close an existing child before spawning another"
                ));
            }
        }
    }

    let launcher = params
        .launcher
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("shell")
        .to_owned();
    if !ALLOWED_CHILD_LAUNCHERS.contains(&launcher.as_str()) {
        return Err(format!("unsupported child launcher '{launcher}'"));
    }

    let clean_name = params
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref name) = clean_name {
        let inner = state.orchestration.lock();
        let conflict = inner.sessions.values().any(|rec| {
            !rec.ended
                && rec.parent_session_id.as_deref() == Some(caller.parent_key())
                && rec.name.as_deref() == Some(name.as_str())
        });
        if conflict {
            return Err(format!(
                "child terminal name '{name}' is already in use by an active child"
            ));
        }
    }

    // Posture checks run before anything that records or creates state for the
    // child (the pool hash, a lane worktree and its branch), so a refused spawn
    // leaves the host as it found it.
    let effective_policy = crate::isolation::effective::effective_isolation_policy()?;
    let parent_posture = caller.isolation_posture(effective_policy.posture);
    enforce_child_spawn_posture(parent_posture, effective_policy.posture)?;
    let want_isolate = params.isolate_worktree.unwrap_or(false) || params.worktree_branch.is_some();
    if want_isolate {
        // A lane worktree is a host Git mutation outside any sandbox.
        authorize_host_mutation(parent_posture, "create_worktree")?;
    }

    let labels = params.labels.unwrap_or_default();
    let outlive_parent = params.outlive_parent.unwrap_or(false);
    let clean_pool_id = params
        .pool_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let settings_file = params
        .agent
        .as_ref()
        .and_then(|agent| agent.settings.as_deref());
    let (base_wt_buf, lane_settings) = if want_isolate {
        let branch = match params
            .worktree_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(b) => b.to_owned(),
            None => {
                let prefix = clean_name.as_deref().unwrap_or(launcher.as_str());
                let suffix: String = mint_session_token()
                    .unwrap_or_else(|_| format!("{:x}", clock_ms()))
                    .trim_start_matches(SESSION_TOKEN_PREFIX)
                    .chars()
                    .take(6)
                    .collect();
                format!("agent/{prefix}-{suffix}")
            }
        };
        let wt_path = crate::engine::worktree::resolve_worktree_path_for_branch_with_layout(
            canonical_repo,
            &branch,
            crate::engine::worktree::WorktreeLayout::Lane,
        )
        .map_err(|e| e.into_message())?;
        // Read in `repo_path`, where the caller has it, and before the lane is
        // made: what is wrong with it must not leave a worktree and a branch.
        let settings = settings_file
            .map(|file| {
                let lane = crate::isolation::os_sandbox::canonicalize_for_sandbox(&wt_path);
                settings_flags(&launcher, file, repo_buf, Some(&lane))
            })
            .transpose()?;
        if !wt_path.exists() {
            let wt_str = wt_path.to_string_lossy().into_owned();
            crate::engine::worktree::add_worktree(
                canonical_repo,
                &wt_str,
                Some(&branch),
                None,
                false,
            )
            .map_err(|e| e.into_message())?;
        }
        (std::fs::canonicalize(&wt_path).unwrap_or(wt_path), settings)
    } else {
        (repo_buf.to_path_buf(), None)
    };

    let requested_cwd = params
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (target_wt_root, start_dir, resolved_cwd) = match requested_cwd {
        Some(sub) => resolve_repo_family_cwd(&base_wt_buf, sub)?,
        None => (base_wt_buf.clone(), None, base_wt_buf),
    };
    if !resolved_cwd.is_dir() {
        return Err("requested child cwd is not an existing directory inside repo_path".into());
    }
    let resolved_cwd_str = resolved_cwd.to_string_lossy().into_owned();
    let spawn_repo_str = target_wt_root.to_string_lossy().into_owned();

    let shared_cwd_warning = if !want_isolate && launcher != "shell" {
        let inner = state.orchestration.lock();
        let peers: Vec<&str> = inner
            .sessions
            .iter()
            .filter(|(_, rec)| !rec.ended && rec.cwd == resolved_cwd_str && rec.launcher != "shell")
            .map(|(sid, _)| sid.as_str())
            .collect();
        (!peers.is_empty()).then(|| {
            format!(
                "another active session ({}) shares cwd {}; pass isolate_worktree: true to isolate edits",
                peers.join(", "),
                resolved_cwd_str
            )
        })
    } else {
        None
    };

    let agent_mode = params.agent.as_ref().and_then(|a| a.mode.clone());
    let mut resumes = None;
    // Looked for once per start: a program slow to answer is waited for once.
    let mut found_hook = crate::workbench::claude_hook::HookInjection::NotApplicable;
    let (program, args, initial_shell_cmd, gate_checked, gate_notice) = if launcher == "shell" {
        if params.prompt.is_some() {
            return Err("prompt applies only to agent launchers; pass command for shell".into());
        }
        if params.agent.is_some() {
            return Err(
                "model and mode apply only to an agent launcher, and settings only to claude; use launcher claude, agy, codex or grok instead of shell"
                    .into(),
            );
        }
        if let Some(cmd) = params.command {
            validate_child_input_bytes(&cmd)?;
            refuse_shell_text(&cmd, false)?;
            let (checked, notice) = match gate_lines(&resolved_cwd_str, &cmd) {
                Ok(gated) => gated,
                Err(why) => {
                    ChildCommand {
                        repository: spawn_repo_str,
                        child_session_id: None,
                        parent_session_id: caller.parent_key().to_owned(),
                        operation: "spawn",
                        command: cmd,
                        gate_checked: true,
                        gate_notice: None,
                    }
                    .record(ChildCommandEnd::Blocked(why.clone()));
                    return Err(why);
                }
            };
            (None, None, Some(cmd), checked, notice)
        } else {
            (None, None, None, false, None)
        }
    } else {
        if params.command.is_some() {
            return Err(
                "command applies only to shell launcher; pass prompt for agent launchers".into(),
            );
        }
        let agent_opts = params.agent.clone().unwrap_or_default();
        let resolved_resume_id = if let Some(cid) = agent_opts.resume_conversation_id.as_deref() {
            Some(cid.trim().to_owned())
        } else if let Some(row_id) = agent_opts.resume_row_id.as_deref() {
            let reopen = state.session_ledger.check_reopen(row_id.trim())?;
            if !same_repo_family(&reopen.offer.repo_path, canonical_repo) {
                return Err("resume_row_id belongs to another repository".into());
            }
            if reopen.offer.launcher != launcher {
                return Err(format!(
                    "resume_row_id launcher '{}' does not match '{launcher}'",
                    reopen.offer.launcher
                ));
            }
            Some(reopen.offer.native_id.ok_or_else(|| {
                format!("session ledger row '{row_id}' has no bound conversation_id")
            })?)
        } else {
            None
        };
        resumes = resolved_resume_id
            .clone()
            .map(|conversation| session_ledger::Resumes {
                conversation,
                row_id: agent_opts
                    .resume_row_id
                    .as_deref()
                    .map(|id| id.trim().to_owned()),
                acknowledged: false,
            });
        found_hook = crate::workbench::claude_hook::for_collision_guard(&launcher);
        let settings = match (lane_settings, settings_file) {
            (Some(checked), _) => checked,
            (None, Some(file)) => settings_flags(&launcher, file, &target_wt_root, None)?,
            (None, None) => Vec::new(),
        };
        let agent_args = build_agent_child_args(
            &launcher,
            params.prompt.as_deref(),
            &agent_opts,
            settings,
            resolved_resume_id.as_deref(),
            &target_wt_root,
            &found_hook,
        )?;
        (Some(launcher.clone()), agent_args, None, false, None)
    };

    let resolved_agent_mode = agent_mode.or_else(|| {
        matches!(launcher.as_str(), "claude" | "agy" | "codex" | "grok").then(|| "ask".to_owned())
    });
    let (args, child_isolation) =
        if effective_policy.posture != crate::isolation::policy::IsolationPosture::Native {
            crate::workbench::terminal_command::apply_isolation_posture(
                program.as_deref(),
                resolved_agent_mode.as_deref(),
                &resolved_cwd,
                &effective_policy,
                args,
            )?
        } else {
            (args, None)
        };
    if child_isolation
        .as_ref()
        .is_none_or(|spec| spec.owner == crate::isolation::policy::SandboxOwner::None)
    {
        authorize_host_mutation(parent_posture, "spawn_unsandboxed_child")?;
    }

    // After every check above: a token minted for a refused spawn would reach
    // nobody and keep its pool shut.
    let (pool_token_hash, minted_pool_token) = if let Some(ref pid) = clean_pool_id {
        let mut inner = state.orchestration.lock();
        let key = (canonical_repo.to_owned(), pid.clone());
        if let Some(existing_hash) = inner.pool_hashes.get(&key) {
            (Some(*existing_hash), None)
        } else {
            let raw = mint_session_token()?;
            let digest = hash_token(&raw)?;
            inner.pool_hashes.insert(key, digest);
            (Some(digest), Some(raw))
        }
    } else {
        (None, None)
    };

    let clean_title = params
        .title
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    let want_split = params.split.unwrap_or(true);
    let ((pty_rows, pty_cols), mut taken_grid) =
        child_spawn_grid(state, caller, want_split, params.rows, params.cols);
    let events = ui.session_events(state);

    let rate_permit = acquire_agent_launch_permit(
        &launcher,
        crate::workbench::rate_governor::RateGovernor::shared(),
        Duration::from_millis(500),
    )?;

    // Nobody can tell what is in front of a contained shell or of one that is
    // not a POSIX shell, so their first command is typed at once.
    let waits_for_prompt = child_isolation.is_none() && child_shell_is_posix();
    #[cfg(test)]
    let waits_for_prompt = waits_for_prompt && !AS_CONTAINED.with(std::cell::Cell::get);
    // A contained shell is started without the integration.
    let prompt_key = if launcher == "shell"
        && child_isolation.is_none()
        && crate::terminal::shell_integration::reports_its_prompt(&crate::terminal::default_shell())
    {
        let token = mint_session_token()?;
        Some(token[SESSION_TOKEN_PREFIX.len()..SESSION_TOKEN_PREFIX.len() + 32].to_owned())
    } else {
        None
    };

    let child_env = if launcher != "shell" {
        let target_trusted = if target_wt_root == trusted_repo.path() {
            trusted_repo.clone()
        } else {
            crate::repository_trust::TrustedRepoRoot::require(&target_wt_root)
                .map_err(|e| e.into_message())?
        };
        let collision_env = crate::workbench::terminal_command::apply_provider_collision_gate(
            &launcher,
            &target_trusted,
            found_hook.binary(),
        );
        crate::workbench::terminal_command::merge_env_overrides(None, collision_env)
    } else {
        let mut shell_env = vec![(
            crate::terminal::shell_integration::AGENT_SHELL_ENV.to_owned(),
            "1".to_owned(),
        )];
        if let Some(key) = &prompt_key {
            shell_env.push((
                crate::terminal::shell_integration::PROMPT_KEY_ENV.to_owned(),
                key.clone(),
            ));
        }
        #[cfg(all(test, unix))]
        if let Some((shell, home)) = crate::terminal::START_UP_AS.with_borrow(Clone::clone) {
            shell_env.push(("HOME".to_owned(), home));
            shell_env.push(("SHELL".to_owned(), shell));
        }
        crate::workbench::terminal_command::merge_env_overrides(None, shell_env)
    };

    let spawned = spawn_at_with_isolation(
        state,
        Place::Repo {
            repo_path: spawn_repo_str.clone(),
            start_dir,
        },
        pty_rows,
        pty_cols,
        program,
        args,
        child_env,
        discard_sink(),
        events,
        None,
        Some(ChildSpawnMeta {
            parent_session_id: caller.parent_key().to_owned(),
            launcher: launcher.clone(),
            title: clean_title.clone(),
            name: clean_name.clone(),
            labels: labels.clone(),
            outlive_parent,
            pool_id: clean_pool_id.clone(),
            pool_token_hash,
        }),
        session_ledger::SpawnHints {
            resumes,
            launch_mode: resolved_agent_mode.clone(),
            ..Default::default()
        },
        child_isolation,
    )
    .map_err(|e| e.into_message())?;

    if launcher == "shell" {
        let mut inner = state.orchestration.lock();
        if let Some(record) = inner.sessions.get_mut(&spawned.id) {
            // A shell an older terminal host started reports nothing and is
            // typed into as it was before shells did.
            if record.host_reports_prompts {
                let mut startup = Startup {
                    since: Instant::now(),
                    prompt_key,
                    reported: false,
                    waited: false,
                };
                if let Ok(tel) = record.telemetry.0.lock() {
                    startup.note_report(tel.prompt_key.as_deref());
                }
                record.startup = Some(startup);
            }
        }
    }

    if let Some(permit) = rate_permit {
        let mut inner = state.orchestration.lock();
        if let Some(record) = inner.sessions.get_mut(&spawned.id) {
            if !record.ended {
                record.rate_permit = Some(permit);
            }
        }
    }

    // Immediately detach the discard sink so an adopting frontend tab can
    // attach cleanly without hitting "already shown in a tab".
    let _ = detach_session(state, &spawned.id);

    #[cfg(test)]
    if FAIL_BEFORE_ANNOUNCE.with(std::cell::Cell::get) {
        return Err("test: failure after the child started, before it is announced".into());
    }
    // The view lays the child out from this event, and only from it.
    let split_grid_seq = taken_grid.as_mut().map(|claim| {
        claim.spend();
        claim.seq
    });
    ui.child_spawned(TerminalChildSpawnedPayload {
        id: spawned.id.clone(),
        parent_session_id: caller.parent_key().to_owned(),
        repo_path: canonical_repo.to_owned(),
        cwd: spawned.cwd.clone(),
        shell: spawned.shell.clone(),
        launcher: launcher.clone(),
        title: clean_title,
        name: clean_name.clone(),
        labels: labels.clone(),
        split: want_split,
        split_grid_seq,
    });

    // After the event, so the person has the tab in which its start-up files
    // may be asking something.
    let (baseline_seq, command_sent, command_error) = match initial_shell_cmd {
        None => (0, None, None),
        Some(cmd) => {
            let (seq, typed) = type_first_command(
                state,
                caller.parent_key(),
                &spawned.id,
                canonical_repo,
                cmd.clone(),
                waits_for_prompt,
            );
            ChildCommand {
                repository: spawn_repo_str,
                child_session_id: Some(spawned.id.clone()),
                parent_session_id: caller.parent_key().to_owned(),
                operation: "spawn",
                command: cmd,
                gate_checked,
                gate_notice: gate_notice.clone(),
            }
            .record(match &typed {
                Ok(()) => ChildCommandEnd::Written,
                Err(why) => ChildCommandEnd::NotWritten(why.clone()),
            });
            (seq, Some(typed.is_ok()), typed.err())
        }
    };

    let ledger_row_id = state.session_ledger.row_id_for_terminal(&spawned.id);
    let provider_session_id = state
        .orchestration
        .lock()
        .sessions
        .get(&spawned.id)
        .and_then(|rec| rec.provider_session_id.clone());
    let load_warning = crate::engine::process::load_warning();

    Ok(SpawnResult {
        canonical_repo: canonical_repo.to_owned(),
        child_session_id: spawned.id,
        launcher,
        cwd: spawned.cwd,
        split: want_split,
        gate_checked,
        gate_notice,
        name: clean_name,
        labels,
        outlive_parent,
        pool_id: clean_pool_id,
        pool_token: minted_pool_token,
        ledger_row_id,
        provider_session_id,
        load_warning,
        shared_cwd_warning,
        baseline_seq,
        command_sent,
        command_error,
        waits_for_prompt,
    })
}

/// Types a new shell's first command and says whether it went in, with the event
/// sequence from before it. It never closes the shell: the caller has its id.
fn type_first_command(
    state: &TerminalSessions,
    parent_key: &str,
    session_id: &str,
    canonical_repo: &str,
    mut line: String,
    waits_for_prompt: bool,
) -> (u64, Result<(), String>) {
    if !line.ends_with('\n') {
        line.push('\n');
    }
    if !waits_for_prompt {
        let written = write_input_with_origin(
            state,
            session_id,
            enter_endings(line, cfg!(windows)).as_bytes(),
            InputOrigin::Orchestrator,
        );
        return (0, written);
    }
    let prompt_by = Instant::now() + NEW_SHELL_WAIT;
    await_new_shell(state, parent_key, session_id, canonical_repo, prompt_by);
    // What the start-up files did is not the command's.
    let seq = mark_baseline(state, session_id).unwrap_or(0);
    let typed = type_command(
        state,
        parent_key,
        session_id,
        canonical_repo,
        &line,
        Typing::New { prompt_by },
    );
    let answer = match typed {
        Ok(None) => Ok(()),
        Ok(Some(why)) => {
            let open = state
                .orchestration
                .lock()
                .sessions
                .get(session_id)
                .is_some_and(|rec| {
                    let tel = rec
                        .telemetry
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    !rec.ended && !tel.ended
                });
            Err(if open {
                format!("{why}. The command was not typed, and the shell was left open: once it is at its prompt, exec with its child_session_id")
            } else {
                format!("{why}. The command was not typed: the shell ended before its first prompt")
            })
        }
        Err(why) => Err(format!("{why}. The command may not have run")),
    };
    (seq, answer)
}

/// Waits until a new shell may be given its command, until it is refused for
/// good or until `prompt_by`. It decides nothing: [`type_command`] does.
fn await_new_shell(
    state: &TerminalSessions,
    parent_key: &str,
    session_id: &str,
    canonical_repo: &str,
    prompt_by: Instant,
) {
    loop {
        let _ = settle_screen(state, session_id, Duration::ZERO);
        match refuse_new_shell(state, parent_key, session_id, canonical_repo) {
            Err(why) if may_come_to_its_prompt(&why) && Instant::now() < prompt_by => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => return,
        }
    }
}

/// Types `wire` into a shell once it is seen waiting for it. `Ok(Some(why))`:
/// refused before anything was typed.
fn type_command(
    state: &TerminalSessions,
    parent_key: &str,
    session_id: &str,
    canonical_repo: &str,
    wire: &str,
    typing: Typing,
) -> Result<Option<String>, String> {
    let run_write = || {
        let wire = wire.to_owned();
        let state_cloned = state.clone();
        let write_to = session_id.to_owned();
        let parent_key = parent_key.to_owned();
        let repo = canonical_repo.to_owned();
        move || -> Result<Option<String>, String> {
            let mut refused = None;
            let written = write_checked(
                enter_endings(wire, cfg!(windows)).as_bytes(),
                None,
                || {
                    if matches!(typing, Typing::Blind) {
                        return Ok(());
                    }
                    let _ = settle_screen(&state_cloned, &write_to, SCREEN_SYNC_BUDGET);
                    // Its start-up files may be asking the person something,
                    // and the command would answer it.
                    let judged = if matches!(typing, Typing::New { .. }) {
                        refuse_new_shell(&state_cloned, &parent_key, &write_to, &repo)
                    } else {
                        refuse_typing(&state_cloned, &parent_key, &write_to, &repo, false)
                    };
                    refused = judged.as_ref().err().cloned();
                    judged
                },
                |bytes| {
                    write_input_with_origin(
                        &state_cloned,
                        &write_to,
                        bytes,
                        InputOrigin::Orchestrator,
                    )
                },
                || {},
            );
            match (written, refused) {
                (Err(_), Some(why)) => Ok(Some(why)),
                (written, _) => written.map(|()| None).map_err(|(why, _)| why),
            }
        }
    };
    loop {
        let written = match state.input_lane(session_id) {
            Ok(lane) => lane.run_blocking("terminal_orchestrate_exec", run_write()),
            Err(_) => run_write()(),
        };
        match &written {
            // Nothing was typed, so asking again types it once.
            Ok(Some(why))
                if may_come_to_its_prompt(why)
                    && matches!(typing, Typing::New { prompt_by } if Instant::now() < prompt_by) =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => return written,
        }
    }
}

/// Makes what the child has done so far old news to the next wait.
fn mark_baseline(state: &TerminalSessions, session_id: &str) -> Result<u64, String> {
    let mut inner = state.orchestration.lock();
    let rec = inner
        .sessions
        .get_mut(session_id)
        .ok_or_else(|| LINEAGE_REFUSAL.to_string())?;
    let seq = rec
        .telemetry
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .event_seq;
    rec.baseline_event_seq = seq;
    Ok(seq)
}

#[derive(Debug)]
struct WaitOutcome {
    matched: bool,
    timed_out: bool,
    matched_reason: &'static str,
    event_seq: u64,
    ended: bool,
    exit_code: Option<i32>,
    command_running: bool,
    last_exit_code: Option<i32>,
    herdr_status: Option<String>,
    dev_server_url: Option<String>,
    boot_ready: bool,
    /// The dialog the child is blocked on, when one is open.
    agent_prompt: Option<crate::terminal::AgentPrompt>,
}

fn check_read_cancelled() -> Result<(), String> {
    if crate::engine::process::read_cancel::current().is_some_and(|flag| flag.is_cancelled()) {
        return Err(crate::engine::process::read_cancel::CANCELLED_MESSAGE.into());
    }
    Ok(())
}

/// One evaluation of a child wait: the outcome if it resolved, the telemetry
/// it read, whether the child ended, its exit code, and a herdr detail.
type ChildWaitStep = (
    Option<WaitOutcome>,
    crate::terminal::SessionTelemetry,
    bool,
    Option<i32>,
    Option<String>,
);

#[allow(clippy::too_many_arguments)]
fn eval_child_wait_once(
    state: &TerminalSessions,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
    pattern: Option<&str>,
    wait_idle: bool,
    wait_ready: bool,
    quiesce_ms: u64,
    effective_since: u64,
    required_exec_tag: Option<&str>,
    allow_repo_shells: bool,
    behind: bool,
    last_port_probe: &mut Option<Instant>,
) -> Result<ChildWaitStep, String> {
    if required_exec_tag.is_none()
        && wait_idle
        && last_port_probe.is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
    {
        *last_port_probe = Some(Instant::now());
        let needs_port = {
            let inner = state.orchestration.lock();
            inner.sessions.get(child_session_id).is_some_and(|rec| {
                !rec.ended
                    && rec
                        .telemetry
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .dev_server_url
                        .is_none()
            })
        };
        if needs_port {
            if let Ok(ports) = crate::terminal::session_listening_ports(state, child_session_id) {
                if let Some(&port) = ports.first() {
                    let inner = state.orchestration.lock();
                    if let Some(rec) = inner.sessions.get(child_session_id) {
                        let mut guard = rec
                            .telemetry
                            .0
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if guard.dev_server_url.is_none() {
                            guard.dev_server_url = Some(format!("http://localhost:{port}"));
                            guard.event_seq = guard.event_seq.saturating_add(1);
                            guard.last_dev_event_seq = guard.event_seq;
                        }
                    }
                }
            }
        }
    }

    let mut inner = state.orchestration.lock();
    let (rec, owned) = authorize_readable_session(
        &inner,
        caller_key,
        child_session_id,
        canonical_repo,
        allow_repo_shells,
    )?;
    let tel = rec
        .telemetry
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let ended = rec.ended || tel.ended;
    let exit_code = rec.exit_code.or(tel.last_exit_code);
    let herdr = herdr_state_str(&tel.herdr_status);

    let exit_known = ended && !behind;
    let now_ms = clock_ms();
    let mut matched_reason = if let Some(tag) = required_exec_tag {
        if let Some(pat) = pattern {
            let (screen, _, _, _) = render_redacted_screen(rec, MAX_READ_LINES);
            if screen.contains(pat) {
                Some("pattern")
            } else if rec.blocks.as_ref().is_some_and(|b| b.has_tag(tag)) {
                Some("command_finished")
            } else if exit_known {
                Some("ended")
            } else {
                None
            }
        } else if rec.blocks.as_ref().is_some_and(|b| b.has_tag(tag)) {
            Some("command_finished")
        } else if exit_known {
            Some("ended")
        } else {
            None
        }
    } else if let Some(pat) = pattern {
        let (screen, _, _, _) = render_redacted_screen(rec, MAX_READ_LINES);
        if screen.contains(pat) {
            Some("pattern")
        } else if exit_known {
            Some("ended")
        } else {
            None
        }
    } else if exit_known {
        Some("ended")
    } else if wait_ready {
        let quiesced = if tel.last_output_ms > 0 {
            now_ms.saturating_sub(tel.last_output_ms) >= quiesce_ms
        } else {
            quiesce_ms == 0
        };
        let ready = (tel.boot_ready && quiesced)
            || (rec.observed_bytes > 0
                && tel.last_output_ms > 0
                && now_ms.saturating_sub(tel.last_output_ms) >= quiesce_ms);
        if ready {
            Some("ready")
        } else {
            None
        }
    } else if tel.last_herdr_event_seq > effective_since
        && matches!(
            herdr.as_deref(),
            Some("done" | "idle" | "blocked" | "error")
        )
    {
        Some("herdr_status")
    } else if wait_idle && tel.last_command_event_seq > effective_since && !tel.command_running {
        Some("command_finished")
    } else if wait_idle && tel.last_dev_event_seq > effective_since && tel.dev_server_url.is_some()
    {
        Some("dev_server_ready")
    } else {
        None
    };

    if tel.agent_prompt.is_some() && matched_reason != Some("ended") {
        matched_reason = Some("needs_input");
    }

    if let Some(reason) = matched_reason {
        if owned {
            if let Some(rec_mut) = inner.sessions.get_mut(child_session_id) {
                rec_mut.baseline_event_seq = rec_mut.baseline_event_seq.max(tel.event_seq);
            }
        }
        let matched = pattern.is_none_or(|_| reason == "pattern");
        return Ok((
            Some(WaitOutcome {
                matched,
                timed_out: false,
                matched_reason: reason,
                event_seq: tel.event_seq,
                ended,
                exit_code,
                command_running: tel.command_running,
                last_exit_code: tel.last_exit_code,
                herdr_status: herdr.clone(),
                dev_server_url: tel.dev_server_url.clone(),
                boot_ready: tel.boot_ready,
                agent_prompt: tel.agent_prompt.clone(),
            }),
            tel,
            ended,
            exit_code,
            herdr,
        ));
    }

    Ok((None, tel, ended, exit_code, herdr))
}

#[allow(clippy::too_many_arguments)]
fn wait_child_internal(
    state: &TerminalSessions,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
    timeout_ms: Option<u64>,
    pattern: Option<&str>,
    wait_for_idle: Option<bool>,
    since_seq: Option<u64>,
    required_exec_tag: Option<&str>,
    allow_repo_shells: bool,
) -> Result<WaitOutcome, String> {
    wait_child_internal_with_ready(
        state,
        caller_key,
        child_session_id,
        canonical_repo,
        timeout_ms,
        pattern,
        wait_for_idle,
        None,
        None,
        since_seq,
        required_exec_tag,
        allow_repo_shells,
    )
}

#[allow(clippy::too_many_arguments)]
fn wait_child_internal_with_ready(
    state: &TerminalSessions,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
    timeout_ms: Option<u64>,
    pattern: Option<&str>,
    wait_for_idle: Option<bool>,
    wait_for_ready: Option<bool>,
    quiesce_ms: Option<u64>,
    since_seq: Option<u64>,
    required_exec_tag: Option<&str>,
    allow_repo_shells: bool,
) -> Result<WaitOutcome, String> {
    let wait_idle = wait_for_idle.unwrap_or(true);
    let wait_ready = wait_for_ready.unwrap_or(false);
    let eff_quiesce = quiesce_ms.unwrap_or(DEFAULT_QUIESCE_MS).min(MAX_QUIESCE_MS);
    let bounded_ms = timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(1, MAX_WAIT_TIMEOUT_MS);
    let deadline = Instant::now() + Duration::from_millis(bounded_ms);

    let effective_since = {
        let inner = state.orchestration.lock();
        let (rec, _) = authorize_readable_session(
            &inner,
            caller_key,
            child_session_id,
            canonical_repo,
            allow_repo_shells,
        )?;
        since_seq.unwrap_or(rec.baseline_event_seq)
    };

    let mut last_port_probe: Option<Instant> = None;
    loop {
        check_read_cancelled()?;
        let wait_slice = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        let screen = settle_screen(state, child_session_id, wait_slice);
        let behind = !screen.caught_up && Instant::now() < deadline;

        let (hit, tel, ended, exit_code, herdr) = eval_child_wait_once(
            state,
            caller_key,
            child_session_id,
            canonical_repo,
            pattern,
            wait_idle,
            wait_ready,
            eff_quiesce,
            effective_since,
            required_exec_tag,
            allow_repo_shells,
            behind,
            &mut last_port_probe,
        )?;
        if let Some(outcome) = hit {
            return Ok(outcome);
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(WaitOutcome {
                matched: false,
                timed_out: true,
                matched_reason: "timeout",
                event_seq: tel.event_seq,
                ended,
                exit_code,
                command_running: tel.command_running,
                last_exit_code: tel.last_exit_code,
                herdr_status: herdr,
                dev_server_url: tel.dev_server_url,
                boot_ready: tel.boot_ready,
                agent_prompt: tel.agent_prompt,
            });
        }

        let inner = state.orchestration.lock();
        let idle_slice = (deadline - now).min(Duration::from_millis(50));
        let _ = state
            .orchestration
            .changed
            .wait_timeout(inner, idle_slice)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_children_fanin(
    state: &TerminalSessions,
    caller_key: &str,
    child_ids: &[String],
    canonical_repo: &str,
    mode: &str,
    timeout_ms: Option<u64>,
    pattern: Option<&str>,
    wait_for_idle: Option<bool>,
    wait_for_ready: Option<bool>,
    quiesce_ms: Option<u64>,
    since_seq: Option<u64>,
    allow_repo_shells: bool,
) -> Result<Value, String> {
    let wait_idle = wait_for_idle.unwrap_or(true);
    let wait_ready = wait_for_ready.unwrap_or(false) || mode == "ready";
    let eff_quiesce = quiesce_ms.unwrap_or(DEFAULT_QUIESCE_MS).min(MAX_QUIESCE_MS);
    let wait_all = mode == "all" || mode == "ready";
    let bounded_ms = timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(1, MAX_WAIT_TIMEOUT_MS);
    let deadline = Instant::now() + Duration::from_millis(bounded_ms);

    let mut baselines: Vec<u64> = Vec::with_capacity(child_ids.len());
    {
        let inner = state.orchestration.lock();
        for cid in child_ids {
            let (rec, _) = authorize_readable_session(
                &inner,
                caller_key,
                cid,
                canonical_repo,
                allow_repo_shells,
            )?;
            baselines.push(since_seq.unwrap_or(rec.baseline_event_seq));
        }
    }

    let mut settled_map: Vec<Option<WaitOutcome>> = (0..child_ids.len()).map(|_| None).collect();
    let mut last_probes: Vec<Option<Instant>> = vec![None; child_ids.len()];
    let mut last_snapshots: Vec<(
        crate::terminal::SessionTelemetry,
        bool,
        Option<i32>,
        Option<String>,
    )> = Vec::new();

    loop {
        check_read_cancelled()?;
        last_snapshots.clear();
        let slice = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(25));
        for (idx, cid) in child_ids.iter().enumerate() {
            if settled_map[idx].is_some() {
                last_snapshots.push((
                    crate::terminal::SessionTelemetry::default(),
                    false,
                    None,
                    None,
                ));
                continue;
            }
            let screen = settle_screen(state, cid, slice);
            let behind = !screen.caught_up && Instant::now() < deadline;
            let (hit, tel, ended, exit_code, herdr) = eval_child_wait_once(
                state,
                caller_key,
                cid,
                canonical_repo,
                pattern,
                wait_idle,
                wait_ready,
                eff_quiesce,
                baselines[idx],
                None,
                allow_repo_shells,
                behind,
                &mut last_probes[idx],
            )?;
            if let Some(outcome) = hit {
                settled_map[idx] = Some(outcome);
            }
            last_snapshots.push((tel, ended, exit_code, herdr));
        }

        let any_done = settled_map.iter().any(Option::is_some);
        let all_done = settled_map.iter().all(Option::is_some);
        if (wait_all && all_done) || (!wait_all && any_done) || Instant::now() >= deadline {
            let timed_out = if wait_all { !all_done } else { !any_done };
            let mut results = Vec::with_capacity(child_ids.len());
            let mut completed_ids = Vec::new();
            let mut pending_ids = Vec::new();
            for (idx, cid) in child_ids.iter().enumerate() {
                let outcome = match settled_map[idx].take() {
                    Some(o) => {
                        completed_ids.push(cid.clone());
                        o
                    }
                    None => {
                        pending_ids.push(cid.clone());
                        let (tel, ended, exit_code, herdr) = last_snapshots[idx].clone();
                        WaitOutcome {
                            matched: false,
                            timed_out: true,
                            matched_reason: "timeout",
                            event_seq: tel.event_seq,
                            ended,
                            exit_code,
                            command_running: tel.command_running,
                            last_exit_code: tel.last_exit_code,
                            herdr_status: herdr,
                            dev_server_url: tel.dev_server_url,
                            boot_ready: tel.boot_ready,
                            agent_prompt: tel.agent_prompt,
                        }
                    }
                };
                results.push(json!({
                    "child_session_id": cid,
                    "matched": outcome.matched,
                    "timed_out": outcome.timed_out,
                    "matched_reason": outcome.matched_reason,
                    "event_seq": outcome.event_seq,
                    "ended": outcome.ended,
                    "exit_code": outcome.exit_code,
                    "command_running": outcome.command_running,
                    "last_exit_code": outcome.last_exit_code,
                    "herdr_status": outcome.herdr_status,
                    "dev_server_url": outcome.dev_server_url,
                    "boot_ready": outcome.boot_ready,
                    "agent_prompt": outcome.agent_prompt,
                    "screen": state.orchestration.screen_status(cid),
                }));
            }
            let matched = !timed_out;
            let matched_reason = if timed_out {
                "timeout"
            } else if wait_ready {
                "ready"
            } else if wait_all {
                "all_matched"
            } else {
                "any_matched"
            };
            return Ok(json!({
                "ok": true,
                "mode": mode,
                "matched": matched,
                "timed_out": timed_out,
                "matched_reason": matched_reason,
                "completed_child_session_id": completed_ids.first().cloned(),
                "completed_child_session_ids": completed_ids,
                "pending_child_session_ids": pending_ids,
                "results": results,
            }));
        }

        let inner = state.orchestration.lock();
        let idle_slice = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        let _ = state
            .orchestration
            .changed
            .wait_timeout(inner, idle_slice)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

fn close_child_internal(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
    origin: KillOrigin,
) -> Result<bool, String> {
    let already_ended = {
        let inner = state.orchestration.lock();
        let rec = authorize_child(&inner, caller_key, child_session_id, canonical_repo)?;
        let tel_ended = rec
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ended;
        rec.ended || tel_ended
    };

    if !already_ended {
        // The caller rides with the origin into the log and lifecycle record.
        match crate::terminal::kill_session_as(state, child_session_id, origin, Some(caller_key))? {
            KillOutcome::Killed => {}
            KillOutcome::SkippedProtected => {
                return Err(crate::terminal::lifecycle::skipped_protected_message(
                    child_session_id,
                    origin,
                ));
            }
        }
        state.orchestration.mark_ended(child_session_id, None);
    }

    ui.child_closed(TerminalChildClosedPayload {
        id: child_session_id.to_owned(),
        parent_session_id: caller_key.to_owned(),
        repo_path: canonical_repo.to_owned(),
    });

    Ok(already_ended)
}

/// What an `exec` answers when its command did not go into the shell it had just
/// started, and what becomes of that shell. It is closed, since the caller never
/// learned its id, unless a person has typed in it or it cannot be closed; then
/// the answer says where to find that id. The id itself, and a close error that
/// repeats it, stay out of the text: callers log their errors. `refused` is
/// whether nothing was typed for certain; a failed write may have typed part of
/// the command.
fn give_up_new_shell(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    caller_key: &str,
    child_session_id: &str,
    canonical_repo: &str,
    why: &str,
    refused: bool,
) -> String {
    let ran = if refused {
        "The command was not run"
    } else {
        "The command may not have run"
    };
    let typed_in = state
        .orchestration
        .lock()
        .sessions
        .get(child_session_id)
        .is_some_and(|rec| !rec.ended && rec.last_human_input_ms.is_some());
    if typed_in {
        return format!("{why}. {ran}. A person has typed in the new shell, so it was left open: exec again with the child_session_id waylode_terminal_list gives for it");
    }
    let closed = close_child_internal(
        state,
        ui,
        caller_key,
        child_session_id,
        canonical_repo,
        KillOrigin::AgentExecCleanup,
    );
    match closed {
        Err(_) => format!("{why}. {ran}, and the new shell could not be closed: waylode_terminal_list gives its child_session_id"),
        Ok(_) if refused && why.starts_with("child_state_unseen") => NEW_SHELL_NO_PROMPT.into(),
        Ok(_) => format!("{why}. {ran}, and the new shell was closed"),
    }
}

/// Checks the terminal session a teardown caller says it is, before the teardown
/// spares that session or records it as the actor.
///
/// A session id is no secret (`waylode_terminal_list` prints them), so on its own it
/// proves nothing: with one, the caller must present that session's capability token,
/// and the session must be live in this repository family. A caller that names no
/// session presents no token either; it is the unattributed `teardown` actor, spared
/// nothing. One of the two without the other is refused.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn authorize_teardown_caller(
    state: &TerminalSessions,
    repo_path: &str,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
) -> Result<(), String> {
    if caller_session_id.is_none() && caller_token.is_none() {
        return Ok(());
    }
    let repo_buf = canonical_trusted_repo(repo_path)?;
    authorize_teardown_session(
        state,
        &repo_buf.to_string_lossy(),
        caller_session_id,
        caller_token,
    )
}

/// [`authorize_teardown_caller`] against an already admitted `canonical_repo`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn authorize_teardown_session(
    state: &TerminalSessions,
    canonical_repo: &str,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
) -> Result<(), String> {
    match (caller_session_id, caller_token) {
        (None, None) => Ok(()),
        (Some(_), Some(_)) => authorize_caller(
            &state.orchestration,
            caller_session_id,
            caller_token,
            None,
            canonical_repo,
        )
        .map(|_| ()),
        _ => Err(CREDENTIAL_REFUSAL.to_string()),
    }
}

/// Closes a terminal session in the same trusted Git repository family during
/// wrap-up (`waylode_terminal_close(allow_repo_session: true)` or
/// `waylode_session_teardown`). Never closes the caller itself, respects
/// protected sessions (`KillOutcome::SkippedProtected`), and refuses busy
/// sessions, one that a running agent is at work in included, unless
/// `force_busy` is `true`.
///
/// A `caller_session_id` is checked against `caller_token`
/// ([`authorize_teardown_caller`]) before it labels the record and spares that
/// session; it still never makes a busy session the caller's own. A parent closes
/// its busy child with [`OrchestrateCall::Close`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn close_repo_session(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    repo_path: &str,
    target_session_id: &str,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
    force_busy: bool,
) -> Result<Value, String> {
    let repo_buf = canonical_trusted_repo(repo_path)?;
    let canonical_repo = repo_buf.to_string_lossy().into_owned();
    authorize_teardown_session(state, &canonical_repo, caller_session_id, caller_token)?;
    if !is_session_id(target_session_id) {
        return Err("target terminal session id is invalid".into());
    }
    if caller_session_id == Some(target_session_id) {
        return Err("refusing to close the caller's own terminal session".into());
    }
    let (already_ended, marked_busy, parent_key, session_repo, launcher) = {
        let inner = state.orchestration.lock();
        let Some(rec) = inner.sessions.get(target_session_id) else {
            return Err("terminal session not found in this repository".into());
        };
        if !same_repo_family(&rec.repo_path, &canonical_repo) {
            return Err("terminal session does not belong to this repository".into());
        }
        let tel = rec
            .telemetry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ended = rec.ended || tel.ended;
        let busy = !ended && tel.command_running;
        (
            ended,
            busy,
            rec.parent_session_id
                .clone()
                .unwrap_or_else(|| caller_session_id.unwrap_or("teardown").to_owned()),
            rec.repo_path.clone(),
            rec.launcher.clone(),
        )
    };
    let is_busy =
        marked_busy || (!already_ended && busy_unmarked(state, target_session_id, &launcher));
    if is_busy && !force_busy {
        return Err(format!(
            "terminal session {target_session_id} has a command currently running; its parent can close it with waylode_terminal_close without allow_repo_session, or pass force_busy: true to terminate it anyway"
        ));
    }
    if !already_ended && !force_busy {
        let agents = agents_in_terminals(state, &canonical_repo)?;
        let agent = agents.in_terminal(target_session_id);
        // Read after the scan, so that a turn that began during it is seen.
        let agent_busy = {
            let inner = state.orchestration.lock();
            inner.sessions.get(target_session_id).is_some_and(|rec| {
                let tel = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                !(rec.ended || tel.ended)
                    && agent_reports_work(target_session_id, rec, &tel, &agents)
            })
        };
        if agent_busy || agent.is_some() {
            let (who, way_out) = match agent {
                Some(peer) => (format!("agent '{peer}'"), ""),
                None => (
                    "an agent".to_owned(),
                    ", or pass force_busy: true to terminate it anyway",
                ),
            };
            return Err(format!(
                "agent_at_work: {who} may be in the middle of a turn in terminal session {target_session_id}; ask it to finish and close the session once it is idle{way_out}"
            ));
        }
    }
    if !already_ended {
        let actor = caller_session_id.unwrap_or("teardown");
        match crate::terminal::kill_session_as(
            state,
            target_session_id,
            KillOrigin::AgentClose,
            Some(actor),
        )? {
            KillOutcome::Killed => {}
            KillOutcome::SkippedProtected => {
                return Err(crate::terminal::lifecycle::skipped_protected_message(
                    target_session_id,
                    KillOrigin::AgentClose,
                ));
            }
        }
        state.orchestration.mark_ended(target_session_id, None);
    }
    ui.child_closed(TerminalChildClosedPayload {
        id: target_session_id.to_owned(),
        parent_session_id: parent_key,
        repo_path: session_repo,
    });
    Ok(json!({
        "ok": true,
        "child_session_id": target_session_id,
        "already_ended": already_ended,
        "allow_repo_session": true,
    }))
}

/// Closes idle or ended non-protected terminal sessions in the same trusted Git
/// repository family (never closing `caller_session_id` itself). Used by
/// `waylode_session_teardown(mode: "idle_repo_sessions")`.
///
/// A shell nobody spawned is a tab a person opened: it is skipped and reported,
/// idle, ended or forced alike. [`close_repo_session`] still closes one by name.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn teardown_idle_repo_sessions(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    repo_path: &str,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
    force_busy: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let repo_buf = canonical_trusted_repo(repo_path)?;
    let canonical_repo = repo_buf.to_string_lossy().into_owned();
    authorize_teardown_session(state, &canonical_repo, caller_session_id, caller_token)?;
    // Read before the registry lock: this scans the process table.
    let agents = if force_busy {
        AgentsInTerminals::default()
    } else {
        agents_in_terminals(state, &canonical_repo)?
    };
    let candidates: Vec<_> = {
        let inner = state.orchestration.lock();
        inner
            .sessions
            .iter()
            .filter_map(|(id, rec)| {
                if !same_repo_family(&rec.repo_path, &canonical_repo) {
                    return None;
                }
                let tel = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ended = rec.ended || tel.ended;
                let busy = if ended {
                    None
                } else if tel.command_running {
                    Some("command_running")
                } else {
                    agent_reports_work(id, rec, &tel, &agents).then_some("agent_at_work")
                };
                let persons = rec.parent_session_id.is_none() && rec.launcher == "shell";
                let parent = rec
                    .parent_session_id
                    .clone()
                    .unwrap_or_else(|| caller_session_id.unwrap_or("teardown").to_owned());
                Some((
                    id.clone(),
                    ended,
                    busy,
                    persons,
                    parent,
                    rec.repo_path.clone(),
                    rec.launcher.clone(),
                ))
            })
            .collect()
    };
    let mut closed = Vec::new();
    let mut skipped = Vec::new();
    let actor = caller_session_id.unwrap_or("teardown");
    for (id, ended, busy, persons, parent, session_repo, launcher) in candidates {
        if caller_session_id == Some(id.as_str()) {
            skipped.push(json!({ "session_id": id, "reason": "caller_self" }));
            continue;
        }
        if persons {
            skipped.push(json!({ "session_id": id, "reason": "opened_by_person" }));
            continue;
        }
        let busy = busy
            .or_else(|| agents.in_terminal(&id).map(|_| "agent_at_work"))
            .or_else(|| busy_unmarked(state, &id, &launcher).then_some("command_running"))
            .filter(|_| !ended && !force_busy);
        if let Some(reason) = busy {
            skipped.push(json!({ "session_id": id, "reason": reason }));
            continue;
        }
        if dry_run {
            closed.push(id);
            continue;
        }
        if !ended {
            match crate::terminal::kill_session_as(state, &id, KillOrigin::AgentClose, Some(actor))
            {
                Ok(KillOutcome::Killed) => {
                    state.orchestration.mark_ended(&id, None);
                }
                Ok(KillOutcome::SkippedProtected) => {
                    skipped.push(json!({ "session_id": id, "reason": "protected" }));
                    continue;
                }
                Err(err) => {
                    skipped.push(json!({ "session_id": id, "reason": err }));
                    continue;
                }
            }
        }
        ui.child_closed(TerminalChildClosedPayload {
            id: id.clone(),
            parent_session_id: parent,
            repo_path: session_repo,
        });
        closed.push(id);
    }
    Ok(json!({
        "ok": true,
        "dry_run": dry_run,
        "closed_terminals": closed,
        "skipped_terminals": skipped,
    }))
}

/// Executes one [`OrchestrateCall`] against `state` under Option A lineage
/// rules (with optional external MCP/hook callers and opt-in user shell reads).
pub fn execute(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    call: OrchestrateCall,
) -> Result<Value, String> {
    let allow_repo_shells = crate::tool_config::agent_defaults().allows_agent_shell_reads();
    execute_with_shell_reads(state, ui, call, allow_repo_shells)
}

pub(crate) fn execute_with_shell_reads(
    state: &TerminalSessions,
    ui: &dyn OrchestrateUiSink,
    call: OrchestrateCall,
    allow_repo_shells: bool,
) -> Result<Value, String> {
    call.validate()?;
    match call {
        OrchestrateCall::Spawn {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            launcher,
            cwd,
            command,
            prompt,
            title,
            split,
            rows,
            cols,
            mut agent,
            name,
            labels,
            outlive_parent,
            isolate_worktree,
            worktree_branch,
            pool_id,
            claimed_files,
            claimed_symbols,
            force,
        } => {
            let trusted_repo = admit_trusted_repo(&repo_path)?;
            let repo_buf = trusted_repo.path().to_path_buf();
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let beyond = decide_child_start(
                state,
                ui,
                &caller,
                &canonical_repo,
                launcher.as_deref(),
                &mut agent,
            )?;
            let checkout_path = cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != ".")
                .map(|sub| {
                    let p = Path::new(sub);
                    if p.is_absolute() {
                        sub.to_string()
                    } else {
                        repo_buf.join(p).to_string_lossy().into_owned()
                    }
                })
                .unwrap_or_else(|| canonical_repo.clone());
            let gate_req = crate::preflight_policy::LaunchGateRequest {
                preflight: crate::engine::agent_bus::LaunchPreflightRequest {
                    repo_path: canonical_repo.clone(),
                    checkout_path: Some(checkout_path),
                    target_branch: worktree_branch.clone(),
                    candidate_files: claimed_files.unwrap_or_default(),
                    candidate_symbols: claimed_symbols.unwrap_or_default(),
                    candidate_file_symbols: std::collections::BTreeMap::new(),
                    scope_source: crate::preflight_policy::PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: caller_session_id.clone(),
                    exclude_run_id: None,
                    isolate_worktree: isolate_worktree.unwrap_or(false)
                        || worktree_branch.is_some(),
                },
                task_id: None,
                task_title: title.clone(),
                task_description: prompt.clone(),
                extra_text: command.iter().cloned().collect(),
                override_conflicts: force.unwrap_or(false),
                override_reason: None,
                caller: "orchestrate.spawn".to_string(),
                target_label: worktree_branch
                    .clone()
                    .or_else(|| title.clone())
                    .unwrap_or_else(|| canonical_repo.clone()),
            };
            if let Err(refusal) =
                crate::preflight_policy::LaunchCoordinator::for_repo(&canonical_repo)
                    .enforce_launch_gate(&trusted_repo, gate_req)
            {
                // A directory that is not a Git checkout has no worktrees,
                // claims or branches for the gate to read: its evaluation
                // error is not a refusal. Every other refusal stands.
                if refusal.error.is_none() || repo_buf.join(".git").exists() {
                    return Err(refusal.reason);
                }
            }
            let res = spawn_child_internal(
                state,
                ui,
                &caller,
                &trusted_repo,
                &repo_buf,
                &canonical_repo,
                SpawnParams {
                    launcher,
                    cwd,
                    command,
                    prompt,
                    title,
                    split,
                    rows,
                    cols,
                    agent,
                    name,
                    labels,
                    outlive_parent,
                    isolate_worktree,
                    worktree_branch,
                    pool_id,
                },
            )?;
            let mut reply = json!({
                "ok": true,
                "repo_path": res.canonical_repo,
                "child_session_id": res.child_session_id,
                "launcher": res.launcher,
                "cwd": res.cwd,
                "split": res.split,
                "baseline_seq": res.baseline_seq,
                "command_sent": res.command_sent,
                "command_error": res.command_error,
                "gate_checked": res.gate_checked,
                "gate_notice": res.gate_notice,
                "name": res.name,
                "labels": res.labels,
                "outlive_parent": res.outlive_parent,
                "pool_id": res.pool_id,
                "pool_token": res.pool_token,
                "ledger_row_id": res.ledger_row_id,
                "provider_session_id": res.provider_session_id,
                "load_warning": res.load_warning,
                "shared_cwd_warning": res.shared_cwd_warning,
            });
            if let Some(start) = beyond {
                ui.started_beyond_caller(&start);
                reply["warnings"] = json!([start.warning()]);
            }
            Ok(reply)
        }

        OrchestrateCall::Exec {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            child_session_id,
            cwd,
            command,
            timeout_ms,
            pattern,
            keep_open,
            split,
            title,
            max_lines,
        } => {
            let trusted_repo = admit_trusted_repo(&repo_path)?;
            let repo_buf = trusted_repo.path().to_path_buf();
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            validate_child_input_bytes(&command)?;
            if !child_shell_is_posix() {
                return Err(EXEC_NEEDS_POSIX.into());
            }
            // Git Bash has its own; this system cannot look for it by this path.
            if !cfg!(windows) && !Path::new(PRINTF).exists() {
                return Err(format!(
                    "exec_unsupported: exec needs {PRINTF}, and this system has none"
                ));
            }
            refuse_definition(&command)?;
            let keep = keep_open.unwrap_or(true);
            let began = Instant::now();

            let mut looks_first = false;
            let (target_id, spawned_new, effective_cwd) = if let Some(cid) = child_session_id {
                let resolved_cid = {
                    let inner = state.orchestration.lock();
                    resolve_child_target(&inner, caller.parent_key(), &cid, &canonical_repo)?
                };
                await_first_prompt(state, &resolved_cid);
                let _ = settle_screen(state, &resolved_cid, SCREEN_SYNC_BUDGET);
                let inner = state.orchestration.lock();
                let rec =
                    authorize_child(&inner, caller.parent_key(), &resolved_cid, &canonical_repo)?;
                if rec.ended {
                    return Err("child terminal session has already ended".into());
                }
                if rec.launcher != "shell" {
                    return Err(
                        "exec targets only 'shell' child sessions; use spawn/send for agent launchers"
                            .into(),
                    );
                }
                let tel = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let dir = tel.cwd.clone().unwrap_or_else(|| rec.cwd.clone());
                (resolved_cid, false, dir)
            } else {
                let res = spawn_child_internal(
                    state,
                    ui,
                    &caller,
                    &trusted_repo,
                    &repo_buf,
                    &canonical_repo,
                    SpawnParams {
                        launcher: Some("shell".into()),
                        cwd,
                        command: None,
                        prompt: None,
                        title,
                        split: Some(split.unwrap_or(keep)),
                        rows: None,
                        cols: None,
                        agent: None,
                        name: None,
                        labels: None,
                        outlive_parent: None,
                        isolate_worktree: None,
                        worktree_branch: None,
                        pool_id: None,
                    },
                )?;
                looks_first = res.waits_for_prompt;
                (res.child_session_id, true, res.cwd)
            };

            let mut audit = ChildCommand {
                repository: state
                    .orchestration
                    .lock()
                    .sessions
                    .get(&target_id)
                    .map_or_else(|| canonical_repo.clone(), |rec| rec.repo_path.clone()),
                child_session_id: Some(target_id.clone()),
                parent_session_id: caller.parent_key().to_owned(),
                operation: "exec",
                command: command.clone(),
                gate_checked: true,
                gate_notice: None,
            };
            let (gate_checked, gate_notice) = match gate_lines(&effective_cwd, &command) {
                Ok(gated) => gated,
                Err(err) => {
                    audit.record(ChildCommandEnd::Blocked(err.clone()));
                    if spawned_new {
                        let _ = close_child_internal(
                            state,
                            ui,
                            caller.parent_key(),
                            &target_id,
                            &canonical_repo,
                            KillOrigin::AgentExecCleanup,
                        );
                    }
                    return Err(err);
                }
            };

            audit.gate_checked = gate_checked;
            audit.gate_notice = gate_notice.clone();

            // Before the baseline: what the start-up files print is not the
            // command's.
            let prompt_by = Instant::now() + NEW_SHELL_WAIT;
            if looks_first {
                await_new_shell(
                    state,
                    caller.parent_key(),
                    &target_id,
                    &canonical_repo,
                    prompt_by,
                );
            }
            let _ = state
                .orchestration
                .sync_screen(&target_id, SCREEN_SYNC_BUDGET);
            let baseline_seq = match mark_baseline(state, &target_id) {
                Ok(seq) => seq,
                Err(why) => {
                    audit.record(ChildCommandEnd::NotWritten(why.clone()));
                    return Err(why);
                }
            };

            let nonce = mint_session_token()?;
            let exec_tag = format!("gpexec_{}", &nonce[SESSION_TOKEN_PREFIX.len()..21]);
            let exit_after = !keep && spawned_new;
            let wire = encode_exec_wrapper(&command, &exec_tag, exit_after);
            let written = type_command(
                state,
                caller.parent_key(),
                &target_id,
                &canonical_repo,
                &wire,
                match (spawned_new, looks_first) {
                    (true, true) => Typing::New { prompt_by },
                    (true, false) => Typing::Blind,
                    (false, _) => Typing::Running,
                },
            );
            let failed = match written {
                Ok(None) => None,
                Ok(Some(why)) => Some((why, true)),
                Err(why) => Some((why, false)),
            };
            if let Some((why, refused)) = failed {
                audit.record(ChildCommandEnd::NotWritten(why.clone()));
                if !spawned_new {
                    return Err(why);
                }
                return Err(give_up_new_shell(
                    state,
                    ui,
                    caller.parent_key(),
                    &target_id,
                    &canonical_repo,
                    &why,
                    refused,
                ));
            }

            let timeout_ms = if spawned_new {
                Some(new_shell_timeout_ms(timeout_ms, began.elapsed()))
            } else {
                timeout_ms
            };
            let waited = wait_child_internal(
                state,
                caller.parent_key(),
                &target_id,
                &canonical_repo,
                timeout_ms,
                pattern.as_deref(),
                Some(true),
                Some(baseline_seq),
                Some(&exec_tag),
                false,
            );

            let eff_max = max_lines.unwrap_or(DEFAULT_READ_LINES);
            let _ = state
                .orchestration
                .sync_screen(&target_id, SCREEN_SYNC_BUDGET);
            // Before anything below can fail, and with this command's own exit
            // code only: the last one seen may be an earlier command's.
            let own_exit_code = state
                .orchestration
                .lock()
                .sessions
                .get(&target_id)
                .and_then(|rec| {
                    rec.blocks
                        .as_ref()
                        .and_then(|blocks| blocks.find_by_tag(&exec_tag))
                        .and_then(|block| block.exit_code)
                        .or(rec.exit_code)
                });
            audit.record(ChildCommandEnd::Waited {
                exit_code: own_exit_code,
                timed_out: waited.as_ref().is_ok_and(|wait| wait.timed_out),
            });
            let wait = waited?;
            let (text, lines_returned, total_lines, truncated, cmd_exit_code, active_cwd, ended) = {
                let inner = state.orchestration.lock();
                let rec =
                    authorize_child(&inner, caller.parent_key(), &target_id, &canonical_repo)?;
                let tel = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let active_cwd = tel.cwd.unwrap_or_else(|| rec.cwd.clone());
                let blk = rec
                    .blocks
                    .as_ref()
                    .and_then(|b| b.find_by_tag(&exec_tag))
                    .cloned();
                let (text, lines_returned, total_lines, truncated, code) = if let Some(b) = blk {
                    let scrubbed = scrub_screen_text(&b.output);
                    let raw_lines: Vec<String> = if scrubbed.is_empty() {
                        Vec::new()
                    } else {
                        scrubbed.lines().map(str::to_owned).collect()
                    };
                    let (t, lr, tl, tr) = select_scrubbed_lines(raw_lines, eff_max, 0, None);
                    let ec = b.exit_code.or(wait.last_exit_code).or(wait.exit_code);
                    (t, lr, tl, tr, ec)
                } else {
                    let (t, lr, tl, tr) = render_redacted_screen(rec, eff_max);
                    (t, lr, tl, tr, wait.exit_code.or(wait.last_exit_code))
                };
                (
                    text,
                    lines_returned,
                    total_lines,
                    truncated,
                    code,
                    active_cwd,
                    rec.ended || tel.ended,
                )
            };

            let closed_now = if !keep && !wait.timed_out {
                let _ = close_child_internal(
                    state,
                    ui,
                    caller.parent_key(),
                    &target_id,
                    &canonical_repo,
                    KillOrigin::AgentExecCleanup,
                )?;
                true
            } else {
                false
            };

            Ok(json!({
                "ok": true,
                "repo_path": canonical_repo,
                "child_session_id": target_id,
                "spawned": spawned_new,
                "kept_open": keep || wait.timed_out,
                "timed_out": wait.timed_out,
                "matched": wait.matched,
                "matched_reason": wait.matched_reason,
                "ended": ended || closed_now,
                "exit_code": cmd_exit_code,
                "text": text,
                "lines_returned": lines_returned,
                "total_lines": total_lines,
                "truncated": truncated,
                "cwd": active_cwd,
                "dev_server_url": wait.dev_server_url,
                "agent_prompt": wait.agent_prompt,
                "screen": state.orchestration.screen_status(&target_id),
                "gate_checked": gate_checked,
                "gate_notice": gate_notice,
            }))
        }

        OrchestrateCall::OpenFile {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            path,
            line,
            column,
        } => {
            let repo_buf = canonical_trusted_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;

            let trimmed = path.trim().trim_start_matches("./");
            let joined = sandbox_join_canonical(&repo_buf, trimmed)?;
            if !joined.is_file() {
                return Err(format!(
                    "'{}' is not an existing file in the repository",
                    trimmed
                ));
            }
            let rel = joined
                .strip_prefix(&repo_buf)
                .map_err(|_| "resolved file escaped repository root".to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");

            ui.open_file_requested(TerminalOpenFileRequestPayload {
                caller_session_id: caller.parent_key().to_owned(),
                repo_path: canonical_repo.clone(),
                path: rel.clone(),
                line,
                column,
            });

            Ok(json!({
                "ok": true,
                "repo_path": canonical_repo,
                "path": rel,
                "line": line,
                "column": column,
            }))
        }

        OrchestrateCall::List {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            include_repo_shells,
            label,
        } => {
            let repo_buf = canonical_readable_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let want_shells = include_repo_shells.unwrap_or(false) && allow_repo_shells;
            let label_filter = label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| match s.split_once('=') {
                    Some((k, v)) => (k.trim().to_owned(), Some(v.trim().to_owned())),
                    None => (s.to_owned(), None),
                });

            let mut children: Vec<(bool, String, Value)> = {
                let inner = state.orchestration.lock();
                inner
                    .sessions
                    .iter()
                    .filter_map(|(cid, rec)| {
                        if !same_repo_family(&rec.repo_path, &canonical_repo) {
                            return None;
                        }
                        let owned = rec.parent_session_id.as_deref() == Some(caller.parent_key());
                        let readable_user_shell = want_shells
                            && rec.parent_session_id.is_none()
                            && rec.launcher == "shell"
                            && cid != caller.parent_key();
                        if !owned && !readable_user_shell {
                            return None;
                        }
                        if let Some((ref fk, ref fv)) = label_filter {
                            match rec.labels.get(fk) {
                                None => return None,
                                Some(val) if fv.as_ref().is_some_and(|want| val != want) => {
                                    return None;
                                }
                                Some(_) => {}
                            }
                        }
                        let tel = rec
                            .telemetry
                            .0
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        let active_cwd = tel.cwd.unwrap_or_else(|| rec.cwd.clone());
                        let ended = rec.ended || tel.ended;
                        let exit_code = rec.exit_code.or(tel.last_exit_code);
                        let ledger_row_id = state.session_ledger.row_id_for_terminal(cid);
                        Some((
                            owned,
                            cid.clone(),
                            json!({
                                "child_session_id": cid,
                                "name": rec.name,
                                "labels": rec.labels,
                                "outlive_parent": rec.outlive_parent,
                                "pool_id": rec.pool_id,
                                "provider_session_id": rec.provider_session_id,
                                "ledger_row_id": ledger_row_id,
                                "boot_ready": tel.boot_ready,
                                "launcher": rec.launcher,
                                "cwd": active_cwd,
                                "title": rec.title,
                                "owned": owned,
                                "orphaned": rec
                                    .parent_session_id
                                    .as_deref()
                                    .is_some_and(owner_is_dead),
                                "ended": ended,
                                "exit_code": exit_code,
                                "command_running": tel.command_running,
                                "last_exit_code": tel.last_exit_code,
                                "herdr_status": herdr_state_str(&tel.herdr_status),
                                "dev_server_url": tel.dev_server_url,
                                "agent_prompt": tel.agent_prompt,
                            }),
                        ))
                    })
                    .collect()
            };
            children.sort_by(|a, b| (!a.0).cmp(&!b.0).then_with(|| a.1.cmp(&b.1)));
            let list: Vec<Value> = children.into_iter().map(|(_, _, v)| v).collect();
            let count = list.len();
            Ok(json!({
                "ok": true,
                "repo_path": canonical_repo,
                "shell_reads_enabled": allow_repo_shells,
                "total": count,
                "children": list,
            }))
        }

        OrchestrateCall::Wait {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            child_session_id,
            child_session_ids,
            mode,
            wait_for_ready,
            quiesce_ms,
            timeout_ms,
            pattern,
            wait_for_idle,
            since_seq,
        } => {
            let repo_buf = canonical_readable_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let mode_str = mode.as_deref().unwrap_or("any");
            if let Some(targets) = child_session_ids {
                let resolved_ids: Vec<String> = {
                    let inner = state.orchestration.lock();
                    targets
                        .iter()
                        .map(|t| {
                            resolve_child_target(&inner, caller.parent_key(), t, &canonical_repo)
                        })
                        .collect::<Result<Vec<_>, _>>()?
                };
                return wait_children_fanin(
                    state,
                    caller.parent_key(),
                    &resolved_ids,
                    &canonical_repo,
                    mode_str,
                    timeout_ms,
                    pattern.as_deref(),
                    wait_for_idle,
                    wait_for_ready,
                    quiesce_ms,
                    since_seq,
                    allow_repo_shells,
                );
            }
            let target = child_session_id.ok_or_else(|| "missing child_session_id".to_string())?;
            let resolved_id = {
                let inner = state.orchestration.lock();
                resolve_child_target(&inner, caller.parent_key(), &target, &canonical_repo)?
            };
            let eff_ready = wait_for_ready.unwrap_or(false) || mode_str == "ready";
            let outcome = wait_child_internal_with_ready(
                state,
                caller.parent_key(),
                &resolved_id,
                &canonical_repo,
                timeout_ms,
                pattern.as_deref(),
                wait_for_idle,
                Some(eff_ready),
                quiesce_ms,
                since_seq,
                None,
                allow_repo_shells,
            )?;
            Ok(json!({
                "ok": true,
                "child_session_id": resolved_id,
                "matched": outcome.matched,
                "timed_out": outcome.timed_out,
                "matched_reason": outcome.matched_reason,
                "event_seq": outcome.event_seq,
                "ended": outcome.ended,
                "exit_code": outcome.exit_code,
                "command_running": outcome.command_running,
                "last_exit_code": outcome.last_exit_code,
                "herdr_status": outcome.herdr_status,
                "dev_server_url": outcome.dev_server_url,
                "boot_ready": outcome.boot_ready,
                "agent_prompt": outcome.agent_prompt,
                "screen": state.orchestration.screen_status(&resolved_id),
            }))
        }

        OrchestrateCall::Read {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            child_session_id,
            max_lines,
            offset_lines,
            grep,
            last_command_only,
        } => {
            let repo_buf = canonical_readable_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let resolved_id = {
                let inner = state.orchestration.lock();
                resolve_child_target(
                    &inner,
                    caller.parent_key(),
                    &child_session_id,
                    &canonical_repo,
                )?
            };

            let _ = settle_screen(state, &resolved_id, SCREEN_SYNC_BUDGET);

            let inner = state.orchestration.lock();
            let (rec, owned) = authorize_readable_session(
                &inner,
                caller.parent_key(),
                &resolved_id,
                &canonical_repo,
                allow_repo_shells,
            )?;
            let tel = rec
                .telemetry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let eff_max = max_lines.unwrap_or(DEFAULT_READ_LINES);
            let offset = offset_lines.unwrap_or(0);
            let latest_block = rec.blocks.as_ref().and_then(|b| b.last_completed());

            let (text, lines_returned, total_lines, truncated, last_command, last_command_found) =
                if last_command_only.unwrap_or(false) {
                    if let Some(blk) = latest_block {
                        let scrubbed = scrub_screen_text(&blk.output);
                        let lines: Vec<String> = if scrubbed.is_empty() {
                            Vec::new()
                        } else {
                            scrubbed.lines().map(str::to_owned).collect()
                        };
                        let (t, lr, tl, tr) =
                            select_scrubbed_lines(lines, eff_max, offset, grep.as_deref());
                        (t, lr, tl, tr, blk.command.clone(), true)
                    } else {
                        let (t, lr, tl, tr) =
                            render_redacted_screen_filtered(rec, eff_max, offset, grep.as_deref());
                        (t, lr, tl, tr, None, false)
                    }
                } else {
                    let (t, lr, tl, tr) =
                        render_redacted_screen_filtered(rec, eff_max, offset, grep.as_deref());
                    (
                        t,
                        lr,
                        tl,
                        tr,
                        latest_block.and_then(|b| b.command.clone()),
                        latest_block.is_some(),
                    )
                };
            let ended = rec.ended || tel.ended;
            let exit_code = rec.exit_code.or(tel.last_exit_code);
            let provider_session_id = rec.provider_session_id.clone();
            let child_name = rec.name.clone();
            let child_labels = rec.labels.clone();
            let ledger_row_id = state.session_ledger.row_id_for_terminal(&resolved_id);
            Ok(json!({
                "ok": true,
                "child_session_id": resolved_id,
                "name": child_name,
                "labels": child_labels,
                "provider_session_id": provider_session_id,
                "ledger_row_id": ledger_row_id,
                "boot_ready": tel.boot_ready,
                "owned": owned,
                "text": text,
                "lines_returned": lines_returned,
                "total_lines": total_lines,
                "offset_lines": offset,
                "truncated": truncated,
                "last_command": last_command,
                "last_command_found": last_command_found,
                "ended": ended,
                "exit_code": exit_code,
                "command_running": tel.command_running,
                "last_exit_code": tel.last_exit_code,
                "herdr_status": herdr_state_str(&tel.herdr_status),
                "dev_server_url": tel.dev_server_url,
                "agent_prompt": tel.agent_prompt,
                "screen": state.orchestration.screen_status(&resolved_id),
            }))
        }

        OrchestrateCall::Send {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            child_session_id,
            input,
            append_newline,
            submit,
            key,
            if_idle,
            allow_raw_multiline,
        } => {
            let repo_buf = canonical_trusted_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let key_bytes = match key.as_deref() {
                Some(k) => Some(send_key_bytes(k)?),
                None => {
                    validate_child_input_bytes(&input)?;
                    None
                }
            };

            let resolved_id = {
                let inner = state.orchestration.lock();
                resolve_child_target(
                    &inner,
                    caller.parent_key(),
                    &child_session_id,
                    &canonical_repo,
                )?
            };

            // How long to wait for the screen only: what is exempt from the
            // checks is read off the bytes, below.
            let asks_interrupt = input == "\x03" || matches!(key_bytes, Some(b"\x03"));
            let asks_end = input == "\x04" || matches!(key_bytes, Some(b"\x04"));
            // Before anything is read off the session: a shell that is
            // starting changes all of it.
            if !asks_interrupt && !asks_end && child_shell_is_posix() {
                await_first_prompt(state, &resolved_id);
            }
            let _ = settle_screen(
                state,
                &resolved_id,
                if asks_interrupt {
                    Duration::ZERO
                } else {
                    SCREEN_SYNC_BUDGET
                },
            );

            // Read before the registry lock: this scans the process table. Where no agent has
            // reported a turn there is nothing it could settle, and a lone Ctrl-C does not wait.
            let lone_interrupt = key_bytes.map_or(input == "\x03", |key| key == b"\x03");
            let turn_reported = !lone_interrupt && if_idle.unwrap_or(false) && {
                let inner = state.orchestration.lock();
                let rec = inner.sessions.get(&resolved_id);
                rec.is_some_and(|rec| rec.agents.list.iter().any(|a| a.turn.is_some()))
            };
            let agents = if turn_reported {
                agents_in_terminals(state, &canonical_repo)?
            } else {
                AgentsInTerminals::default()
            };
            let (launcher, effective_cwd, bracketed_paste_mode, child_busy) = {
                let now_ms = clock_ms();
                let inner = state.orchestration.lock();
                let rec =
                    authorize_child(&inner, caller.parent_key(), &resolved_id, &canonical_repo)?;
                if rec.ended {
                    return Err("child terminal session has already ended".into());
                }
                let tel = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let busy = tel.command_running
                    || agent_reports_work(&resolved_id, rec, &tel, &agents)
                    || (tel.last_output_ms > 0 && now_ms.saturating_sub(tel.last_output_ms) < 500);
                (
                    rec.launcher.clone(),
                    tel.cwd.clone().unwrap_or_else(|| rec.cwd.clone()),
                    tel.bracketed_paste_mode,
                    busy,
                )
            };

            let allow_raw = allow_raw_multiline.unwrap_or(false);
            let wire = send_wire(
                input.clone(),
                key_bytes,
                submit.or(append_newline),
                launcher != "shell",
                bracketed_paste_mode,
                allow_raw,
            );
            // A lone Ctrl-C answers no dialog and submits nothing, so it alone
            // goes past what holds other input back.
            let interrupt = matches!(&wire, Ok((body, None)) if body.as_slice() == b"\x03");

            let end_of_input = matches!(&wire, Ok((body, None)) if body.as_slice() == b"\x04");

            if !interrupt {
                refuse_typing(
                    state,
                    caller.parent_key(),
                    &resolved_id,
                    &canonical_repo,
                    end_of_input,
                )?;
                if launcher == "shell" && !end_of_input {
                    refuse_shell_input(
                        &input,
                        key_bytes,
                        submit.or(append_newline),
                        bracketed_paste_mode && !allow_raw,
                    )?;
                }
                if if_idle.unwrap_or(false) && child_busy {
                    return Err(
                        "child_not_idle: child session is currently active; retry once idle".into(),
                    );
                }
                if launcher != "shell" {
                    if let Ok(fg) = foreground_fast(state, &resolved_id) {
                        if let Some(ref proc_name) = fg.process {
                            if is_interactive_shell_or_editor(proc_name) {
                                return Err(format!(
                                    "child agent '{launcher}' is not in foreground (foreground process is '{proc_name}')"
                                ));
                            }
                        }
                    }
                }
            }

            let (gate_checked, gate_notice) =
                if interrupt || end_of_input || key_bytes.is_some() || launcher != "shell" {
                    (false, None)
                } else {
                    gate_lines(&effective_cwd, &input)?
                };

            let baseline_seq = {
                let mut inner = state.orchestration.lock();
                let rec = inner
                    .sessions
                    .get_mut(&resolved_id)
                    .ok_or_else(|| LINEAGE_REFUSAL.to_string())?;
                let seq = rec
                    .telemetry
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .event_seq;
                rec.baseline_event_seq = seq;
                seq
            };

            let (payload_bytes, submit_tail) = wire?;
            let pasted = payload_bytes.starts_with(b"\x1b[200~");

            let bytes_sent = payload_bytes.len() + submit_tail.map_or(0, <[u8]>::len);
            let run_write = {
                let state_cloned = state.clone();
                let target_id = resolved_id.clone();
                let parent_key = caller.parent_key().to_owned();
                let repo = canonical_repo.clone();
                let shell = launcher == "shell";
                let body = payload_bytes;
                let tail = submit_tail;
                move || -> Result<(), String> {
                    write_checked(
                        &body,
                        tail,
                        || {
                            if interrupt {
                                return Ok(());
                            }
                            let _ = settle_screen(&state_cloned, &target_id, Duration::ZERO);
                            refuse_typing(
                                &state_cloned,
                                &parent_key,
                                &target_id,
                                &repo,
                                end_of_input,
                            )
                        },
                        |bytes| {
                            write_input_with_origin(
                                &state_cloned,
                                &target_id,
                                bytes,
                                InputOrigin::Orchestrator,
                            )
                        },
                        || std::thread::sleep(Duration::from_millis(DEFAULT_PASTE_SETTLE_MS)),
                    )
                    .map_err(|(why, written)| {
                        if !written {
                            return why;
                        }
                        // A shell would run the next text joined to this one.
                        if shell {
                            if let Some(rec) = state_cloned
                                .orchestration
                                .lock()
                                .sessions
                                .get_mut(&target_id)
                            {
                                rec.unsubmitted = true;
                            }
                        }
                        let next = if shell {
                            "send key ctrl+c to clear the line, then send it again"
                        } else {
                            "read the child before sending more"
                        };
                        format!("{why}; the text was written and not submitted: {next}")
                    })
                }
            };

            if let Ok(lane) = state.input_lane(&resolved_id) {
                lane.run_blocking("terminal_orchestrate_send", run_write)?;
            } else {
                run_write()?;
            }

            Ok(json!({
                "ok": true,
                "child_session_id": resolved_id,
                "bytes_sent": bytes_sent,
                "baseline_seq": baseline_seq,
                "gate_checked": gate_checked,
                "gate_notice": gate_notice,
                "bracketed_paste": pasted,
            }))
        }

        OrchestrateCall::Close {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            child_session_id,
        } => {
            let repo_buf = canonical_trusted_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let resolved_id = {
                let inner = state.orchestration.lock();
                resolve_child_target(
                    &inner,
                    caller.parent_key(),
                    &child_session_id,
                    &canonical_repo,
                )?
            };

            let already_ended = close_child_internal(
                state,
                ui,
                caller.parent_key(),
                &resolved_id,
                &canonical_repo,
                KillOrigin::AgentClose,
            )?;

            Ok(json!({
                "ok": true,
                "child_session_id": resolved_id,
                "already_ended": already_ended,
            }))
        }

        OrchestrateCall::AdoptPool {
            repo_path,
            caller_session_id,
            caller_token,
            external_caller_id,
            pool_id,
            pool_token,
        } => {
            let repo_buf = canonical_trusted_repo(&repo_path)?;
            let canonical_repo = repo_buf.to_string_lossy().into_owned();
            let caller = authorize_caller(
                &state.orchestration,
                caller_session_id.as_deref(),
                caller_token.as_deref(),
                external_caller_id.as_deref(),
                &canonical_repo,
            )?;
            let presented_hash = hash_token(&pool_token)?;
            let caller_posture = caller.isolation_posture(
                crate::isolation::effective::effective_isolation_policy()?.posture,
            );
            let mut adopted = Vec::new();
            {
                let mut inner = state.orchestration.lock();
                let mut pool_matched = false;
                for ((repo_key, pid), expected_hash) in &inner.pool_hashes {
                    if pid == &pool_id
                        && same_repo_family(repo_key, &canonical_repo)
                        && ct_eq_32(expected_hash, &presented_hash)
                    {
                        pool_matched = true;
                        break;
                    }
                }
                // Adopting a child makes the caller its parent, so the same
                // monotonic rule as a spawn applies: a contained caller may not
                // take over a less contained child. Checked for the whole pool
                // before anything is reparented.
                if let Some((cid, rec)) = inner.sessions.iter().find(|(_, rec)| {
                    rec.pool_id.as_deref() == Some(pool_id.as_str())
                        && same_repo_family(&rec.repo_path, &canonical_repo)
                        && rec
                            .pool_token_hash
                            .as_ref()
                            .is_some_and(|h| ct_eq_32(h, &presented_hash))
                        && !crate::isolation::policy::can_spawn_child(
                            caller_posture,
                            rec.isolation_posture,
                        )
                }) {
                    return Err(format!(
                        "monotonic isolation violation: session at '{}' posture cannot adopt pool child {cid} at '{}' posture",
                        caller_posture.as_str(),
                        rec.isolation_posture.as_str()
                    ));
                }
                for (cid, rec) in inner.sessions.iter_mut() {
                    if rec.pool_id.as_deref() == Some(pool_id.as_str())
                        && same_repo_family(&rec.repo_path, &canonical_repo)
                        && rec
                            .pool_token_hash
                            .as_ref()
                            .is_some_and(|h| ct_eq_32(h, &presented_hash))
                    {
                        pool_matched = true;
                        if cid != caller.parent_key() {
                            rec.parent_session_id = Some(caller.parent_key().to_owned());
                            adopted.push(cid.clone());
                        }
                    }
                }
                if !pool_matched {
                    return Err(CREDENTIAL_REFUSAL.to_string());
                }
            }
            adopted.sort();
            state.orchestration.notify_changed();
            Ok(json!({
                "ok": true,
                "repo_path": canonical_repo,
                "pool_id": pool_id,
                "adopted_count": adopted.len(),
                "adopted_session_ids": adopted,
            }))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::terminal::{SessionEnded, TerminalLossPayload};
    use std::sync::Arc;

    /// `child_spawn_grid` as a successful spawn sees it: the claim is spent.
    fn spent_grid(
        state: &TerminalSessions,
        caller: &CallerIdentity,
        split: bool,
        rows: Option<u16>,
        cols: Option<u16>,
    ) -> ((u16, u16), Option<(u16, u16)>) {
        let (grid, claim) = child_spawn_grid(state, caller, split, rows, cols);
        (
            grid,
            claim.and_then(|mut claim| {
                claim.spend();
                claim.grid
            }),
        )
    }

    /// A caller's own size outranks the view's report, a child that is not
    /// split ignores it, and a withdrawn report is none. A split child with a
    /// size of its own still occupies a pane, so it spends its entry.
    #[test]
    fn child_spawn_grid_prefers_size_then_split_report_then_parent() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let parent = "term-93002-1";
        state.orchestration.register_test_parent(parent, dir.path());
        state.orchestration.resize(parent, 36, 120);
        let caller = CallerIdentity::Session {
            id: parent.into(),
            posture: crate::isolation::policy::IsolationPosture::Native,
        };
        let grid = |split, rows, cols| spent_grid(&state, &caller, split, rows, cols).0;
        let report = |grids: &[(u16, u16)]| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, u64::MAX)
        };
        assert!(report(&[(30, 50)]));
        assert_eq!(grid(true, None, None), (30, 50));
        assert!(report(&[(30, 50), (20, 40)]));
        assert_eq!(grid(true, Some(10), None), (10, 50));
        assert_eq!(
            grid(true, None, None),
            (20, 40),
            "the child with its own size took the first pane, so the next one is in the second"
        );
        assert!(report(&[(30, 50)]));
        assert_eq!(grid(false, None, None), (36, 120));
        assert_eq!(
            grid(true, None, None),
            (30, 50),
            "a tab child leaves the report for the split one"
        );
        assert!(report(&[]));
        assert_eq!(grid(true, None, None), (36, 120));
        assert!(!state
            .orchestration
            .set_split_child_grids("term-gone", &[], 0));
    }

    /// Two children spawned back to back, before the view has seen the first
    /// one's pane, each start at their own pane's grid: the view reports a
    /// short ordered list and each split child takes one entry. A child the
    /// list no longer covers starts at its parent's grid, not at a taken pane's.
    #[test]
    fn each_split_child_takes_the_next_reported_grid() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let parent = "term-93003-1";
        state.orchestration.register_test_parent(parent, dir.path());
        state.orchestration.resize(parent, 36, 120);
        let caller = CallerIdentity::Session {
            id: parent.into(),
            posture: crate::isolation::policy::IsolationPosture::Native,
        };
        let spawn = || spent_grid(&state, &caller, true, None, None);
        assert!(state.orchestration.set_split_child_grids(
            parent,
            &[(36, 58), (36, 38), (18, 38)],
            0
        ));
        assert_eq!(spawn().0, (36, 58));
        assert_eq!(spawn().0, (36, 38));
        assert_eq!(spawn().0, (18, 38));
        assert_eq!(spawn().0, (36, 120), "the list is spent: the parent's grid");
        // The list is bounded.
        let long: Vec<(u16, u16)> = (1..=40).map(|n| (n, n)).collect();
        assert!(state
            .orchestration
            .set_split_child_grids(parent, &long, u64::MAX));
        let mut count = 0;
        while spawn().1.is_some() {
            count += 1;
        }
        assert_eq!(count, MAX_SPLIT_CHILD_HINTS);
    }

    /// A child that never reached the view gives its place up when its claim is
    /// dropped unspent (a failed spawn, or a failure before the child is
    /// announced), so the next child takes the entry the failed one had; a
    /// spent one keeps its place until the view reports it laid out.
    #[test]
    fn an_unspent_claim_gives_its_place_back_and_a_spent_one_keeps_it() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let parent = "term-93004-1";
        state.orchestration.register_test_parent(parent, dir.path());
        state.orchestration.resize(parent, 36, 120);
        let caller = CallerIdentity::Session {
            id: parent.into(),
            posture: crate::isolation::policy::IsolationPosture::Native,
        };
        let report = |grids: &[(u16, u16)]| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, u64::MAX)
        };
        assert!(report(&[(36, 58), (36, 38), (18, 38)]));
        assert_eq!(spent_grid(&state, &caller, true, None, None).0, (36, 58));
        let (first, claim) = child_spawn_grid(&state, &caller, true, None, None);
        assert_eq!(first, (36, 38));
        drop(claim);
        assert_eq!(
            spent_grid(&state, &caller, true, None, None).0,
            (36, 38),
            "the child that did not start gave its entry back at the front, ahead of the next"
        );
        assert_eq!(spent_grid(&state, &caller, true, None, None).0, (18, 38));
    }

    /// Three split children spawned while a report is in flight: the report was
    /// computed from a layout holding the first child but not the second (its
    /// event is not handled yet), so the entry it lists first is the second
    /// child's pane, which is already taken. The report says how far the view
    /// has laid out (`seen_seq`), the backend drops what it has already taken
    /// beyond that, and the third child starts at its own pane.
    #[test]
    fn a_report_computed_before_a_taken_childs_event_does_not_hand_its_pane_to_the_next_child() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let parent = "term-93006-1";
        state.orchestration.register_test_parent(parent, dir.path());
        state.orchestration.resize(parent, 36, 120);
        let caller = CallerIdentity::Session {
            id: parent.into(),
            posture: crate::isolation::policy::IsolationPosture::Native,
        };
        let take = || {
            let (grid, claim) = child_spawn_grid(&state, &caller, true, None, None);
            let mut claim = claim.expect("an entry");
            claim.spend();
            (grid, claim.seq)
        };
        assert!(state.orchestration.set_split_child_grids(
            parent,
            &[(36, 58), (36, 38), (18, 38)],
            0
        ));
        let (a, a_seq) = take();
        let (b, _) = take();
        assert_eq!((a, b), ((36, 58), (36, 38)));
        // The view has laid out A only: its panes after A are B's, C's, D's.
        assert!(state.orchestration.set_split_child_grids(
            parent,
            &[(36, 38), (18, 38), (12, 38)],
            a_seq
        ));
        assert_eq!(take().0, (18, 38), "C starts at C's pane, not at B's");
        // Once the view has laid out all three, the next report is exact.
        assert!(state
            .orchestration
            .set_split_child_grids(parent, &[(12, 38)], 3));
        assert_eq!(take().0, (12, 38));
        // Everything taken is acknowledged by now, so a report drops nothing.
        assert!(state
            .orchestration
            .set_split_child_grids(parent, &[(10, 10)], 4));
        assert_eq!(take().0, (10, 10));
    }

    /// Two split spawns from one parent run concurrently, and the later one is
    /// announced first: the view has laid out B (seq 2) but not A (seq 1). A
    /// single high-water mark cannot say that, so the report must say which
    /// seqs the view has laid out, and A stays counted as a pane not yet laid
    /// out: the third child starts at its own pane, not at A's.
    #[test]
    fn a_gap_in_the_announced_order_keeps_the_unseen_child_counted() {
        let state = TerminalSessions::default();
        let parent = "term-93020-1";
        let (caller, _dir) = split_parent(&state, parent);
        let (_, claim_a) = child_spawn_grid(&state, &caller, true, None, None);
        let mut claim_a = claim_a.expect("a claim");
        let (_, b_seq) = take_split(&state, &caller);
        assert_eq!((claim_a.seq, b_seq), (1, 2));
        assert!(state.orchestration.set_split_child_grids_seen(
            parent,
            &[(30, 30), (31, 31)],
            0,
            &[b_seq]
        ));
        claim_a.spend();
        assert_eq!(
            take_split(&state, &caller).0,
            (31, 31),
            "A is not laid out: its pane is the report's first, so C starts at the second"
        );
    }

    /// A split-child take as a successful spawn sees it: the grid and the
    /// sequence number the child announces (spent, so it is not given back).
    fn take_split(state: &TerminalSessions, caller: &CallerIdentity) -> ((u16, u16), u64) {
        let (grid, claim) = child_spawn_grid(state, caller, true, None, None);
        let seq = claim.map_or(0, |mut claim| {
            claim.spend();
            claim.seq
        });
        (grid, seq)
    }

    fn split_parent(state: &TerminalSessions, name: &str) -> (CallerIdentity, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        state.orchestration.register_test_parent(name, dir.path());
        state.orchestration.resize(name, 36, 120);
        (
            CallerIdentity::Session {
                id: name.into(),
                posture: crate::isolation::policy::IsolationPosture::Native,
            },
            dir,
        )
    }

    /// A report that lands while a spawn is still in flight counts that child
    /// as not laid out (the view cannot know its seq yet). If the spawn then
    /// fails, the child is never laid out, so the report's first entry is the
    /// pane the next child takes, not the second: the slot is not lost.
    #[test]
    fn a_report_during_an_in_flight_spawn_that_then_fails_does_not_lose_its_slot() {
        let state = TerminalSessions::default();
        let parent = "term-93010-1";
        let (caller, _dir) = split_parent(&state, parent);
        let set = |grids: &[(u16, u16)], seen| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, seen)
        };
        assert!(set(&[(10, 10), (11, 11), (12, 12)], 0));
        let (grid, claim) = child_spawn_grid(&state, &caller, true, None, None);
        assert_eq!(grid, (10, 10));
        let seq = claim.as_ref().expect("a claim").seq;
        // Computed before the in-flight child existed, so the view cannot have seen `seq`.
        assert!(set(&[(20, 20), (21, 21), (22, 22)], seq - 1));
        drop(claim);
        assert_eq!(
            take_split(&state, &caller).0,
            (20, 20),
            "the child that failed laid nothing out"
        );
        assert_eq!(take_split(&state, &caller).0, (21, 21));
    }

    /// The report holds at most three grids, but the view splits more
    /// children than that. A child past the list still takes a place in the
    /// view's layout, so the report that counts the ones before it must also
    /// count it: the child after it starts at its own pane, not the one before.
    #[test]
    fn a_child_past_the_reported_list_is_counted_by_the_next_report() {
        let state = TerminalSessions::default();
        let parent = "term-93011-1";
        let (caller, _dir) = split_parent(&state, parent);
        let set = |grids: &[(u16, u16)], seen| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, seen)
        };
        assert!(set(&[(36, 58), (36, 38), (18, 38)], 0));
        let seqs: Vec<u64> = (0..3).map(|_| take_split(&state, &caller).1).collect();
        let (fourth, fourth_seq) = take_split(&state, &caller);
        assert_eq!(fourth, (36, 120), "the list is spent: the parent's grid");
        assert!(
            fourth_seq > seqs[2],
            "a child past the list still has a sequence number to announce"
        );
        // The view has laid out three children, not the fourth.
        assert!(set(&[(12, 38), (9, 38), (7, 38)], seqs[2]));
        assert_eq!(
            take_split(&state, &caller).0,
            (9, 38),
            "the fifth child starts at the fifth pane"
        );
    }

    /// A taken entry whose spawn failed is dropped from what reports count,
    /// even when the report that follows it was computed before the spawn.
    #[test]
    fn a_failed_spawn_is_not_counted_by_a_later_report() {
        let state = TerminalSessions::default();
        let parent = "term-93012-1";
        let (caller, _dir) = split_parent(&state, parent);
        let set = |grids: &[(u16, u16)], seen| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, seen)
        };
        assert!(set(&[(10, 10), (11, 11)], 0));
        drop(child_spawn_grid(&state, &caller, true, None, None).1);
        assert!(set(&[(20, 20), (21, 21)], 0));
        assert_eq!(take_split(&state, &caller).0, (20, 20));
    }

    /// A child whose event the view never reports laid out (the event was lost,
    /// or the view reloaded and counts from zero again) stops being counted
    /// after `SPLIT_GRID_UNSEEN_TTL`, or every later report would skip a pane
    /// for it for good. One still spawning is never aged out.
    #[test]
    fn an_announced_child_the_view_never_reports_is_counted_only_for_the_ttl() {
        let state = TerminalSessions::default();
        let parent = "term-93013-1";
        let (caller, _dir) = split_parent(&state, parent);
        let set = |grids: &[(u16, u16)], seen| {
            state
                .orchestration
                .set_split_child_grids(parent, grids, seen)
        };
        let grids = [(20, 20), (21, 21)];
        assert!(set(&grids, 0));
        assert_eq!(take_split(&state, &caller).0, (20, 20));
        let in_flight = child_spawn_grid(&state, &caller, true, None, None);
        assert_eq!(in_flight.0, (21, 21));
        assert!(set(&grids, 0));
        assert_eq!(
            spent_grid(&state, &caller, true, None, None).1,
            None,
            "inside the TTL both children are counted: the list has nothing left"
        );
        let old = Instant::now()
            .checked_sub(SPLIT_GRID_UNSEEN_TTL + Duration::from_secs(1))
            .expect("the clock has run for longer than the TTL");
        for unseen in &mut state
            .orchestration
            .lock()
            .sessions
            .get_mut(parent)
            .unwrap()
            .split_grid_unseen
        {
            if unseen.announced_at.is_some() {
                unseen.announced_at = Some(old);
            }
        }
        assert!(set(&grids, 0));
        assert_eq!(
            take_split(&state, &caller).0,
            (21, 21),
            "the announced children are no longer counted; the one still spawning is"
        );
        drop(in_flight);
    }

    /// The view sends nothing after a child event when its new layout has no
    /// grid to report (every pane is taken), so the backend's list is still the
    /// old one. The child's pane is taken however long that lasts: with no
    /// report in between, the TTL does not hand its grid to the next child.
    #[test]
    fn a_taken_slot_is_not_handed_out_again_when_no_report_follows() {
        let state = TerminalSessions::default();
        let parent = "term-93015-1";
        let (caller, _dir) = split_parent(&state, parent);
        assert!(state
            .orchestration
            .set_split_child_grids(parent, &[(20, 20)], 0));
        assert_eq!(take_split(&state, &caller).0, (20, 20));
        let old = Instant::now()
            .checked_sub(SPLIT_GRID_UNSEEN_TTL + Duration::from_secs(1))
            .expect("the clock has run for longer than the TTL");
        for unseen in &mut state
            .orchestration
            .lock()
            .sessions
            .get_mut(parent)
            .unwrap()
            .split_grid_unseen
        {
            unseen.announced_at = Some(old);
        }
        assert_eq!(
            take_split(&state, &caller).0,
            (36, 120),
            "the only grid reported is the first child's; the next child starts at its parent's"
        );
    }

    /// What a session counts as not laid out is bounded; the oldest go first.
    #[test]
    fn the_children_a_session_counts_as_not_laid_out_are_bounded() {
        let state = TerminalSessions::default();
        let parent = "term-93014-1";
        let (caller, _dir) = split_parent(&state, parent);
        let held: Vec<_> = (0..MAX_SPLIT_GRID_UNSEEN + 10)
            .map(|_| child_spawn_grid(&state, &caller, true, None, None).1)
            .collect();
        let inner = state.orchestration.lock();
        let unseen = &inner.sessions.get(parent).unwrap().split_grid_unseen;
        assert_eq!(unseen.len(), MAX_SPLIT_GRID_UNSEEN);
        assert_eq!(unseen[0].seq, 11, "the ten oldest were forgotten");
        drop(inner);
        drop(held);
    }

    #[test]
    fn mavi_owner_key_accepts_only_canonical_uuid_thread_keys() {
        let key = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let owner = mavi_owner_key(key).expect("uuid thread key");
        assert_eq!(owner, format!("ext-mavi-{key}"));
        assert!(owner.len() <= 64);
        assert!(is_valid_external_caller_id(&owner));
        assert_eq!(mavi_thread_of_owner(&owner), Some(key));
        // Upper case folds to one spelling per thread.
        assert_eq!(mavi_owner_key(&key.to_ascii_uppercase()), Some(owner));
        for bad in [
            "",
            "t1795634163229abc",
            "0f8e2b9a1c3d4e5f8a6b7c8d9e0f1a2b",
            "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2",
            "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2bb",
            "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2g",
            "../../../../etc/passwd-0000-0000-0000",
        ] {
            assert_eq!(mavi_owner_key(bad), None, "{bad:?}");
        }
        for not_mavi in [
            "ext-1234",
            "mcp-99",
            "ext-mavi-",
            "ext-mavi-not-a-uuid",
            "ext-mavi-0F8E2B9A-1C3D-4E5F-8A6B-7C8D9E0F1A2B",
            "term-1-ab",
        ] {
            assert_eq!(mavi_thread_of_owner(not_mavi), None, "{not_mavi:?}");
        }
    }

    #[derive(Default)]
    struct RecordingEvents;

    impl SessionEvents for RecordingEvents {
        fn loss(&self, _payload: TerminalLossPayload) {}
        fn exit(&self, _ended: SessionEnded) {}
        fn notice(&self, _notice: crate::alerts::Notice) {}
        fn scan_drops(&self, _dropped: u64) {}
    }

    #[derive(Default)]
    pub(crate) struct TestUiSink {
        pub(crate) spawned: Mutex<Vec<TerminalChildSpawnedPayload>>,
        pub(crate) closed: Mutex<Vec<TerminalChildClosedPayload>>,
        pub(crate) opened: Mutex<Vec<TerminalOpenFileRequestPayload>>,
        pub(crate) beyond: Mutex<Vec<crate::agent_start::Beyond>>,
    }

    impl OrchestrateUiSink for TestUiSink {
        fn child_spawned(&self, payload: TerminalChildSpawnedPayload) {
            self.spawned.lock().unwrap().push(payload);
        }

        fn child_closed(&self, payload: TerminalChildClosedPayload) {
            self.closed.lock().unwrap().push(payload);
        }

        fn open_file_requested(&self, payload: TerminalOpenFileRequestPayload) {
            self.opened.lock().unwrap().push(payload);
        }

        fn started_beyond_caller(&self, start: &crate::agent_start::Beyond) {
            self.beyond.lock().unwrap().push(start.clone());
        }

        fn session_events(&self, _state: &TerminalSessions) -> Arc<dyn SessionEvents> {
            Arc::new(RecordingEvents)
        }
    }

    struct TrustedTestRepo {
        _dir: tempfile::TempDir,
        canonical: String,
    }

    impl Drop for TrustedTestRepo {
        fn drop(&mut self) {
            let _ = crate::repository_trust::revoke(&self.canonical);
        }
    }

    fn init_trusted_repo() -> (TrustedTestRepo, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().to_string_lossy().into_owned();
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .args(["init", "-q", &path])
            .output_locked()
            .expect("git init");
        assert!(out.status.success());
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
        crate::test_support::trust_repo(dir.path());
        let canonical = std::fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        (
            TrustedTestRepo {
                _dir: dir,
                canonical: canonical.clone(),
            },
            canonical,
        )
    }

    #[test]
    fn session_tokens_are_unique_prefixed_hex_and_scrubbed_from_reads() {
        let a = mint_session_token().expect("token a");
        let b = mint_session_token().expect("token b");
        assert_ne!(a, b);
        assert!(is_well_formed_token(&a));
        assert!(is_well_formed_token(&b));
        assert!(ct_eq_32(&hash_token(&a).unwrap(), &hash_token(&a).unwrap()));
        assert!(!ct_eq_32(
            &hash_token(&a).unwrap(),
            &hash_token(&b).unwrap()
        ));

        let sample = format!(
            "TOKEN={a}\nbare_token={b}\nplain {a} inline\nANTHROPIC_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\nAuthorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.secret"
        );
        let scrubbed = scrub_screen_text(&sample);
        assert!(!scrubbed.contains(&a), "leaked session token a: {scrubbed}");
        assert!(!scrubbed.contains(&b), "leaked session token b: {scrubbed}");
        assert!(
            !scrubbed.contains("sk-ant-api03"),
            "leaked anthropic key: {scrubbed}"
        );
        assert!(
            !scrubbed.contains("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"),
            "leaked bearer token: {scrubbed}"
        );
        assert!(scrubbed.contains("<redacted>"), "scrubbed: {scrubbed}");
    }

    /// A person's own shell always opens. One an agent opens is a launch like
    /// any other, or the machine check is a `launcher: "shell"` away from
    /// being skipped.
    #[cfg(unix)]
    #[test]
    fn a_shell_an_agent_opens_is_refused_under_pressure() {
        use crate::sysload::{inject_governor, GovernorInput, Level};
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90011-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let open_shell = || {
            execute(
                &state,
                &ui,
                OrchestrateCall::Spawn {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    launcher: Some("shell".into()),
                    cwd: None,
                    command: None,
                    prompt: None,
                    title: None,
                    split: None,
                    rows: Some(24),
                    cols: Some(80),
                    agent: None,
                    name: None,
                    labels: None,
                    outlive_parent: None,
                    isolate_worktree: None,
                    worktree_branch: None,
                    pool_id: None,
                    claimed_files: None,
                    claimed_symbols: None,
                    // Skips the preflight, which would defer first, as an
                    // agent can: the launch check itself has to refuse.
                    force: Some(true),
                },
            )
        };
        let pressed = inject_governor(GovernorInput::test_pressure(Level::Critical));
        let refusal = open_shell().unwrap_err();
        assert!(refusal.contains("Agent launch refused (pty_spawn)"));
        drop(pressed);

        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));
        let opened = open_shell().expect("admitted once the pressure clears");
        let child = opened["child_session_id"].as_str().unwrap();
        crate::terminal::kill_session(&state, child, crate::terminal::KillOrigin::Unspecified)
            .unwrap();
    }

    #[test]
    fn option_a_lineage_blocks_user_shells_self_siblings_and_bad_tokens() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();

        // Spawn a genuine user-opened shell (`orchestrated = None`).
        let user_shell = spawn_at_with_isolation(
            &state,
            Place::Repo {
                repo_path: repo.clone(),
                start_dir: None,
            },
            24,
            80,
            None,
            None,
            None,
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            None,
            crate::terminal::session_ledger::SpawnHints::default(),
            None,
        )
        .expect("user shell");

        let parent_a = "term-90001-1";
        let token_a = state
            .orchestration
            .register_test_parent(parent_a, Path::new(&repo));
        let parent_b = "term-90001-2";
        let token_b = state
            .orchestration
            .register_test_parent(parent_b, Path::new(&repo));

        // Wrong token is refused uniformly.
        let bad_tok = mint_session_token().unwrap();
        let err = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(bad_tok),
                external_caller_id: None,
                include_repo_shells: None,
                label: None,
            },
        )
        .unwrap_err();
        assert_eq!(err, CREDENTIAL_REFUSAL);

        // Parent A spawns a child.
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("worker-a".into()),
                split: Some(true),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("parent_a spawns child");
        let child_a = spawned["child_session_id"].as_str().unwrap().to_string();

        // `List` for parent A sees ONLY child_a, never user_shell.
        let list_a = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a.clone()),
                external_caller_id: None,
                include_repo_shells: None,
                label: None,
            },
        )
        .expect("list_a");
        assert_eq!(list_a["total"], 1);
        assert_eq!(list_a["children"][0]["child_session_id"], child_a);

        // Parent A CANNOT read, wait, or send to the user's shell, nor to itself.
        for forbidden in [user_shell.id.as_str(), parent_a, "term-90001-dead"] {
            let read_err = execute(
                &state,
                &ui,
                OrchestrateCall::Read {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent_a.into()),
                    caller_token: Some(token_a.clone()),
                    external_caller_id: None,
                    child_session_id: forbidden.into(),
                    max_lines: None,
                    offset_lines: None,
                    grep: None,
                    last_command_only: None,
                },
            )
            .unwrap_err();
            assert_eq!(read_err, LINEAGE_REFUSAL, "target {forbidden}");

            let send_err = execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent_a.into()),
                    caller_token: Some(token_a.clone()),
                    external_caller_id: None,
                    child_session_id: forbidden.into(),
                    input: "echo nope".into(),
                    append_newline: Some(true),
                    submit: None,
                    key: None,
                    if_idle: None,
                    allow_raw_multiline: None,
                },
            )
            .unwrap_err();
            assert_eq!(send_err, LINEAGE_REFUSAL, "target {forbidden}");
        }

        // Parent B CANNOT read or send to Parent A's child (identical refusal, no oracle).
        let cross_err = execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_b.into()),
                caller_token: Some(token_b),
                external_caller_id: None,
                child_session_id: child_a.clone(),
                max_lines: None,
                offset_lines: None,
                grep: None,
                last_command_only: None,
            },
        )
        .unwrap_err();
        assert_eq!(cross_err, LINEAGE_REFUSAL);

        // Revoking Parent A on exit immediately invalidates its token.
        state.orchestration.mark_ended(parent_a, Some(0));
        let revoked_err = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo,
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a),
                external_caller_id: None,
                include_repo_shells: None,
                label: None,
            },
        )
        .unwrap_err();
        assert_eq!(revoked_err, CREDENTIAL_REFUSAL);

        let _ = crate::terminal::kill_session(&state, &user_shell.id, KillOrigin::Unspecified);
        let _ = crate::terminal::kill_session(&state, &child_a, KillOrigin::Unspecified);
    }

    /// `tools.json` as `text` for as long as the binding lives.
    fn with_settings(
        dir: &tempfile::TempDir,
        text: &str,
    ) -> crate::test_support::env::EnvBinding<'static> {
        let path = dir.path().join("tools.json");
        std::fs::write(&path, text).unwrap();
        let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
            .set(crate::tool_config::TOOL_CONFIG_ENV, &path)
            .invalidating(crate::tool_config::invalidate_cache);
        crate::tool_config::invalidate_cache();
        env
    }

    fn mode_of(options: &Option<AgentLaunchOptions>) -> Option<&str> {
        options.as_ref().and_then(|options| options.mode.as_deref())
    }

    fn asked_for(mode: &str) -> Option<AgentLaunchOptions> {
        Some(AgentLaunchOptions {
            mode: Some(mode.into()),
            ..Default::default()
        })
    }

    #[test]
    fn a_child_agent_is_held_to_its_caller_unless_the_person_turned_that_off() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90003-1";
        state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        state
            .orchestration
            .set_session_launch_mode(parent, Some("inspect".into()));
        let caller = CallerIdentity::Session {
            id: parent.into(),
            posture: crate::isolation::policy::IsolationPosture::Native,
        };
        let settings = tempfile::tempdir().unwrap();
        let decide = |caller: &CallerIdentity, launcher: &str, mode: Option<&str>| {
            let mut agent = mode.and_then(asked_for);
            decide_child_start(&state, &ui, caller, &repo, Some(launcher), &mut agent)
                .map(|beyond| (mode_of(&agent).map(str::to_owned), beyond))
        };

        {
            let _env = with_settings(
                &settings,
                r#"{"version":1,"agent_starts":{"hold_to_caller":false}}"#,
            );
            let (mode, beyond) = decide(&caller, "claude", Some("edit")).unwrap();
            assert_eq!(mode.as_deref(), Some("edit"));
            assert_eq!(beyond.unwrap().caller_mode, "inspect");
            // The mode a child gets when none is named is still more than plan mode.
            let (mode, beyond) = decide(&caller, "claude", None).unwrap();
            assert_eq!(mode, None, "left to the launch");
            assert_eq!(beyond.unwrap().mode, "ask");
            // A caller with no terminal of its own starts it too, and is told of.
            let outside = CallerIdentity::External("mcp-123".into());
            let (mode, beyond) = decide(&outside, "claude", Some("edit")).unwrap();
            assert_eq!(mode.as_deref(), Some("edit"));
            assert!(!beyond.unwrap().caller_known);
            assert_eq!(decide(&outside, "claude", None).unwrap(), (None, None));
        }

        // Nothing set: held.
        let _env = with_settings(&settings, r#"{"version":1}"#);
        let refused = decide(&caller, "claude", Some("edit")).unwrap_err();
        assert!(refused.contains("'inspect' at most"), "{refused}");
        assert_eq!(
            decide(&caller, "claude", None).unwrap(),
            (Some("inspect".into()), None)
        );
        // It takes no mode, so it cannot be started in a smaller one.
        assert!(decide(&caller, "manvi", None).is_err());
        assert_eq!(decide(&caller, "shell", None).unwrap(), (None, None));
        // A caller with no terminal of its own counts as ask.
        let outside = CallerIdentity::External("mcp-123".into());
        assert!(decide(&outside, "claude", Some("edit")).is_err());
        assert_eq!(decide(&outside, "claude", None).unwrap().1, None);
        // A mode nobody knows is refused where the arguments are built, as before.
        assert_eq!(
            decide(&caller, "claude", Some("sudo")).unwrap(),
            (Some("sudo".into()), None)
        );
    }

    #[test]
    fn a_held_child_agent_is_refused_before_anything_is_started() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90004-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let settings = tempfile::tempdir().unwrap();
        let _env = with_settings(
            &settings,
            r#"{"version":1,"agent_starts":{"hold_to_caller":true}}"#,
        );
        let call: OrchestrateCall = serde_json::from_value(serde_json::json!({
            "op": "spawn",
            "repo_path": repo,
            "caller_session_id": parent,
            "caller_token": token,
            "launcher": "claude",
            "agent": { "mode": "preapproved" },
            "isolate_worktree": true,
            "worktree_branch": "feat/held",
        }))
        .expect("a spawn call");
        // The parent has no recorded mode, so it counts as ask.
        let refused = execute(&state, &ui, call).unwrap_err();
        assert!(
            refused.starts_with(crate::agent_start::DENIED) && refused.contains("'ask' at most"),
            "{refused}"
        );
        assert!(ui.spawned.lock().unwrap().is_empty());
        assert_eq!(state.orchestration.lock().sessions.len(), 1);
        let branch =
            crate::engine::git_cli::git_text(Path::new(&repo), &["branch", "--list", "feat/held"]);
        assert!(!branch.unwrap_or_default().contains("feat/held"));
    }

    /// The host that keeps a terminal over a restart does not keep its mode; the
    /// ledger row does, for as long as the session runs.
    #[cfg(unix)]
    #[test]
    fn the_mode_of_a_session_taken_back_after_a_restart_comes_from_the_ledger() {
        use crate::terminal::session_identity::Launcher;
        use crate::terminal::session_ledger::SpawnHints;
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let bin = tempfile::tempdir().unwrap();
        let tab = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "claude"),
            SpawnHints {
                launcher: Some(Launcher::Claude),
                mode: Some("inspect".into()),
                ..Default::default()
            },
            None,
        );
        let expected = crate::agent_start::Caller::session("claude", Some("inspect".into()));
        assert_eq!(session_caller(&state, &tab.id), expected);
        state.orchestration.set_session_launch_mode(&tab.id, None);
        assert_eq!(session_caller(&state, &tab.id), expected);
        let _ = crate::terminal::kill_session(&state, &tab.id, KillOrigin::Unspecified);
    }

    #[test]
    fn command_gate_and_escape_filter_guard_child_spawn_and_send() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90002-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));

        let unsafe_signal = "pkill -t ttys000 sleep".to_string();
        let refused_spawn = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: Some(unsafe_signal.clone()),
                prompt: None,
                title: None,
                split: Some(true),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        );
        assert!(
            refused_spawn.is_err(),
            "signal_guard must refuse terminal-wide pkill in Spawn: {refused_spawn:?}"
        );

        let child = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("clean child spawn")["child_session_id"]
            .as_str()
            .unwrap()
            .to_string();

        // So that what is refused below is refused for what it says.
        wait_for_line(&state, &child);

        // Signal attack via Send is also refused before touching the PTY.
        let refused_send = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: unsafe_signal,
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        );
        assert!(refused_send.is_err(), "{refused_send:?}");

        // Escape sequence and Ctrl+Z suspend injection are refused.
        for raw in ["echo hi\x1b]7501;done\x07", "sleep 5\x1a"] {
            let err = execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: child.clone(),
                    input: raw.into(),
                    append_newline: Some(true),
                    submit: None,
                    key: None,
                    if_idle: None,
                    allow_raw_multiline: None,
                },
            );
            assert!(err.is_err(), "expected refusal for {raw:?}: {err:?}");
        }

        // OpenFile enforces repository sandbox boundaries.
        let open_ok = execute(
            &state,
            &ui,
            OrchestrateCall::OpenFile {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                path: "src/main.rs".into(),
                line: Some(1),
                column: Some(4),
            },
        )
        .expect("open existing repo file");
        assert_eq!(open_ok["path"], "src/main.rs");
        assert_eq!(ui.opened.lock().unwrap().len(), 1);

        let traversal = execute(
            &state,
            &ui,
            OrchestrateCall::OpenFile {
                repo_path: repo,
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                path: "../outside.txt".into(),
                line: None,
                column: None,
            },
        );
        assert!(traversal.is_err(), "{traversal:?}");

        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// Runs `body` with a throwaway home whose `bash` start-up file is
    /// `profile`: the shells this thread starts meanwhile are that `bash` in
    /// that home. No other test's shell sees either.
    #[cfg(unix)]
    fn with_start_up_file<T>(profile: &str, body: impl FnOnce(&Path) -> T) -> T {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::terminal::START_UP_AS.set(None);
            }
        }
        let home = tempfile::tempdir().expect("home");
        std::fs::write(home.path().join(".bash_profile"), profile).expect("profile");
        let _restore = Restore;
        crate::terminal::START_UP_AS.set(Some((
            "/bin/bash".to_owned(),
            home.path().to_str().expect("a UTF-8 home").to_owned(),
        )));
        body(home.path())
    }

    /// [`shell_spawn`] without the first command.
    #[cfg(unix)]
    fn idle_shell_spawn(repo: &str, token: &str) -> OrchestrateCall {
        let mut call = shell_spawn(repo, token, "");
        if let OrchestrateCall::Spawn { command, .. } = &mut call {
            *command = None;
        }
        call
    }

    #[cfg(unix)]
    fn send_line(
        state: &TerminalSessions,
        repo: &str,
        token: &str,
        child: &str,
        input: &str,
    ) -> Result<serde_json::Value, String> {
        execute(
            state,
            &TestUiSink::default(),
            OrchestrateCall::Send {
                repo_path: repo.into(),
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token.into()),
                external_caller_id: None,
                child_session_id: child.into(),
                input: input.into(),
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
    }

    #[cfg(unix)]
    #[test]
    fn a_send_right_after_the_start_waits_for_the_first_prompt() {
        with_start_up_file("sleep 1\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            send_line(&state, &repo, &token, &child, "echo ready").expect("sent at the prompt");
            let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_question_from_a_start_up_file_is_not_a_prompt_and_nothing_answers_it() {
        // It asks with the shell's own `read`, so the shell is at its line all
        // along, and it prints what a prompt's mark looks like.
        let profile = concat!(
            "printf '\\033]133;A\\007$ '\n",
            "printf 'Update now? [y/N] '\n",
            "read -r answer\n",
            "printf '%s' \"$answer\" > \"$HOME/answer\"\n",
        );
        with_start_up_file(profile, |home| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            // The first waits its time out, the next does not wait.
            for _ in 0..2 {
                let err = send_line(&state, &repo, &token, &child, "echo y").unwrap_err();
                assert!(err.contains("has not shown its first prompt"), "{err}");
                assert!(!home.join("answer").exists(), "something was typed");
            }
            write_input_with_origin(&state, &child, b"n\r", InputOrigin::Human).expect("typed");
            assert!(
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    send_line(&state, &repo, &token, &child, "echo after").is_ok()
                }),
                "the prompt that follows the answer is taken"
            );
            assert_eq!(std::fs::read_to_string(home.join("answer")).unwrap(), "n");
            let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_question_from_a_persons_prompt_command_is_asked_before_the_prompt_is_reported() {
        let profile = concat!(
            "PROMPT_COMMAND='if [[ -z \"${asked:-}\" ]]; then asked=1; ",
            "read -r -p \"Update now? \" answer; ",
            "printf \"%s\" \"$answer\" > \"$HOME/answer\"; fi'\n",
        );
        with_start_up_file(profile, |home| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            let err = send_line(&state, &repo, &token, &child, "echo y").unwrap_err();
            assert!(err.contains("has not shown its first prompt"), "{err}");
            assert!(!home.join("answer").exists(), "something was typed");
            write_input_with_origin(&state, &child, b"n\r", InputOrigin::Human).expect("typed");
            assert!(
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    send_line(&state, &repo, &token, &child, "echo after").is_ok()
                }),
                "the prompt that follows the answer is taken"
            );
            assert_eq!(std::fs::read_to_string(home.join("answer")).unwrap(), "n");
            let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn output_after_the_first_prompt_cannot_close_the_shell_again() {
        with_start_up_file("", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            // Printed from the background, so that no prompt follows it.
            send_line(
                &state,
                &repo,
                &token,
                &child,
                "(sleep 1; printf '\\033]6973;prompt;other\\007') &",
            )
            .expect("sent at the prompt");
            assert!(
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    let _ = settle_screen(&state, &child, Duration::ZERO);
                    let inner = state.orchestration.lock();
                    let tel = inner.sessions[&child].telemetry.0.lock().unwrap();
                    tel.prompt_key.as_deref() == Some("other")
                }),
                "the stray report never arrived"
            );
            assert!(
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    send_line(&state, &repo, &token, &child, "echo after").is_ok()
                }),
                "the shell was closed again"
            );
            let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
        });
    }

    /// A slow shell and a long `timeout_ms` together would outlast the MCP
    /// call, whose own time-out answer does not name the child.
    #[test]
    fn an_exec_that_starts_its_shell_answers_within_the_mcp_call() {
        let budget = Duration::from_millis(crate::mcp::DEFAULT_CALL_BUDGET_MS);
        for spent in [Duration::ZERO, NEW_SHELL_WAIT, NEW_SHELL_WAIT * 2] {
            let left = new_shell_timeout_ms(Some(MAX_WAIT_TIMEOUT_MS), spent);
            let total = spent + Duration::from_millis(left);
            assert!(total + Duration::from_secs(5) <= budget, "{total:?}");
        }
        // What was asked for is kept where it fits.
        assert_eq!(new_shell_timeout_ms(Some(25_000), NEW_SHELL_WAIT), 25_000);
        assert_eq!(
            new_shell_timeout_ms(None, NEW_SHELL_WAIT),
            DEFAULT_WAIT_TIMEOUT_MS
        );
        assert_eq!(new_shell_timeout_ms(Some(5), Duration::MAX), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_exec_right_after_the_start_waits_for_the_first_prompt() {
        with_start_up_file("sleep 1\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            let call = OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: Some(child.clone()),
                cwd: None,
                command: "echo ready".into(),
                timeout_ms: Some(30_000),
                pattern: None,
                keep_open: Some(true),
                split: None,
                title: None,
                max_lines: None,
            };
            assert_eq!(
                call.reply_deadline(),
                Duration::from_secs(35) + FIRST_PROMPT_WAIT
            );
            execute(&state, &ui, call).expect("typed at the prompt");
            let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
        });
    }

    #[cfg(unix)]
    fn exec_in_a_new_shell(repo: &str, token: &str, command: &str) -> OrchestrateCall {
        OrchestrateCall::Exec {
            repo_path: repo.into(),
            caller_session_id: Some("term-100-a".into()),
            caller_token: Some(token.into()),
            external_caller_id: None,
            child_session_id: None,
            cwd: None,
            command: command.into(),
            timeout_ms: Some(30_000),
            pattern: None,
            keep_open: Some(true),
            split: None,
            title: None,
            max_lines: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_exec_that_starts_a_shell_does_not_answer_its_start_up_files_question() {
        let profile = concat!(
            "printf 'Update now? [y/N] '\n",
            "read -r answer\n",
            "printf '%s' \"$answer\" > \"$HOME/answer\"\n",
        );
        with_start_up_file(profile, |home| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let call = exec_in_a_new_shell(&repo, &token, "echo ready");
            assert_eq!(
                call.reply_deadline(),
                Duration::from_secs(35) + NEW_SHELL_WAIT
            );
            let err = execute(&state, &ui, call).expect_err("the question is not answered");
            assert_eq!(err, NEW_SHELL_NO_PROMPT);
            assert!(!home.join("answer").exists(), "something was typed");
            assert_command_not_written(&repo, "exec", "echo ready");
            let left: Vec<String> = {
                let inner = state.orchestration.lock();
                inner
                    .sessions
                    .iter()
                    .filter(|(_, rec)| rec.startup.is_some() && !rec.ended)
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            assert!(
                left.is_empty(),
                "the shell nobody can name is open: {left:?}"
            );
        });
    }

    /// A contained shell runs behind its container's client, so it is never seen
    /// at its line.
    #[cfg(unix)]
    #[test]
    fn a_new_contained_shell_is_typed_into_without_being_seen_at_its_line() {
        with_start_up_file("", |_home| {
            struct Contained;
            impl Drop for Contained {
                fn drop(&mut self) {
                    AS_CONTAINED.with(|on| on.set(false));
                }
            }
            AS_CONTAINED.with(|on| on.set(true));
            let _contained = Contained;
            let _never = ShellsAtLine::answer(false);
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let started = Instant::now();
            let ran = execute(
                &state,
                &ui,
                exec_in_a_new_shell(&repo, &token, "echo it-ran"),
            )
            .expect("the command runs");
            assert_eq!(ran["exit_code"], 0, "{ran}");
            assert!(ran.to_string().contains("it-ran"), "{ran}");
            // It would run in the end even so: this thread's answer about the
            // line does not reach the thread that types.
            assert!(
                started.elapsed() < NEW_SHELL_WAIT,
                "waited for a prompt that is never seen"
            );
            let spawned = execute(&state, &ui, shell_spawn(&repo, &token, "echo hi")).unwrap();
            assert_eq!(spawned["command_sent"], true, "{spawned}");
            for child in [&ran, &spawned] {
                let child = child["child_session_id"].as_str().unwrap();
                let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_spawns_command_does_not_answer_its_start_up_files_question() {
        let profile = concat!(
            "printf 'Update now? [y/N] '\n",
            "read -r answer\n",
            "printf '%s' \"$answer\" > \"$HOME/answer\"\n",
        );
        with_start_up_file(profile, |home| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let call = shell_spawn(&repo, &token, "echo ran > ran.txt");
            assert_eq!(
                call.reply_deadline(),
                Duration::from_secs(12) + NEW_SHELL_WAIT
            );
            let spawned = execute(&state, &ui, call).expect("the shell is there");
            assert_eq!(spawned["command_sent"], false, "{spawned}");
            assert!(
                spawned["command_error"]
                    .as_str()
                    .is_some_and(|why| why.contains("was not typed")),
                "{spawned}"
            );
            assert!(!home.join("answer").exists(), "something was typed");
            assert_command_not_written(&repo, "spawn", "echo ran > ran.txt");
            let child = spawned["child_session_id"].as_str().unwrap();
            assert!(!state.orchestration.lock().sessions[child].ended);
            let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_ends_before_its_prompt_is_not_said_to_be_open() {
        with_start_up_file("exit 3\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let call = shell_spawn(&repo, &token, "echo ran > ran.txt");
            let spawned = execute(&state, &ui, call).expect("the shell was started");
            assert_eq!(spawned["command_sent"], false, "{spawned}");
            let why = spawned["command_error"].as_str().unwrap_or_default();
            assert!(why.contains("the shell ended"), "{spawned}");
            assert!(!why.contains("left open"), "{spawned}");
            assert!(!Path::new(&repo).join("ran.txt").exists());
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_spawns_command_runs_once_a_slow_shell_is_at_its_prompt() {
        with_start_up_file("sleep 2\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let call = shell_spawn(&repo, &token, "echo ran > ran.txt");
            let spawned = execute(&state, &ui, call).expect("spawned");
            assert_eq!(spawned["command_sent"], true, "{spawned}");
            assert!(spawned["command_error"].is_null(), "{spawned}");
            assert!(
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    Path::new(&repo).join("ran.txt").exists()
                }),
                "the command never ran"
            );
            let child = spawned["child_session_id"].as_str().unwrap();
            let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_new_shell_is_only_said_to_be_closed_when_it_was() {
        with_start_up_file("", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let parent = "term-100-a";
            let token = state
                .orchestration
                .register_test_parent(parent, Path::new(&repo));
            let spawned = execute(&state, &ui, idle_shell_spawn(&repo, &token)).unwrap();
            let child = spawned["child_session_id"].as_str().unwrap().to_owned();
            let open = || !state.orchestration.lock().sessions[&child].ended;

            // Another terminal's key: the close is refused.
            let kept = give_up_new_shell(&state, &ui, "term-100-b", &child, &repo, "no", true);
            assert!(open() && kept.contains("waylode_terminal_list"), "{kept}");
            assert!(kept.contains("could not be closed"), "{kept}");

            // A failed write, in a shell a person has used.
            write_input_with_origin(&state, &child, b"n", InputOrigin::Human).unwrap();
            let used = give_up_new_shell(&state, &ui, parent, &child, &repo, "full", false);
            assert!(open() && used.contains("waylode_terminal_list"), "{used}");
            assert!(used.contains("may not have run"), "{used}");

            state
                .orchestration
                .lock()
                .sessions
                .get_mut(&child)
                .unwrap()
                .last_human_input_ms = None;
            let closed = give_up_new_shell(&state, &ui, parent, &child, &repo, "full", false);
            assert!(!open(), "{closed}");
            assert!(closed.ends_with("the new shell was closed"), "{closed}");
        });
    }

    #[cfg(unix)]
    #[test]
    fn an_exec_that_starts_a_slow_shell_waits_for_it_and_runs() {
        with_start_up_file("sleep 6\necho from-the-profile\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let ran = execute(
                &state,
                &ui,
                exec_in_a_new_shell(&repo, &token, "echo ready"),
            )
            .expect("typed at the prompt");
            assert_eq!(ran["exit_code"], 0, "{ran}");
            assert_eq!(ran["text"].as_str().map(str::trim), Some("ready"), "{ran}");
            let child = ran["child_session_id"].as_str().unwrap();
            let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
        });
    }

    /// What a start-up file leaves running shares the shell's process group for
    /// as long as it runs. The shell is at its prompt all the same.
    #[cfg(unix)]
    #[test]
    fn a_job_the_start_up_files_leave_running_does_not_refuse_an_exec() {
        with_start_up_file("sleep 300 &\nleft=$!\n", |_| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let ran = execute(
                &state,
                &ui,
                exec_in_a_new_shell(&repo, &token, "kill \"$left\" && echo ended"),
            )
            .expect("typed at the prompt");
            assert_eq!(ran["exit_code"], 0, "{ran}");
            let child = ran["child_session_id"].as_str().unwrap();
            let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_person_who_answers_the_start_up_question_gets_the_command_run_after_it() {
        let profile = concat!(
            "printf 'Update now? [y/N] '\n",
            "read -r answer\n",
            "printf '%s' \"$answer\" > \"$HOME/answer\"\n",
        );
        with_start_up_file(profile, |home| {
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let (_guard, repo) = init_trusted_repo();
            let token = state
                .orchestration
                .register_test_parent("term-100-a", Path::new(&repo));
            let person = {
                let state = state.clone();
                std::thread::spawn(move || {
                    crate::test_support::wait_until(Duration::from_secs(10), || {
                        let asked = {
                            let inner = state.orchestration.lock();
                            inner
                                .sessions
                                .iter()
                                .find(|(_, rec)| rec.startup.is_some() && rec.observed_bytes > 0)
                                .map(|(id, _)| id.clone())
                        };
                        asked.is_some_and(|id| {
                            write_input_with_origin(&state, &id, b"n\r", InputOrigin::Human).is_ok()
                        })
                    })
                })
            };
            let ran = execute(
                &state,
                &ui,
                exec_in_a_new_shell(&repo, &token, "echo ready"),
            )
            .expect("run once the person had answered");
            assert!(person.join().expect("person"), "nothing was asked");
            assert_eq!(ran["exit_code"], 0, "{ran}");
            assert_eq!(std::fs::read_to_string(home.join("answer")).unwrap(), "n");
            let child = ran["child_session_id"].as_str().unwrap();
            let _ = close_repo_session(&state, &ui, &repo, child, None, None, true);
        });
    }

    /// An agent is refused until a new shell is seen at its line and, where the
    /// shell reports its prompt, has reported the first one. Both take longer
    /// the busier the machine is.
    fn wait_for_line(state: &TerminalSessions, child: &str) {
        assert!(
            crate::test_support::wait_until(Duration::from_secs(30), || {
                let unreported = state
                    .orchestration
                    .lock()
                    .sessions
                    .get(child)
                    .and_then(|rec| rec.startup.as_ref())
                    .is_some_and(Startup::prompt_unreported);
                if unreported {
                    let _ = settle_screen(state, child, Duration::ZERO);
                    return false;
                }
                shell_at_line(state, child)
            }),
            "the shell never came to its line"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_spawn_send_wait_and_vt100_read_renders_grid_and_redacts_secrets() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90003-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));

        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("pty-e2e".into()),
                split: Some(true),
                rows: Some(24),
                cols: Some(100),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn child");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        assert_eq!(spawned["baseline_seq"], 0);
        assert_eq!(ui.spawned.lock().unwrap().len(), 1);

        // Print an ANSI carriage-return overwrite + a real secret + the child's
        // own GITPULSE_SESSION_TOKEN, then a completion marker.
        wait_for_line(&state, &child);
        execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: "printf 'DRAFT\\rFINAL_GRID_OK\\nKEY=sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz\\nTOK=%s\\nREADY_MARKER_42\\n' \"$GITPULSE_SESSION_TOKEN\"".into(),
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .expect("send printf");

        let waited = execute(
            &state,
            &ui,
            OrchestrateCall::Wait {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: Some(child.clone()),
                timeout_ms: Some(8_000),
                pattern: Some("READY_MARKER_42".into()),
                wait_for_idle: Some(false),
                since_seq: None,
                child_session_ids: None,
                mode: None,
                wait_for_ready: None,
                quiesce_ms: None,
            },
        )
        .expect("wait pattern");
        assert_eq!(waited["matched"], true, "{waited}");
        assert_eq!(waited["matched_reason"], "pattern");

        let read = execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo,
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                child_session_id: child.clone(),
                max_lines: Some(40),
                offset_lines: None,
                grep: None,
                last_command_only: None,
            },
        )
        .expect("read child screen");
        let text = read["text"].as_str().unwrap();
        // `vt100` resolved `DRAFT\rFINAL_GRID_OK` into `FINAL_GRID_OK` on the grid!
        assert!(text.contains("FINAL_GRID_OK"), "screen was: {text}");
        assert!(!text.contains("DRAFT\r"), "raw CR leaked: {text}");
        assert!(
            !text.contains("sk-ant-api03"),
            "Anthropic key leaked in screen read: {text}"
        );
        assert!(
            !text.contains(SESSION_TOKEN_PREFIX),
            "GITPULSE_SESSION_TOKEN leaked in screen read: {text}"
        );

        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// The parent's id is no secret, so naming it must not close a busy child.
    #[test]
    fn naming_the_parent_does_not_close_a_busy_child_without_force() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let parent = "term-100-a";
        let parent_token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let child = "term-100-b";
        let telemetry = crate::terminal::new_shared_telemetry();
        telemetry.0.lock().unwrap().command_running = true;
        state
            .orchestration
            .register_session(
                child,
                &mint_session_token().unwrap(),
                Path::new(&repo),
                Path::new(&repo),
                "shell",
                24,
                80,
                telemetry.clone(),
                Some(ChildSpawnMeta {
                    parent_session_id: parent.into(),
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
        for (caller, token) in [(Some(parent), Some(parent_token.as_str())), (None, None)] {
            let err = close_repo_session(&state, &ui, &repo, child, caller, token, false)
                .expect_err("a busy child needs its parent's close or force");
            assert!(
                err.contains("command currently running"),
                "{caller:?}: {err}"
            );
        }
        assert!(!state.orchestration.lock().sessions[child].ended);
        assert!(ui.closed.lock().unwrap().is_empty());

        // Ended, it is nobody's running work.
        telemetry.0.lock().unwrap().ended = true;
        close_repo_session(&state, &ui, &repo, child, None, None, false)
            .expect("an ended child closes");
    }

    /// A session id is printed by `waylode_terminal_list`, so teardown takes it only
    /// with that session's token: a claimed id must not spare a session from a sweep
    /// or be recorded as the actor of a close.
    #[test]
    fn teardown_checks_the_token_of_the_session_the_caller_claims() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let caller = "term-100-a";
        let caller_token = state
            .orchestration
            .register_test_parent(caller, Path::new(&repo));
        let idle = "term-100-b";
        state
            .orchestration
            .register_test_parent(idle, Path::new(&repo));
        let other_token = mint_session_token().unwrap();

        let refused = [
            // Another session's token, a malformed one, an id nobody holds, and half a pair.
            (Some(caller), Some(other_token.as_str())),
            (Some(caller), Some("invalid-bogus-token")),
            (Some("term-100-z"), Some(caller_token.as_str())),
            (Some(caller), None),
            (None, Some(caller_token.as_str())),
        ];
        for (sid, token) in refused {
            let err = close_repo_session(&state, &ui, &repo, idle, sid, token, false)
                .expect_err("an unproven caller session must be refused");
            assert_eq!(err, CREDENTIAL_REFUSAL, "{sid:?}");
            for dry_run in [true, false] {
                let err =
                    teardown_idle_repo_sessions(&state, &ui, &repo, sid, token, false, dry_run)
                        .expect_err("an unproven caller session must not steer a sweep");
                assert_eq!(err, CREDENTIAL_REFUSAL, "{sid:?} dry_run={dry_run}");
            }
            let err = authorize_teardown_caller(&state, &repo, sid, token)
                .expect_err("an unproven caller session must not stop a managed run");
            assert_eq!(err, CREDENTIAL_REFUSAL, "{sid:?}");
        }
        {
            let inner = state.orchestration.lock();
            assert!(!inner.sessions[idle].ended && !inner.sessions[caller].ended);
        }
        assert!(ui.closed.lock().unwrap().is_empty());

        // The proven session is spared; a caller that names none is spared nothing.
        authorize_teardown_caller(&state, &repo, Some(caller), Some(&caller_token)).unwrap();
        authorize_teardown_caller(&state, &repo, None, None).unwrap();
        let plan = teardown_idle_repo_sessions(
            &state,
            &ui,
            &repo,
            Some(caller),
            Some(&caller_token),
            false,
            true,
        )
        .expect("a proven caller sweeps");
        assert_eq!(plan["closed_terminals"], json!([idle]), "{plan}");
        let plan = teardown_idle_repo_sessions(&state, &ui, &repo, None, None, false, true)
            .expect("an unattributed caller sweeps");
        assert_eq!(
            plan["closed_terminals"].as_array().map(Vec::len),
            Some(2),
            "{plan}"
        );
    }

    /// An agent's wrap-up closed the idle tabs of the person it works for. A shell
    /// no session spawned is theirs, whoever asks and however hard; one an agent
    /// spawned, and an agent's own tab, are still swept.
    #[test]
    fn an_idle_sweep_leaves_the_shells_a_person_opened() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let caller = "term-100-a";
        let token = state
            .orchestration
            .register_test_parent(caller, Path::new(&repo));
        register_idle_child(&state, &repo, "term-100-b", "shell");
        let theirs = "term-100-c";
        let telemetry = crate::terminal::new_shared_telemetry();
        state
            .orchestration
            .register_session(
                theirs,
                &mint_session_token().unwrap(),
                Path::new(&repo),
                Path::new(&repo),
                "shell",
                24,
                80,
                telemetry.clone(),
                None,
            )
            .unwrap();
        let kept = json!({ "session_id": theirs, "reason": "opened_by_person" });

        for ended in [false, true] {
            telemetry.0.lock().unwrap().ended = ended;
            for (sid, token) in [(Some(caller), Some(token.as_str())), (None, None)] {
                let plan = teardown_idle_repo_sessions(&state, &ui, &repo, sid, token, true, true)
                    .expect("a sweep");
                let closed = plan["closed_terminals"].as_array().unwrap();
                assert!(closed.contains(&json!("term-100-b")), "{plan}");
                assert!(!closed.contains(&json!(theirs)), "{plan}");
                let skipped = plan["skipped_terminals"].as_array().unwrap();
                assert!(skipped.contains(&kept), "{plan}");
            }
        }
        // For real too: nobody is told its tab closed.
        telemetry.0.lock().unwrap().ended = false;
        state.orchestration.mark_ended("term-100-b", None);
        let swept = teardown_idle_repo_sessions(
            &state,
            &ui,
            &repo,
            Some(caller),
            Some(&token),
            true,
            false,
        )
        .expect("a sweep");
        assert_eq!(swept["closed_terminals"], json!(["term-100-b"]), "{swept}");
        assert!(!state.orchestration.lock().sessions[theirs].ended);
        assert_eq!(ui.closed.lock().unwrap().len(), 1);
    }

    /// A registered child with no PTY behind it: everything that is decided
    /// before a byte would be written or a process killed.
    fn register_idle_child(state: &TerminalSessions, repo: &str, id: &str, launcher: &str) {
        state
            .orchestration
            .register_session(
                id,
                &mint_session_token().unwrap(),
                Path::new(repo),
                Path::new(repo),
                launcher,
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: "term-100-a".into(),
                    launcher: launcher.into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
    }

    fn unseen<T>(body: impl FnOnce() -> T) -> T {
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                AGENT_STATE_UNSEEN.with(|unseen| unseen.set(false));
            }
        }
        AGENT_STATE_UNSEEN.with(|unseen| unseen.set(true));
        let _back = Back;
        body()
    }

    #[test]
    fn where_no_dialog_can_be_seen_nothing_is_typed_that_could_answer_one() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        for (id, launcher) in [
            ("term-100-b", "claude"),
            ("term-100-c", "codex"),
            ("term-100-d", "shell"),
            ("term-100-e", "agy"),
        ] {
            register_idle_child(&state, &repo, id, launcher);
        }
        let send = |child: &str, input: &str, key: Option<&str>| {
            execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-100-a".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: child.into(),
                    input: input.into(),
                    append_newline: None,
                    submit: None,
                    key: key.map(str::to_owned),
                    if_idle: None,
                    allow_raw_multiline: None,
                },
            )
            .err()
            .unwrap_or_default()
        };
        unseen(|| {
            // Claude, Codex, and a shell whose programs cannot be read.
            for child in ["term-100-b", "term-100-c", "term-100-d"] {
                for (input, key) in [("1", None), ("", Some("enter"))] {
                    let err = send(child, input, key);
                    // A shell send does not read says so before anything else.
                    let wanted = if child == "term-100-d" && !child_shell_is_posix() {
                        "shell_unsupported"
                    } else {
                        "child_state_unseen"
                    };
                    assert!(err.contains(wanted), "{child}: {err:?}");
                }
                let interrupt = send(child, "\x03", None);
                assert!(!interrupt.contains("child_state_unseen"), "{interrupt}");
            }
            // agy's dialogs are read off its screen.
            let agy = send("term-100-e", "1", None);
            assert!(!agy.contains("child_state_unseen"), "{agy}");

            let exec = execute(
                &state,
                &ui,
                OrchestrateCall::Exec {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-100-a".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: Some("term-100-d".into()),
                    cwd: None,
                    command: "echo hi".into(),
                    timeout_ms: Some(100),
                    pattern: None,
                    keep_open: None,
                    split: None,
                    title: None,
                    max_lines: None,
                },
            )
            .unwrap_err();
            // On Windows the shell is not one exec is written for.
            let wanted = if cfg!(windows) {
                "exec_unsupported"
            } else {
                "child_state_unseen"
            };
            assert!(exec.contains(wanted), "{exec}");
        });
        #[cfg(unix)]
        {
            state.orchestration.note_hook_lifecycle(&hook_report(
                "term-100-b",
                "session_start",
                None,
            ));
            let seen = send("term-100-b", "1", None);
            assert!(!seen.contains("child_state_unseen"), "{seen}");
        }
    }

    #[cfg(unix)]
    /// Runs `exec` into the existing shell `term-100-b` and returns why it was
    /// refused.
    fn exec_refusal(hold: impl FnOnce(&mut OrchestratedRecord)) -> (TerminalSessions, String) {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        register_idle_child(&state, &repo, "term-100-b", "shell");
        hold(
            state
                .orchestration
                .lock()
                .sessions
                .get_mut("term-100-b")
                .expect("child"),
        );
        let err = execute(
            &state,
            &ui,
            OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token),
                external_caller_id: None,
                child_session_id: Some("term-100-b".into()),
                cwd: None,
                command: "echo y".into(),
                timeout_ms: Some(100),
                pattern: None,
                keep_open: None,
                split: None,
                title: None,
                max_lines: None,
            },
        )
        .unwrap_err();
        (state, err)
    }

    /// A report as a hook of the agent in `session` sends it.
    #[cfg(unix)]
    fn hook_report(
        session: &str,
        event: &'static str,
        subject: Option<&str>,
    ) -> crate::alerts::Notice {
        let mut notice = crate::alerts::bridge::screen_prompt_notice(
            session,
            "Claude Code",
            None,
            event,
            Some("Bash: cargo test".into()),
        );
        notice.channel = crate::alerts::bridge::HOOK_CHANNEL;
        notice.subject = subject.map(str::to_owned);
        notice.provider_session_id = Some("own".into());
        notice
    }

    #[cfg(unix)]
    /// Sends a line to the child `term-100-b` of `term-100-a`, returning why
    /// it was refused, or why the write failed: these children have no PTY.
    fn line_into(state: &TerminalSessions, repo: &str, token: &str) -> String {
        execute(
            state,
            &TestUiSink::default(),
            OrchestrateCall::Send {
                repo_path: repo.into(),
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token.into()),
                external_caller_id: None,
                child_session_id: "term-100-b".into(),
                input: "go on".into(),
                append_newline: None,
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: Some(true),
            },
        )
        .err()
        .unwrap_or_default()
    }

    #[cfg(unix)]
    fn held(answer: &str) -> bool {
        answer.contains("child_needs_human_input")
            || answer.contains("child_state_unseen")
            || answer.contains("human_typing_active")
            || answer.contains("input_pending")
    }

    /// A child of `term-100-a` running `launcher`.
    #[cfg(unix)]
    fn idle_agent(launcher: &str) -> (TerminalSessions, TrustedTestRepo, String, String) {
        let state = TerminalSessions::default();
        let (guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        register_idle_child(&state, &repo, "term-100-b", launcher);
        (state, guard, repo, token)
    }

    /// The person answers in the tab, and the typing grace runs out.
    #[cfg(unix)]
    fn person_presses(state: &TerminalSessions, keys: &[u8]) {
        state
            .orchestration
            .note_input_with_origin("term-100-b", keys, InputOrigin::Human);
        state
            .orchestration
            .lock()
            .sessions
            .get_mut("term-100-b")
            .expect("child")
            .last_human_input_ms = None;
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_asked_for_holds_input_until_it_is_answered() {
        let (state, _guard, repo, token) = idle_agent("claude");
        let report = |event, subject| {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, subject));
        };
        report("session_start", None);
        assert!(!held(&line_into(&state, &repo, &token)));

        report("permission_request", Some("aa"));
        let answer = line_into(&state, &repo, &token);
        assert!(answer.contains("child_needs_human_input"), "{answer}");
        // Another call of the same batch finishing answers nothing.
        report("tool_finished", Some("bb"));
        assert!(held(&line_into(&state, &repo, &token)));
        person_presses(&state, b"1");
        report("tool_finished", Some("aa"));
        let answer = line_into(&state, &repo, &token);
        assert!(!held(&answer), "{answer}");
    }

    #[cfg(unix)]
    #[test]
    fn a_persons_key_releases_only_a_single_question_it_can_end() {
        let (state, _guard, repo, token) = idle_agent("claude");
        let report = |event, subject| {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, subject));
        };
        report("permission_request", Some("aa"));
        report("permission_request", Some("bb"));
        // With two open, only reports release them.
        for keys in [b"1".as_slice(), b"\r", b"\x1b"] {
            person_presses(&state, keys);
            let answer = line_into(&state, &repo, &token);
            assert!(answer.contains("child_needs_human_input"), "{answer}");
        }
        report("tool_finished", Some("aa"));
        // With one, a letter, Tab, an arrow and what the terminal answers by
        // itself move within the dialog; claude takes no y or n.
        for keys in [
            b"a".as_slice(),
            b"y",
            b"\t",
            b"\x1b[B",
            b"\x1b]11;rgb:0000/0000/0000\x07",
        ] {
            person_presses(&state, keys);
            let answer = line_into(&state, &repo, &token);
            assert!(
                answer.contains("child_needs_human_input"),
                "{keys:?}: {answer}"
            );
        }
        person_presses(&state, b"\r");
        let answer = line_into(&state, &repo, &token);
        assert!(!held(&answer), "{answer}");

        for keys in [b"1".as_slice(), b"\x1b", b"\x1b[27u"] {
            report("permission_request", None);
            person_presses(&state, keys);
            let answer = line_into(&state, &repo, &token);
            assert!(!held(&answer), "{keys:?}: {answer}");
        }
        assert!(crate::terminal::ends_dialog(b"y", true));
        assert!(!crate::terminal::ends_dialog(b"y", false));
    }

    #[cfg(unix)]
    #[test]
    fn a_question_answered_elsewhere_ends_with_the_turn() {
        for over in ["turn_finished", "prompt_submitted", "error"] {
            let (state, _guard, repo, token) = idle_agent("claude");
            let report = |event, subject| {
                state
                    .orchestration
                    .note_hook_lifecycle(&hook_report("term-100-b", event, subject));
            };
            report("permission_request", None);
            report("permission_prompt", None);
            assert!(held(&line_into(&state, &repo, &token)));
            report(over, None);
            let answer = line_into(&state, &repo, &token);
            assert!(!held(&answer), "{over}: {answer}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_the_session_that_asked_releases_its_question() {
        let (state, _guard, repo, token) = idle_agent("claude");
        let report = |event, subject, by: Option<&str>| {
            let mut notice = hook_report("term-100-b", event, subject);
            notice.provider_session_id = by.map(str::to_owned);
            state.orchestration.note_hook_lifecycle(&notice);
        };
        report("session_start", None, Some("own"));
        report("permission_request", Some("aa"), Some("own"));
        // A report from another session, or from none, releases nothing.
        for by in [Some("nested"), None] {
            for event in [
                "session_start",
                "prompt_submitted",
                "tool_finished",
                "turn_finished",
                "error",
                "session_ended",
            ] {
                report(event, Some("aa"), by);
                let answer = line_into(&state, &repo, &token);
                assert!(held(&answer), "{event} {by:?}: {answer}");
            }
        }
        report("tool_finished", Some("aa"), Some("own"));
        let answer = line_into(&state, &repo, &token);
        assert!(!held(&answer), "{answer}");
    }

    #[cfg(unix)]
    #[test]
    fn a_digit_typed_into_an_open_field_releases_nothing() {
        let (state, _guard, repo, token) = idle_agent("claude");
        state.orchestration.note_hook_lifecycle(&hook_report(
            "term-100-b",
            "permission_request",
            None,
        ));
        for keys in [b"\t".as_slice(), b"n", b"o", b" ", b"2"] {
            person_presses(&state, keys);
        }
        let answer = line_into(&state, &repo, &token);
        assert!(answer.contains("child_needs_human_input"), "{answer}");
        person_presses(&state, b"\r");
        let answer = line_into(&state, &repo, &token);
        assert!(!held(&answer), "{answer}");
    }

    #[cfg(unix)]
    #[test]
    fn an_agent_nothing_reports_for_is_not_typed_into() {
        for launcher in ["claude", "codex", "grok", "manvi"] {
            let (state, _guard, repo, token) = idle_agent(launcher);
            let answer = line_into(&state, &repo, &token);
            assert!(
                answer.contains("child_state_unseen"),
                "{launcher}: {answer}"
            );
            assert_eq!(
                answer.contains("manvi run"),
                launcher == "manvi",
                "{answer}"
            );
        }
        // The start of a session, from hooks that report permissions, makes
        // claude's and codex's dialogs seen and no one else's. A session that
        // ended reports for nothing that follows it, until one starts again.
        for (launcher, seen) in [("claude", true), ("codex", true), ("grok", false)] {
            let (state, _guard, repo, token) = idle_agent(launcher);
            let report = |event| {
                state
                    .orchestration
                    .note_hook_lifecycle(&hook_report("term-100-b", event, None));
            };
            // A report an older set of hooks sends too says nothing of them.
            report("turn_finished");
            assert!(held(&line_into(&state, &repo, &token)), "{launcher}");
            report("session_start");
            assert_eq!(!held(&line_into(&state, &repo, &token)), seen, "{launcher}");
            report("session_ended");
            assert!(held(&line_into(&state, &repo, &token)), "{launcher}");
            report("session_start");
            assert_eq!(!held(&line_into(&state, &repo, &token)), seen, "{launcher}");
        }
        // Another session's end changes nothing.
        let (state, _guard, repo, token) = idle_agent("claude");
        for event in ["session_start", "session_ended", "tool_finished"] {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        }
        assert!(!held(&line_into(&state, &repo, &token)));
        // A session that starts answers nothing that was asked.
        for event in ["permission_request", "session_start"] {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        }
        let answer = line_into(&state, &repo, &token);
        assert!(answer.contains("child_needs_human_input"), "{answer}");
        let (state, _guard, repo, token) = idle_agent("agy");
        assert!(!held(&line_into(&state, &repo, &token)));
    }

    /// Answers this thread's calls as if every shell were, or were not, seen at
    /// its line, for children that have no terminal to look at, until dropped.
    #[cfg(unix)]
    struct ShellsAtLine;

    #[cfg(unix)]
    impl ShellsAtLine {
        fn answer(value: bool) -> Self {
            AT_LINE.with(|at_line| at_line.set(Some(value)));
            Self
        }
    }

    #[cfg(unix)]
    impl Drop for ShellsAtLine {
        fn drop(&mut self) {
            AT_LINE.with(|at_line| at_line.set(None));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_with_something_in_front_takes_no_line_whatever_reports() {
        let (state, _guard, repo, token) = idle_agent("shell");
        for event in ["session_start", "prompt_submitted"] {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        }
        {
            let _busy = ShellsAtLine::answer(false);
            let answer = line_into(&state, &repo, &token);
            assert!(answer.contains("child_state_unseen"), "{answer}");
            assert!(answer.contains("standard input"), "{answer}");
        }
        let _idle = ShellsAtLine::answer(true);
        let answer = line_into(&state, &repo, &token);
        assert!(!held(&answer), "{answer}");
    }

    #[test]
    fn a_shell_is_at_its_line_only_when_nothing_else_can_be_there() {
        assert!(at_line(Some(false), Some("zsh"), None, Some(false)));
        assert!(at_line(Some(false), Some("-bash"), None, Some(false)));
        // Something beside the shell, or not known.
        assert!(!at_line(Some(false), Some("zsh"), None, Some(true)));
        assert!(!at_line(Some(false), Some("zsh"), None, None));
        for (busy, name, agent) in [
            // A job in front.
            (Some(true), Some("make"), None),
            (Some(true), Some("zsh"), None),
            // Not the shell.
            (Some(false), Some("grok"), None),
            (Some(false), Some("python3.13"), None),
            (Some(false), Some("zsh"), Some("claude")),
            // Nothing can be told.
            (Some(false), None, None),
            (None, Some("zsh"), None),
        ] {
            assert!(
                !at_line(busy, name, agent, Some(false)),
                "{busy:?} {name:?} {agent:?}"
            );
        }
    }

    /// Types `typed` into a real `shell` whose `git` writes down its
    /// arguments, and returns those of each call. `None`, saying so, where the
    /// shell is not installed.
    #[cfg(unix)]
    fn git_calls_in(shell: &str, args: &[&str], typed: &[String]) -> Option<Vec<Vec<String>>> {
        use std::os::unix::fs::PermissionsExt;
        if !Path::new(shell).exists() {
            eprintln!("skipped: {shell} is not on this system");
            return None;
        }
        let (_guard, repo) = init_trusted_repo();
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_string_lossy().into_owned();
        let log = dir.path().join("calls");
        let git = dir.path().join("git");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\nprintf '%s\\036' \"$@\" >> '{0}'\nprintf '\\035' >> '{0}'\n",
                log.display()
            ),
        )
        .expect("fake git");
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let env = [
            ("HOME", home.clone()),
            ("ZDOTDIR", home.clone()),
            ("HISTFILE", "/dev/null".to_string()),
            ("PATH", format!("{home}:/usr/bin:/bin")),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let state = TerminalSessions::default();
        let session = spawn_at_with_isolation(
            &state,
            Place::Repo {
                repo_path: repo.clone(),
                start_dir: None,
            },
            24,
            200,
            Some(shell.to_string()),
            Some(args.iter().map(|a| a.to_string()).collect()),
            Some(env),
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            None,
            crate::terminal::session_ledger::SpawnHints::default(),
            None,
        )
        .expect("shell");
        let type_line = |line: &str| {
            write_input_with_origin(
                &state,
                &session.id,
                line.as_bytes(),
                InputOrigin::Orchestrator,
            )
            .expect("typed");
        };
        let logged = || std::fs::read_to_string(&log).unwrap_or_default();
        let wait_for = |what: &str| {
            assert!(
                crate::test_support::wait_until(Duration::from_secs(60), || logged()
                    .contains(what)),
                "{shell} never ran {what:?}: {:?}",
                logged()
            );
        };
        // Sent first and waited for: what is typed before the shell reads its
        // line is cut short by the terminal.
        // The fake comes first on PATH even where a shell rebuilt it.
        type_line(&format!("PATH='{home}':$PATH; git ready\n"));
        wait_for("ready\u{1e}\u{1d}");
        for line in typed {
            type_line(line);
        }
        type_line("git done\n");
        wait_for("done\u{1e}\u{1d}");
        let _ = crate::terminal::kill_session(&state, &session.id, KillOrigin::Unspecified);
        let calls: Vec<Vec<String>> = logged()
            .split_terminator('\u{1d}')
            .map(|call| call.split_terminator('\u{1e}').map(str::to_owned).collect())
            .collect();
        Some(calls[1..calls.len() - 1].to_vec())
    }

    /// The interactive shells an agent's child may be, without their startup
    /// files.
    #[cfg(unix)]
    const SHELLS: [(&str, &[&str]); 3] = [
        ("/bin/sh", &["-i"]),
        ("/bin/bash", &["--norc", "--noprofile", "-i"]),
        ("/bin/zsh", &["-f", "-i"]),
    ];

    /// Runs `command` through exec's line, after a command for history to
    /// offer, and holds what `git` was given to `wanted`.
    #[cfg(unix)]
    fn exec_hands_git(command: &str, wanted: &[&str]) {
        for (shell, args) in SHELLS {
            let typed = [
                "git history-seed\n".to_string(),
                encode_exec_wrapper(command, "tag", false),
            ];
            let Some(calls) = git_calls_in(shell, args, &typed) else {
                continue;
            };
            assert_eq!(calls[1..], [wanted.to_vec()], "{shell}: {command:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn exec_bang_on_one_line_is_not_history() {
        exec_hands_git("git commit -m \"feat!: x\"", &["commit", "-m", "feat!: x"]);
        exec_hands_git("git log '!!' '!p' \"done!\"", &["log", "!!", "!p", "done!"]);
    }

    #[cfg(unix)]
    #[test]
    fn exec_bang_inside_eval_on_several_lines_is_not_history() {
        exec_hands_git(
            "git commit -m 'feat!: x\n\n!! and !$ stay'",
            &["commit", "-m", "feat!: x\n\n!! and !$ stay"],
        );
    }

    #[cfg(unix)]
    #[test]
    fn exec_caret_on_a_later_line_is_not_history() {
        exec_hands_git(
            "git log 'x\n^history^changed^'",
            &["log", "x\n^history^changed^"],
        );
    }

    #[cfg(unix)]
    #[test]
    fn exec_tabs_quotes_backslashes_comments_and_non_ascii_arrive_as_written() {
        exec_hands_git(
            "git x 'a\tb' \"it's\" 'c\\d' 'é ü' # not !! passed",
            &["x", "a\tb", "it's", "c\\d", "é ü"],
        );
    }

    #[test]
    fn send_refuses_what_a_real_shell_rewrote() {
        for text in [
            "true\n^X^",
            "echo !\"",
            "echo \"a!\"",
            "git push !$",
            "echo a\necho b",
            "alias g=git",
            "git() { :; }",
        ] {
            assert!(refuse_shell_text(text, false).is_err(), "{text:?}");
        }
        // Pasted lines are held by the shell until Enter, and are judged.
        assert_eq!(refuse_shell_text("echo a\necho b", true), Ok(()));
        assert!(refuse_shell_text("true\n^X^", true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn exec_defines_nothing_and_leaves_nothing_to_run() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        for command in [
            "function a git { echo; }",
            "printf(){ :; }",
            "alias git=echo",
            "trap 'echo' DEBUG",
            "set +m",
            "fc -s a=b",
        ] {
            let err = execute(
                &state,
                &ui,
                OrchestrateCall::Exec {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-100-a".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: None,
                    cwd: None,
                    command: command.into(),
                    timeout_ms: Some(100),
                    pattern: None,
                    keep_open: None,
                    split: None,
                    title: None,
                    max_lines: None,
                },
            )
            .unwrap_err();
            assert!(err.contains("shell_input_refused"), "{command:?}: {err}");
        }
    }

    #[test]
    fn exec_calls_the_printf_no_function_answers_for() {
        let wire = encode_exec_wrapper("echo a", "tag", false);
        // The marks use the shell's own, so that the shell is back at its line
        // when the end of a command is seen.
        assert!(wire.contains(&format!("eval \"$({PRINTF} '%b' ")), "{wire}");
        assert_eq!(wire.matches(PRINTF).count(), 1, "{wire}");
    }

    #[cfg(unix)]
    #[test]
    fn exec_does_not_type_into_an_open_dialog() {
        let (state, err) = exec_refusal(|rec| {
            rec.telemetry.0.lock().unwrap().agent_prompt = Some(crate::terminal::AgentPrompt {
                kind: "permission".into(),
                detail: Some("Run rm?".into()),
                since_ms: clock_ms(),
            });
        });
        assert!(err.contains("child_needs_human_input"), "{err}");
        assert!(
            state.orchestration.lock().sessions["term-100-b"]
                .telemetry
                .0
                .lock()
                .unwrap()
                .agent_prompt
                .is_some(),
            "the dialog is still the person's to answer"
        );
    }

    /// Sends to the child `term-100-b` while a permission dialog is open in it
    /// and returns what was answered.
    fn send_into_a_dialog(input: &str, key: Option<&str>, submit: Option<bool>) -> String {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        register_idle_child(&state, &repo, "term-100-b", "claude");
        state.orchestration.lock().sessions["term-100-b"]
            .telemetry
            .0
            .lock()
            .unwrap()
            .agent_prompt = Some(crate::terminal::AgentPrompt {
            kind: "permission".into(),
            detail: Some("Run rm?".into()),
            since_ms: clock_ms(),
        });
        execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo,
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token),
                external_caller_id: None,
                child_session_id: "term-100-b".into(),
                input: input.into(),
                append_newline: None,
                submit,
                key: key.map(str::to_owned),
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .err()
        .unwrap_or_default()
    }

    #[test]
    fn only_a_lone_ctrl_c_goes_past_an_open_dialog() {
        let held = send_into_a_dialog("", Some("ctrl+d"), None);
        assert!(held.contains("child_needs_human_input"), "{held}");
        for (input, key, submit) in [
            ("\x03", None, None),
            ("", Some("ctrl+c"), None),
            ("", Some("ctrl+c"), Some(true)),
        ] {
            let answer = send_into_a_dialog(input, key, submit);
            assert!(!answer.contains("child_needs_human_input"), "{answer}");
        }
        let both = send_into_a_dialog("\x03", Some("enter"), None);
        assert!(both.contains("either input or key"), "{both}");
    }

    #[test]
    fn a_control_key_is_written_alone() {
        for key in [b"\x03".as_slice(), b"\x04".as_slice()] {
            for submit in [None, Some(true)] {
                let wire = send_wire(String::new(), Some(key), submit, false, false, false);
                assert_eq!(wire, Ok((key.to_vec(), None)));
            }
        }
        // Plain input asks for Enter by default, and an interrupt still gets none.
        let typed = send_wire("\x03".into(), None, None, false, true, false);
        assert_eq!(typed, Ok((b"\x03".to_vec(), None)));
        let entered = send_wire(String::new(), Some(b"\r"), None, false, false, false);
        assert_eq!(entered, Ok((b"\r".to_vec(), None)));
    }

    #[test]
    fn what_changes_before_a_write_holds_that_write_back() {
        // `open_at` is the check that finds a dialog: the first, or the one
        // before the delayed Enter.
        for (open_at, written, left_on_line) in [(1, 0, false), (2, 1, true)] {
            let mut checks = 0;
            let mut writes = Vec::new();
            let (why, on_line) = write_checked(
                b"echo y",
                Some(b"\r"),
                || {
                    checks += 1;
                    if checks == open_at {
                        return Err("dialog".into());
                    }
                    Ok(())
                },
                |bytes| {
                    writes.push(bytes.to_vec());
                    Ok(())
                },
                || {},
            )
            .unwrap_err();
            assert_eq!(
                (why.as_str(), writes.len(), on_line),
                ("dialog", written, left_on_line)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_line_left_unsubmitted_takes_nothing_until_it_is_ended() {
        let (state, err) = exec_refusal(|rec| rec.unsubmitted = true);
        assert!(err.contains("input_pending"), "{err}");
        state.orchestration.note_input_with_origin(
            "term-100-b",
            b"\x03",
            InputOrigin::Orchestrator,
        );
        assert!(!state.orchestration.lock().sessions["term-100-b"].unsubmitted);
    }

    #[test]
    fn a_command_is_judged_whole_however_it_is_split_into_lines() {
        let (_guard, repo) = init_trusted_repo();
        // The lines are judged together.
        for line in ["pk\\", "ill -t ttys000 sleep"] {
            assert!(gate_lines(&repo, line).is_ok(), "{line}");
        }
        assert!(gate_lines(&repo, "pk\\\nill -t ttys000 sleep").is_err());
        // A carriage return is an Enter.
        assert!(gate_lines(&repo, "echo a\rpkill -t ttys000 sleep").is_err());
        assert_eq!(gate_lines(&repo, " \n"), Ok((false, None)));
    }

    /// The child-command rows of `repo`, once there are `count` of them: they
    /// are written beside the call and not before it returns.
    #[cfg(unix)]
    fn child_command_rows(repo: &str, count: usize) -> Vec<crate::ledger::LedgerEvent> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let rows: Vec<_> = crate::ledger::tail(repo, 0, 1_000)
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row.action == CHILD_COMMAND_ACTION)
                .collect();
            if rows.len() >= count || Instant::now() >= deadline {
                assert_eq!(rows.len(), count, "{rows:?}");
                return rows;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `command` has one row in the ledger, which says it never reached its shell.
    #[cfg(unix)]
    fn assert_command_not_written(repo: &str, operation: &str, command: &str) {
        let rows = child_command_rows(repo, 1);
        let row = &rows[0];
        assert_eq!(row.outcome, "failed", "{row:?}");
        assert_eq!(row.object.as_deref(), Some(command), "{row:?}");
        assert!(row.session_id.is_some(), "{row:?}");
        let detail: Value =
            serde_json::from_str(row.detail_json.as_deref().expect("detail")).expect("json");
        assert_eq!(detail["operation"], operation, "{row:?}");
        assert_eq!(detail["result"], "not_written", "{row:?}");
        assert!(detail["reason"].is_string(), "{row:?}");
    }

    #[cfg(unix)]
    #[test]
    fn child_commands_and_their_refusals_are_in_the_ledger_as_the_agents() {
        let (_trusted, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-91200-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let spawn = |command: &str| {
            execute(
                &state,
                &ui,
                OrchestrateCall::Spawn {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    launcher: Some("shell".into()),
                    cwd: None,
                    command: Some(command.into()),
                    prompt: None,
                    title: None,
                    split: Some(false),
                    rows: Some(24),
                    cols: Some(80),
                    agent: None,
                    name: None,
                    labels: None,
                    outlive_parent: None,
                    isolate_worktree: None,
                    worktree_branch: None,
                    pool_id: None,
                    claimed_files: None,
                    claimed_symbols: None,
                    force: None,
                },
            )
        };
        let refused = "pkill -t ttys000 sleep";
        let secret = concat!("ghp_", "1234567890abcdefghijklmnopqrstuvwxyz1234");
        let session_token = format!("{SESSION_TOKEN_PREFIX}{}", "a1".repeat(32));

        spawn(refused).expect_err("the gate refuses it");
        let child = spawn(&format!("echo {secret} {session_token}")).expect("spawn child shell")
            ["child_session_id"]
            .as_str()
            .expect("child_session_id")
            .to_owned();
        let exec = |command: &str| {
            execute(
                &state,
                &ui,
                OrchestrateCall::Exec {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: Some(child.clone()),
                    cwd: None,
                    command: command.into(),
                    timeout_ms: Some(10_000),
                    pattern: None,
                    keep_open: Some(true),
                    split: None,
                    title: None,
                    max_lines: None,
                },
            )
        };
        exec(refused).expect_err("the gate refuses it");
        exec("true").expect("exec that succeeds");
        exec("(exit 7)").expect("exec that fails");

        let rows = child_command_rows(&repo, 5);
        let detail = |row: &crate::ledger::LedgerEvent| -> Value {
            serde_json::from_str(row.detail_json.as_deref().expect("detail")).expect("json")
        };
        for row in &rows {
            assert_eq!(row.actor_kind, "agent", "{row:?}");
            assert_eq!(row.actor_id.as_deref(), Some(parent), "{row:?}");
            assert_eq!(detail(row)["parent_session_id"], parent, "{row:?}");
        }
        // Each is written on a thread of its own, so not in a known order.
        let found = |operation: &str, result: &str| {
            let mut matching = rows.iter().filter(|row| {
                let detail = detail(row);
                detail["operation"] == operation && detail["result"] == result
            });
            let row = matching.next().unwrap_or_else(|| {
                panic!("no {operation} row with result {result}: {rows:?}");
            });
            assert!(matching.next().is_none(), "{rows:?}");
            row
        };

        let row = found("spawn", "blocked");
        assert_eq!(row.outcome, "blocked");
        assert_eq!(row.object.as_deref(), Some(refused));
        assert_eq!(row.session_id, None, "no child was started");
        assert!(detail(row)["reason"].is_string(), "{row:?}");

        let row = found("spawn", "unobserved");
        assert_eq!(row.outcome, "ok");
        assert_eq!(row.session_id.as_deref(), Some(child.as_str()));
        let object = row.object.as_deref().expect("the command");
        assert!(object.starts_with("echo "), "{object}");
        assert!(
            !object.contains(secret) && !object.contains(&session_token),
            "{object}"
        );

        for (result, outcome, command, code) in [
            ("blocked", "blocked", refused, None),
            ("ok", "ok", "true", Some(0)),
            ("error", "failed", "(exit 7)", Some(7)),
        ] {
            let row = found("exec", result);
            assert_eq!(row.outcome, outcome);
            assert_eq!(row.object.as_deref(), Some(command));
            assert_eq!(row.session_id.as_deref(), Some(child.as_str()));
            assert_eq!(detail(row)["exit_code"].as_i64(), code, "{row:?}");
        }

        // The child's own row names who opened it.
        let deadline = Instant::now() + Duration::from_secs(20);
        let opened = loop {
            let row = crate::ledger::tail(&repo, 0, 1_000)
                .unwrap_or_default()
                .into_iter()
                .find(|row| {
                    row.action == "session.spawn"
                        && row.session_id.as_deref() == Some(child.as_str())
                });
            if let Some(row) = row {
                break row;
            }
            assert!(Instant::now() < deadline, "no session.spawn row");
            std::thread::sleep(Duration::from_millis(100));
        };
        assert_eq!(opened.actor_kind, "agent");
        assert_eq!(detail(&opened)["parent_session_id"], parent);
        assert_eq!(detail(&opened)["launcher"], "shell");

        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// A row under an action the transcript import owns would be read as
    /// imported: by its watermark, and by the reflog attribution.
    #[test]
    fn a_child_command_is_not_recorded_as_a_transcript_row() {
        assert!(!crate::ingest::transcript::ACTIONS.contains(&CHILD_COMMAND_ACTION));
    }

    #[test]
    fn a_child_command_whose_end_was_not_seen_does_not_claim_to_have_failed() {
        let dir = tempfile::tempdir().unwrap();
        let draft = |end| {
            ChildCommand {
                repository: dir.path().to_string_lossy().into_owned(),
                child_session_id: None,
                parent_session_id: "term-1-1".into(),
                operation: "exec",
                command: "npm run dev".into(),
                gate_checked: true,
                gate_notice: None,
            }
            .draft(end)
        };
        for (timed_out, result) in [(true, "timed_out"), (false, "unobserved")] {
            let row = draft(ChildCommandEnd::Waited {
                exit_code: None,
                timed_out,
            });
            assert_eq!(row.outcome, Some(crate::ledger::Outcome::Ok));
            let detail: Value = serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap();
            assert_eq!(detail["result"], result);
            assert!(detail.get("exit_code").is_none(), "{detail}");
        }
        let row = draft(ChildCommandEnd::NotWritten("human_typing_active".into()));
        assert_eq!(row.outcome, Some(crate::ledger::Outcome::Failed));
    }

    /// With a harness that does not answer, each line and the list as a whole
    /// are judged by their own length in bytes.
    #[test]
    fn an_unanswered_list_of_lines_is_refused_by_the_length_of_the_whole() {
        use crate::hooks::{gate_child_command_unanswered, UNJUDGED_COMMAND_MAX_BYTES};
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let serial = crate::harness::sidecar::test_serial();
        // A Manvi to have asked; the unanswered gate never runs it.
        let _manvi = crate::harness::sidecar::bind_test_binary(&serial, "/nonexistent/manvi");
        let gate = |text: &str| gate_lines_with(&cwd, text, gate_child_command_unanswered);
        let line = |bytes: usize| format!("echo {}", "a".repeat(bytes - "echo ".len()));

        // Two lines and the line break between them: the whole is the limit.
        let half = (UNJUDGED_COMMAND_MAX_BYTES - 1) / 2;
        let rest = UNJUDGED_COMMAND_MAX_BYTES - 1 - half;
        for text in [
            line(UNJUDGED_COMMAND_MAX_BYTES),
            format!("{}\n{}", line(half), line(rest)),
            format!("{}\r\n{}", line(half), line(rest)),
        ] {
            let (checked, notice) = gate(&text).expect("within the limit");
            assert!(!checked);
            assert!(notice.unwrap_or_default().contains("UNGATED"));
        }

        // Fewer characters than the limit, two bytes each.
        let wide = format!("echo {}", "\u{e9}".repeat(UNJUDGED_COMMAND_MAX_BYTES / 2));
        for text in [
            line(UNJUDGED_COMMAND_MAX_BYTES + 1),
            format!("{}\n{}", line(half), line(rest + 1)),
            wide,
        ] {
            let why = gate(&text).expect_err("over the limit");
            assert!(why.contains("Split it into shorter commands"), "{why}");
        }
    }

    /// A spawn of a shell child of `term-100-a` with a first command.
    #[cfg(unix)]
    fn shell_spawn(repo: &str, token: &str, command: &str) -> OrchestrateCall {
        OrchestrateCall::Spawn {
            repo_path: repo.into(),
            caller_session_id: Some("term-100-a".into()),
            caller_token: Some(token.into()),
            external_caller_id: None,
            launcher: Some("shell".into()),
            cwd: None,
            command: Some(command.into()),
            prompt: None,
            title: None,
            split: Some(false),
            rows: None,
            cols: None,
            agent: None,
            name: None,
            labels: None,
            outlive_parent: None,
            isolate_worktree: None,
            worktree_branch: None,
            pool_id: None,
            claimed_files: None,
            claimed_symbols: None,
            force: None,
        }
    }

    #[test]
    fn exec_is_for_a_shell_that_reads_posix() {
        for shell in [
            "/bin/zsh",
            "bash",
            r"C:\Program Files\Git\bin\bash.exe",
            "sh.EXE",
        ] {
            assert!(posix_shell(shell), "{shell}");
        }
        for shell in [
            r"C:\Windows\system32\cmd.exe",
            "powershell.exe",
            "pwsh",
            "fish",
        ] {
            assert!(!posix_shell(shell), "{shell}");
        }
        assert_eq!(enter_endings("a\nb\r\n".into(), true), "a\rb\r");
        assert_eq!(enter_endings("a\n".into(), false), "a\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_takes_no_command_in_pieces_and_no_key_that_edits_its_line() {
        let _idle = ShellsAtLine::answer(true);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        register_idle_child(&state, &repo, "term-100-b", "shell");
        let send = |input: &str, key: Option<&str>, submit: Option<bool>| {
            execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-100-a".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: "term-100-b".into(),
                    input: input.into(),
                    append_newline: None,
                    submit,
                    key: key.map(str::to_owned),
                    if_idle: None,
                    allow_raw_multiline: None,
                },
            )
            .err()
            .unwrap_or_default()
        };
        // A first command is held to the same text rules.
        for command in ["git pu\\", "echo \"a", "git push !$"] {
            let err = execute(&state, &ui, shell_spawn(&repo, &token, command))
                .err()
                .unwrap_or_default();
            assert!(err.contains("shell_input_refused"), "{command:?}: {err}");
        }
        let pieces = send("git push --for", None, Some(false));
        assert!(pieces.contains("shell_input_in_pieces"), "{pieces}");
        for key in ["up", "down", "tab", "shift+tab", "escape"] {
            let err = send("", Some(key), None);
            assert!(err.contains("shell_key_refused"), "{key}: {err}");
        }
        // Keys that are refused.
        for (input, key) in [("", Some("enter")), ("", Some("left")), ("\n", None)] {
            let err = send(input, key, None);
            assert!(
                err.contains("shell_key_refused"),
                "{input:?} {key:?}: {err}"
            );
        }
        for text in ["git pu\\", "echo \"a", "curl example.invalid |"] {
            let err = send(text, None, None);
            assert!(err.contains("shell_input_refused"), "{text:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_in_front_of_a_shell_is_only_interrupted_or_ended() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-91004-1", Path::new(&repo));
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some("term-91004-1".into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: Some("sleep 60".into()),
                prompt: None,
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap();
        let child = spawned["child_session_id"].as_str().unwrap().to_owned();
        assert!(
            crate::test_support::wait_until(Duration::from_secs(30), || {
                foreground_fast(&state, &child).is_ok_and(|front| front.busy == Some(true))
            }),
            "sleep is seen in front of the shell"
        );
        let key = |name: &str| {
            execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-91004-1".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: child.clone(),
                    input: String::new(),
                    append_newline: None,
                    submit: None,
                    key: Some(name.into()),
                    if_idle: None,
                    allow_raw_multiline: None,
                },
            )
        };
        for name in ["enter", "left", "up"] {
            let err = key(name).unwrap_err();
            assert!(err.contains("child_state_unseen"), "{name}: {err}");
        }
        key("ctrl+c").expect("interrupt");
        let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
    }

    #[cfg(unix)]
    #[test]
    fn a_job_in_the_shells_own_group_is_seen_whatever_turned_job_control_off() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-100-a", Path::new(&repo));
        let spawned = execute(&state, &ui, shell_spawn(&repo, &token, "echo ready")).unwrap();
        let child = spawned["child_session_id"].as_str().unwrap().to_owned();
        let at_line = |want: bool| {
            crate::test_support::wait_until(Duration::from_secs(30), || {
                shell_at_line(&state, &child) == want
            })
        };
        assert!(at_line(true), "an idle shell is at its line");
        // As a person types it; `send` and `exec` refuse it.
        write_input_with_origin(&state, &child, b"set +m\rsleep 60 &\r", InputOrigin::Human)
            .expect("typed");
        assert!(at_line(false), "the job shares the shell's group");
        let _ = close_repo_session(&state, &ui, &repo, &child, None, None, true);
    }

    #[test]
    fn history_recall_and_a_paste_leave_a_persons_line_in_use() {
        for typed in [
            b"\x1b[A".as_slice(),
            b"\x1bOB",
            b"make\nmake te",
            b"\x1b[200~rm a\n\x1b[201~",
        ] {
            assert_eq!(line_after(typed, true), Some(true), "{typed:?}");
        }
        assert_eq!(line_after(b"ls\r", true), Some(false));
        assert_eq!(line_after(b"\x15", true), Some(false));
        // A cursor report and a sideways arrow put nothing there.
        assert_eq!(line_after(b"\x1b[12;4R", true), None);
        assert_eq!(line_after(b"\x1b[C", true), None);
        assert_eq!(line_after(b"\x1b", true), None);
        assert_eq!(line_after(b"\x1b", false), None);
        assert_eq!(line_after(b"\x1b[27u", false), None);
        // An agent's own menu is walked with the same keys.
        assert_eq!(line_after(b"\x1b[A", false), None);
    }

    /// Whoever pressed Escape. Nothing says whether the line is empty, so an agent is told how to
    /// make it so.
    #[cfg(unix)]
    #[test]
    fn an_agent_can_clear_a_line_that_may_hold_a_cancelled_prompt() {
        for origin in [InputOrigin::Human, InputOrigin::Orchestrator] {
            let (state, _guard, repo, token) = idle_agent("claude");
            for event in ["session_start", "prompt_submitted"] {
                state
                    .orchestration
                    .note_hook_lifecycle(&hook_report("term-100-b", event, None));
            }
            let press = |keys: &[u8], origin| match origin {
                InputOrigin::Human => person_presses(&state, keys),
                _ => state
                    .orchestration
                    .note_input_with_origin("term-100-b", keys, origin),
            };
            assert!(!held(&line_into(&state, &repo, &token)));
            press(b"\x1b", origin);
            let answer = line_into(&state, &repo, &token);
            assert!(
                answer.contains("input_pending"),
                "{origin:?}: {}",
                code_of(&answer)
            );
            assert!(
                answer.contains("ctrl+c"),
                "{origin:?}: {}",
                code_of(&answer)
            );
            press(b"\x03", InputOrigin::Orchestrator);
            let answer = line_into(&state, &repo, &token);
            assert!(!held(&answer), "{origin:?}: {}", code_of(&answer));
        }
    }

    #[test]
    fn a_tab_in_an_exec_command_is_not_typed_at_the_line() {
        let wire = encode_exec_wrapper("echo a\tb", "tag", false);
        assert!(!wire.contains('\t'), "{wire:?}");
    }

    #[cfg(unix)]
    #[test]
    fn exec_does_not_type_over_a_person() {
        let (_state, err) = exec_refusal(|rec| rec.human_dirty_prompt = true);
        assert!(err.contains("human_typing_active"), "{err}");
    }

    #[test]
    fn where_no_command_is_marked_a_shell_is_not_closed_as_idle() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        register_idle_child(&state, &repo, "term-100-b", "shell");
        register_idle_child(&state, &repo, "term-100-c", "claude");
        unseen(|| {
            let err = close_repo_session(&state, &ui, &repo, "term-100-b", None, None, false)
                .expect_err("a shell that may be running something");
            assert!(err.contains("command currently running"), "{err}");
            let swept =
                teardown_idle_repo_sessions(&state, &ui, &repo, None, None, false, true).unwrap();
            assert_eq!(swept["closed_terminals"], json!(["term-100-c"]), "{swept}");
            assert_eq!(
                swept["skipped_terminals"],
                json!([{ "session_id": "term-100-b", "reason": "command_running" }]),
                "{swept}"
            );
        });
        assert!(ui.closed.lock().unwrap().is_empty());
    }

    /// A tab launched straight into an agent runs no shell command, so nothing in its output
    /// says it is busy: its peer record does.
    #[test]
    fn an_unforced_close_leaves_an_agent_at_work_alone() {
        use crate::alerts::scan::{HerdrState, HerdrStatus};
        let (_guard, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let me = std::process::id();
        let agent = |id: &str, turn: &str| {
            crate::engine::agent_bus::upsert_peer(
                &repo,
                crate::engine::agent_bus::PeerUpsert {
                    peer_id: Some(format!("claude:{turn}")),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    terminal_session_id: Some(id.into()),
                    worktree_path: repo.clone(),
                    turn_state: Some(turn.into()),
                    pid: Some(me),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(me),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        let (working, idle, reports, asks, quiet) = (
            "term-93000-1",
            "term-93000-2",
            "term-93000-3",
            "term-93000-4",
            "term-93000-5",
        );
        for (id, launcher) in [
            (working, "claude"),
            (idle, "claude"),
            (reports, "grok"),
            (asks, "agy"),
            (quiet, "manvi"),
        ] {
            register_idle_child(&state, &repo, id, launcher);
        }
        agent(working, "running");
        agent(idle, "idle");
        for (id, reported) in [
            (reports, HerdrState::Working),
            (asks, HerdrState::Blocked),
            (idle, HerdrState::Done),
        ] {
            state.orchestration.lock().sessions[id]
                .telemetry
                .0
                .lock()
                .unwrap()
                .herdr_status = Some(HerdrStatus {
                state: reported,
                detail: None,
            });
        }

        let close =
            |id: &str| close_repo_session(&state, &ui, &repo, id, None, None, false).unwrap_err();
        let err = close(working);
        assert!(err.contains("agent 'claude:running'"));
        for id in [reports, asks] {
            let err = close(id);
            assert!(err.contains("agent_at_work"), "{id}");
        }
        assert!([working, reports, asks]
            .iter()
            .all(|id| !state.orchestration.lock().sessions[*id].ended));

        let sweep = |force: bool| {
            let swept =
                teardown_idle_repo_sessions(&state, &ui, &repo, None, None, force, true).unwrap();
            let mut closed: Vec<String> =
                serde_json::from_value(swept["closed_terminals"].clone()).unwrap();
            closed.sort();
            (closed, swept["skipped_terminals"].clone())
        };
        let (closed, skipped) = sweep(false);
        assert_eq!(closed, [idle, quiet], "{skipped}");
        for id in [working, reports, asks] {
            let kept = json!({ "session_id": id, "reason": "agent_at_work" });
            assert!(skipped.as_array().unwrap().contains(&kept), "{skipped}");
        }
        assert_eq!(sweep(true).0, [working, idle, reports, asks, quiet]);

        // One that has ended is at work no more, whatever was last heard of it.
        state.orchestration.mark_ended(working, None);
        close_repo_session(&state, &ui, &repo, working, None, None, false).expect("it has ended");
    }

    /// Interrupted, an agent reports no end of its turn. Once its session is over the shell it
    /// left is idle, and only that session says so.
    #[cfg(unix)]
    #[test]
    fn an_agent_that_ended_keeps_its_terminal_open_no_longer() {
        use crate::alerts::scan::HerdrState;
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let id = "term-93100-1";
        register_idle_child(&state, &repo, id, "claude");
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report(id, event, None);
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        let status = || {
            let inner = state.orchestration.lock();
            let telemetry = inner.sessions[id].telemetry.0.lock().unwrap();
            telemetry.herdr_status.as_ref().map(|s| s.state)
        };
        let close = || close_repo_session(&state, &ui, &repo, id, None, None, false);

        // How a turn ended is news to whoever waits for it, also after the session.
        for event in ["session_start", "prompt_submitted", "turn_finished"] {
            report(event, "own");
        }
        report("session_ended", "own");
        assert_eq!(status(), Some(HerdrState::Done));

        report("session_start", "own");
        report("prompt_submitted", "own");
        report("session_ended", "another");
        assert_eq!(status(), Some(HerdrState::Working));
        let err = close().unwrap_err();
        assert!(err.contains("agent_at_work"));
        report("session_ended", "own");
        assert_eq!(status(), None);

        // Of two agents in one terminal, the end of the first is not the end of the second.
        report("session_start", "own");
        report("prompt_submitted", "own");
        report("prompt_submitted", "second");
        report("session_ended", "own");
        assert_eq!(status(), Some(HerdrState::Working));
        let err = close().unwrap_err();
        assert!(err.contains("agent_at_work"));
        report("session_ended", "second");
        assert_eq!(status(), None);
        close().expect("nobody works there");
    }

    /// Whether a send to `term-100-b` with `if_idle` finds it at work.
    #[cfg(unix)]
    fn not_idle(state: &TerminalSessions, repo: &str, token: &str) -> bool {
        why_not_sent(state, repo, token).contains("child_not_idle")
    }

    /// The code of a refusal, for the message of a failed assertion. The text behind it can name a
    /// session or a path, and those stay out of a log.
    #[cfg(unix)]
    fn code_of(refusal: &str) -> &'static str {
        const CODES: [&str; 6] = [
            "agent_at_work",
            "child_needs_human_input",
            "child_not_idle",
            "child_state_unseen",
            "human_typing_active",
            "input_pending",
        ];
        match CODES.into_iter().find(|code| refusal.contains(code)) {
            Some(code) => code,
            None if refusal.is_empty() => "sent",
            None => "none of the known codes",
        }
    }

    /// Why a send to `term-100-b` with `if_idle` did not go through; empty when it did.
    #[cfg(unix)]
    fn why_not_sent(state: &TerminalSessions, repo: &str, token: &str) -> String {
        let sent = execute(
            state,
            &TestUiSink::default(),
            OrchestrateCall::Send {
                repo_path: repo.into(),
                caller_session_id: Some("term-100-a".into()),
                caller_token: Some(token.into()),
                external_caller_id: None,
                child_session_id: "term-100-b".into(),
                input: "go on".into(),
                append_newline: None,
                submit: None,
                key: None,
                if_idle: Some(true),
                allow_raw_multiline: Some(true),
            },
        );
        sent.err().unwrap_or_default()
    }

    /// Closes `term-100-b` as a caller that does not force it.
    #[cfg(unix)]
    fn close_child(state: &TerminalSessions, repo: &str) -> Result<Value, String> {
        close_repo_session(
            state,
            &TestUiSink::default(),
            repo,
            "term-100-b",
            None,
            None,
            false,
        )
    }

    /// Puts the turns reported from terminal `id` a minute back: the session scan is not believed
    /// of one that has only just begun.
    #[cfg(unix)]
    fn began_a_minute_ago(state: &TerminalSessions, id: &str) {
        let then = Instant::now().checked_sub(Duration::from_secs(60));
        assert!(then.is_some());
        let mut inner = state.orchestration.lock();
        let agents = &mut inner.sessions.get_mut(id).unwrap().agents;
        for agent in agents.list.iter_mut().filter(|a| a.turn.is_some()) {
            agent.turn = then;
        }
    }

    /// After Escape in a turn the agent may put the interrupted prompt back on the line. Nothing
    /// is added to it until the person sends or clears the line, or the turn is seen to go on.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_prompt_back_on_the_line_is_not_added_to() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let own = "55555555-5555-4555-8555-555555555191";
        let aside = "55555555-5555-4555-8555-555555555192";
        for escape in [&b"\x1b"[..], b"\x1b[27u"] {
            // What comes after the key: (key of the person, agent, its report, line free again).
            for (key, agent, event, free) in [
                ("", own, "", false),
                // It waits for the person, as also after an interruption.
                ("", own, "idle_prompt", false),
                ("", own, "turn_interrupted", false),
                // An agent at work beside it says nothing about the person's line.
                ("", aside, "turn_finished", false),
                ("", aside, "prompt_submitted", false),
                ("\x1b[C", own, "", false),
                ("\r", own, "", true),
                ("\x03", own, "", true),
                ("\x15", own, "", true),
                ("", own, "tool_finished", true),
                ("", own, "turn_finished", true),
                ("", own, "prompt_submitted", true),
                ("", own, "session_ended", true),
            ] {
                let case = format!("{escape:?} {key:?} {agent} {event}");
                let (state, _guard, repo, token) = idle_agent("claude");
                let report = |event: &'static str, session: &str| {
                    let mut notice = hook_report("term-100-b", event, None);
                    notice.provider_session_id = Some(session.into());
                    state.orchestration.note_hook_lifecycle(&notice);
                };
                let held = || !state.orchestration.can_deliver_peer_wake("term-100-b");
                for session in [own, aside] {
                    report("session_start", session);
                    report("prompt_submitted", session);
                }
                assert!(!held(), "{case}");
                person_presses(&state, escape);
                assert!(held(), "{case}");
                interrupted_calls_are_over(&state);
                if !key.is_empty() {
                    person_presses(&state, key.as_bytes());
                }
                if !event.is_empty() {
                    report(event, agent);
                }
                assert_eq!(!held(), free, "{case}");

                // That the scan sees the agent idle does not empty the line.
                if key.is_empty() && event.is_empty() {
                    let process = StandInProcess::spawn();
                    report("turn_finished", aside);
                    began_a_minute_ago(&state, "term-100-b");
                    let _seen =
                        ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                            status: "idle".into(),
                            terminal_session_id: Some("term-100-b".into()),
                            ..scanned_claude(&repo, own, process.pid())
                        }]));
                    let why = why_not_sent(&state, &repo, &token);
                    assert!(why.contains("input_pending"), "{case}: {}", code_of(&why));
                    person_presses(&state, b"\r");
                    let why = why_not_sent(&state, &repo, &token);
                    assert!(!why.contains("input_pending"), "{case}: {}", code_of(&why));
                    assert!(!why.contains("child_not_idle"), "{case}: {}", code_of(&why));
                }
            }

            // With no turn to interrupt, Escape holds nothing back.
            let (state, _guard, repo, token) = idle_agent("claude");
            person_presses(&state, escape);
            let why = why_not_sent(&state, &repo, &token);
            assert!(
                !why.contains("input_pending"),
                "{escape:?}: {}",
                code_of(&why)
            );
            assert!(state.orchestration.can_deliver_peer_wake("term-100-b"));
        }
    }

    /// Lets the time run out in which a call stopped by the key pressed last still reports its end.
    #[cfg(unix)]
    fn interrupted_calls_are_over(state: &TerminalSessions) {
        let then = Instant::now().checked_sub(INTERRUPTED_CALL_GRACE);
        assert!(then.is_some());
        let mut inner = state.orchestration.lock();
        let agents = &mut inner.sessions.get_mut("term-100-b").unwrap().agents;
        assert!(agents.list.iter().any(|a| a.interrupted.is_some()));
        for agent in agents.list.iter_mut().filter(|a| a.interrupted.is_some()) {
            agent.interrupted = then;
        }
    }

    /// Records agent session `sid` in `term-100-b` as its hooks do, run by `process`.
    #[cfg(unix)]
    fn hooks_record(
        repo: &str,
        provider: &str,
        sid: &str,
        turn_state: &str,
        process: &crate::mcp::a2a::StandInProcess,
    ) {
        // Which record is the later one goes by the millisecond.
        std::thread::sleep(Duration::from_millis(5));
        crate::engine::agent_bus::upsert_peer(
            repo,
            crate::engine::agent_bus::PeerUpsert {
                provider: provider.into(),
                surface: "terminal".into(),
                provider_session_id: Some(sid.into()),
                terminal_session_id: Some("term-100-b".into()),
                worktree_path: repo.into(),
                turn_state: Some(turn_state.into()),
                pid: Some(process.pid()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(process.pid()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    /// An agent starts another in its own terminal. Whatever that one reports, and however it
    /// ends, the first is in its turn until it says otherwise.
    #[cfg(unix)]
    #[test]
    fn an_agent_started_by_another_does_not_end_its_turn() {
        use crate::alerts::scan::HerdrState;
        // An app started again has not heard the first one start.
        for first in ["session_start", "prompt_submitted"] {
            let (state, _guard, repo, token) = idle_agent("claude");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let status = || {
                let inner = state.orchestration.lock();
                let telemetry = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
                telemetry.herdr_status.as_ref().map(|s| s.state)
            };
            let busy = || not_idle(&state, &repo, &token);
            let close = || close_child(&state, &repo);

            report(first, "own");
            report("prompt_submitted", "own");
            for ends in [&["session_ended"][..], &["turn_finished", "session_ended"]] {
                report("session_start", "nested");
                report("prompt_submitted", "nested");
                for &event in ends {
                    report(event, "nested");
                    // Its end takes back what the hooks were known to see, until the next report.
                    report("tool_finished", "own");
                    assert!(busy(), "{first} {event}");
                    let err = close().unwrap_err();
                    assert!(err.contains("agent_at_work"), "{first} {event}");
                }
            }
            report("prompt_submitted", "nested");
            report("session_ended", "nested");
            assert_eq!(status(), Some(HerdrState::Working));

            report("turn_finished", "own");
            assert_eq!(status(), Some(HerdrState::Done));
            report("tool_finished", "own");
            assert!(!busy(), "{first}");
            close().expect("its turn is over");
        }
    }

    /// The status and a wait go by the agent that is still in its turn, unless that one was
    /// interrupted or killed: it says nothing more, and a wait for it would only run out.
    #[cfg(unix)]
    #[test]
    fn a_wait_does_not_take_the_end_of_a_started_agent_for_that_of_the_first() {
        use crate::alerts::scan::HerdrState;
        for (launcher, keys, running, hidden) in [
            ("claude", &b""[..], false, true),
            ("claude", &b"\x1b"[..], false, false),
            ("shell", &b""[..], true, true),
            // This shell marks no commands, so the first one may be gone.
            ("shell", &b""[..], false, false),
        ] {
            let case = format!("{launcher} {keys:?} {running}");
            let (state, _guard, repo, token) = idle_agent(launcher);
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let status = || {
                let inner = state.orchestration.lock();
                let telemetry = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
                telemetry.herdr_status.as_ref().map(|s| s.state)
            };
            let wait = || {
                execute(
                    &state,
                    &TestUiSink::default(),
                    OrchestrateCall::Wait {
                        repo_path: repo.clone(),
                        caller_session_id: Some("term-100-a".into()),
                        caller_token: Some(token.clone()),
                        external_caller_id: None,
                        child_session_id: Some("term-100-b".into()),
                        child_session_ids: None,
                        mode: None,
                        wait_for_ready: None,
                        quiesce_ms: None,
                        timeout_ms: Some(50),
                        pattern: None,
                        wait_for_idle: None,
                        since_seq: None,
                    },
                )
                .expect("wait")["matched_reason"]
                    .clone()
            };
            state.orchestration.lock().sessions["term-100-b"]
                .telemetry
                .0
                .lock()
                .unwrap()
                .command_running = running;
            report("session_start", "own");
            report("prompt_submitted", "own");
            if !keys.is_empty() {
                person_presses(&state, keys);
            }
            for ended in ["turn_finished", "error"] {
                report("session_start", "nested");
                report("prompt_submitted", "nested");
                report(ended, "nested");
                if hidden {
                    assert_eq!(status(), Some(HerdrState::Working), "{case} {ended}");
                    assert_ne!(wait(), "herdr_status", "{case} {ended}");
                } else {
                    assert_ne!(status(), Some(HerdrState::Working), "{case} {ended}");
                    assert_eq!(wait(), "herdr_status", "{case} {ended}");
                }
            }
            report("turn_finished", "own");
            assert_eq!(status(), Some(HerdrState::Done), "{case}");
            assert_eq!(wait(), "herdr_status", "{case}");
        }
    }

    /// The app was restarted in the turn of an agent, so all it knows is one that this agent ran
    /// since. That one was killed, and says nothing more.
    #[cfg(unix)]
    #[test]
    fn the_end_of_an_agent_unknown_since_a_restart_is_not_held_back() {
        use crate::alerts::scan::HerdrState;
        let (state, _guard, _repo, _token) = idle_agent("claude");
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        let status = || {
            let inner = state.orchestration.lock();
            let telemetry = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
            telemetry.herdr_status.as_ref().map(|s| s.state)
        };
        report("session_start", "killed");
        report("prompt_submitted", "killed");
        report("turn_finished", "own");
        assert_eq!(status(), Some(HerdrState::Done));
        // Nor is the end of its next turn, by which it is known.
        report("prompt_submitted", "own");
        assert_eq!(status(), Some(HerdrState::Working));
        report("turn_finished", "own");
        assert_eq!(status(), Some(HerdrState::Done));

        // The unknown one can also be an agent that the one at work left in the background. That
        // says nothing about the one at work.
        report("prompt_submitted", "own");
        report("turn_finished", "aside");
        for event in ["session_start", "prompt_submitted", "turn_finished"] {
            report(event, "nested");
        }
        assert_eq!(status(), Some(HerdrState::Working));
        for event in ["prompt_submitted", "turn_finished"] {
            report(event, "aside");
        }
        assert_eq!(status(), Some(HerdrState::Working));
        person_presses(&state, b"\x1b");
        assert!(!state.orchestration.can_deliver_peer_wake("term-100-b"));
    }

    /// An agent that was replaced never reports the end of its turn. The one in its place does.
    #[cfg(unix)]
    #[test]
    fn an_agent_in_the_place_of_another_ends_the_turn_there() {
        // Interrupted, then a new conversation: one turn of it is enough. Without a key, as after
        // a kill, a second prompt says that it is not an agent the first one started.
        for (keys, turns) in [
            (&b"\x1b"[..], 1),
            (&b"\x1b[27u"[..], 1),
            (&b"\x03"[..], 1),
            (&b""[..], 2),
        ] {
            let (state, _guard, repo, token) = idle_agent("codex");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.label = "Codex".into();
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            report("session_start", "own");
            report("prompt_submitted", "own");
            if !keys.is_empty() {
                person_presses(&state, keys);
            }
            report("session_start", "next");
            for turn in 1..=turns {
                report("prompt_submitted", "next");
                assert!(not_idle(&state, &repo, &token), "{keys:?} {turn}");
                let err = close_child(&state, &repo).unwrap_err();
                assert!(err.contains("agent_at_work"), "{keys:?} {turn}");
                report("turn_finished", "next");
            }
            assert!(!not_idle(&state, &repo, &token), "{keys:?}");
            // Its own turn is kept like the first one's was.
            report("prompt_submitted", "next");
            report("session_start", "nested");
            report("prompt_submitted", "nested");
            report("turn_finished", "nested");
            assert!(not_idle(&state, &repo, &token), "{keys:?}");
            report("turn_finished", "next");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// An agent runs others as tool calls while it is in a turn. A second run that goes on with
    /// the conversation of the first is no sign that the agent is gone.
    #[cfg(unix)]
    #[test]
    fn an_agent_run_twice_by_another_does_not_take_its_place() {
        // Antigravity reports no start and no end of a run, the other agent each start. Where one
        // process gets every prompt, what the first agent does in between tells.
        for (antigravity, starts_each, between) in [
            (true, false, None),
            (true, false, Some("tool_finished")),
            (false, true, None),
            (false, false, Some("tool_finished")),
            (false, false, Some("permission_request")),
        ] {
            let (state, _guard, repo, token) = idle_agent("claude");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, Some("aa"));
                notice.provider_session_id = Some(session.into());
                if antigravity && session == "nested" {
                    notice.fully_idle = Some(event != "prompt_submitted");
                }
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let case = format!("{antigravity} {starts_each} {between:?}");
            report("session_start", "own");
            report("prompt_submitted", "own");
            for run in 0..3 {
                if starts_each || (run == 0 && !antigravity) {
                    report("session_start", "nested");
                }
                report("prompt_submitted", "nested");
                report("turn_finished", "nested");
                assert!(not_idle(&state, &repo, &token), "{case} {run}");
                let err = close_child(&state, &repo).unwrap_err();
                assert!(err.contains("agent_at_work"), "{case} {run}");
                if let Some(event) = between {
                    report(event, "own");
                    report("tool_finished", "own");
                }
            }
            report("turn_finished", "own");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// Between turns an agent has none to protect, and Antigravity reports no end of a
    /// conversation: the one that the person goes on with has its own turn from its first prompt.
    #[cfg(unix)]
    #[test]
    fn a_new_conversation_has_its_own_turn_from_its_first_prompt() {
        let (state, _guard, repo, token) = idle_agent("agy");
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            if session != "nested" {
                notice.label = "Antigravity".into();
                notice.fully_idle = Some(event != "prompt_submitted");
            }
            state.orchestration.note_hook_lifecycle(&notice);
        };
        let line_in_use = || state.orchestration.lock().sessions["term-100-b"].human_dirty_prompt;
        for (turn, session) in ["one", "two", "one", "two"].into_iter().enumerate() {
            report("prompt_submitted", session);
            for _ in 0..2 {
                report("session_start", "nested");
                report("prompt_submitted", "nested");
                report("turn_finished", "nested");
                assert!(not_idle(&state, &repo, &token), "{turn}");
                let err = close_child(&state, &repo).unwrap_err();
                assert!(err.contains("agent_at_work"), "{turn}");
            }
            report("turn_finished", session);
            assert!(!not_idle(&state, &repo, &token), "{turn}");
        }

        // An agent left running in the background does not take the line the person types on.
        person_presses(&state, b"partial");
        assert!(line_in_use());
        report("session_start", "nested");
        report("prompt_submitted", "nested");
        assert!(line_in_use());
        report("prompt_submitted", "two");
        assert!(!line_in_use());
        report("turn_finished", "nested");
        assert!(not_idle(&state, &repo, &token));
        report("turn_finished", "two");
        close_child(&state, &repo).expect("its turn is over");
    }

    /// Escape also closes a menu or leaves an edit mode, and the turn goes on. What the agent does
    /// next says so.
    #[cfg(unix)]
    #[test]
    fn a_key_that_interrupted_nothing_gives_no_other_agent_the_place() {
        // The agent asked for permission or got a prompt, or a call of it ended too late to be the
        // one the key stopped: before it runs another one, or after.
        for (agent, waits_before, before, waits_after, after) in [
            ("Codex", false, Some("permission_request"), false, None),
            ("Codex", true, Some("tool_finished"), false, None),
            (
                "Codex",
                false,
                Some("tool_finished"),
                true,
                Some("tool_finished"),
            ),
            ("Codex", false, None, true, Some("tool_finished")),
            ("Codex", false, None, false, Some("permission_request")),
            ("Codex", false, None, false, Some("prompt_submitted")),
            ("Claude Code", false, None, true, Some("tool_finished")),
        ] {
            let (state, _guard, repo, token) = idle_agent("claude");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, Some("aa"));
                notice.label = agent.into();
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let case = format!("{agent} {waits_before} {before:?} {waits_after} {after:?}");
            report("session_start", "own");
            report("prompt_submitted", "own");
            person_presses(&state, b"\x1b");
            if waits_before {
                interrupted_calls_are_over(&state);
            }
            if let Some(event) = before {
                report(event, "own");
                report("tool_finished", "own");
            }
            // One tool call can run several.
            for nested in ["nested", "later"] {
                report("session_start", nested);
                report("prompt_submitted", nested);
                report("turn_finished", nested);
            }
            if waits_after {
                interrupted_calls_are_over(&state);
            }
            if let Some(event) = after {
                report(event, "own");
                report("tool_finished", "own");
                report("prompt_submitted", "nested");
                report("turn_finished", "nested");
            }
            assert!(not_idle(&state, &repo, &token), "{case}");
            let err = close_child(&state, &repo).unwrap_err();
            assert!(err.contains("agent_at_work"), "{case}");
            report("turn_finished", "own");
            assert!(!not_idle(&state, &repo, &token), "{case}");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// A background script of the first agent runs another one, and the person clears the
    /// conversation meanwhile. The new one is in its own turn, whenever the other one ends.
    #[cfg(unix)]
    #[test]
    fn a_turn_after_a_cleared_conversation_outlasts_a_background_agents() {
        let (state, _guard, repo, token) = idle_agent("claude");
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        for (event, session) in [
            ("session_start", "own"),
            ("prompt_submitted", "own"),
            ("turn_finished", "own"),
            ("session_start", "background"),
            ("prompt_submitted", "background"),
            ("session_ended", "own"),
            ("session_start", "next"),
            ("prompt_submitted", "next"),
        ] {
            report(event, session);
        }
        report("turn_finished", "background");
        assert!(not_idle(&state, &repo, &token));
        let err = close_child(&state, &repo).unwrap_err();
        assert!(err.contains("agent_at_work"));
        report("turn_finished", "next");
        assert!(!not_idle(&state, &repo, &token));
        close_child(&state, &repo).expect("its turn is over");
    }

    /// The dialog of an agent goes with it. It holds neither the shell nor the next agent there.
    #[cfg(unix)]
    #[test]
    fn an_agent_killed_at_its_dialog_leaves_none_open() {
        for asks in [
            &["permission_prompt"][..],
            &["permission_request"],
            &["permission_request", "permission_prompt"],
        ] {
            let (state, _guard, repo, _token) = idle_agent("shell");
            let prints = |bytes: &[u8]| {
                state
                    .orchestration
                    .observe_output_from_host("term-100-b", bytes);
                let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
                let sync = state.orchestration.sync_screen("term-100-b", patient);
                assert!(sync.caught_up);
            };
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            prints(b"\x1b]133;C\x07");
            report("session_start", "own");
            report("prompt_submitted", "own");
            for &event in asks {
                report(event, "own");
            }
            assert!(!state.orchestration.can_deliver_peer_wake("term-100-b"));
            prints(b"\x1b]133;D;137\x07\x1b]133;A\x07");
            assert!(
                state.orchestration.can_deliver_peer_wake("term-100-b"),
                "{asks:?}"
            );
            // What the next one reports counts.
            prints(b"\x1b]133;C\x07");
            report("session_start", "next");
            report("prompt_submitted", "next");
            {
                let inner = state.orchestration.lock();
                let tel = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
                let status = tel.herdr_status.as_ref().map(|s| s.state);
                assert_eq!(status, Some(crate::alerts::scan::HerdrState::Working));
            }
            prints(b"\x1b]133;D;137\x07\x1b]133;A\x07");
            close_child(&state, &repo).expect("the shell runs nothing");
        }
    }

    /// Reports alone cannot tell an agent that was interrupted or killed from one that works on
    /// while another one it runs reports. Its record and its process can, for a send as for a close.
    #[cfg(unix)]
    #[test]
    fn whether_a_turn_in_doubt_goes_on_is_for_the_session_scan_to_say() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let sid = "55555555-5555-4555-8555-555555555161";
        // Escape only closed a menu, or the other one gets two prompts in one run.
        for (kind, keys, prompts) in [
            ("codex", &b"\x1b"[..], 1),
            ("agy", &b"\x1b"[..], 1),
            ("claude", &b"\x1b"[..], 1),
            ("codex", &b""[..], 2),
            ("claude", &b""[..], 2),
        ] {
            let (state, _guard, repo, token) = idle_agent(kind);
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let process = StandInProcess::spawn();
            hooks_record(&repo, kind, sid, "working", &process);
            let live = crate::insights::LiveSession {
                terminal_session_id: Some("term-100-b".into()),
                ..scanned_claude(&repo, sid, process.pid())
            };
            let live = (kind == "claude").then_some(live);
            let seen = ObservationOverride::set(claude_scan(live.into_iter().collect()));
            report("session_start", sid);
            report("prompt_submitted", sid);
            if !keys.is_empty() {
                person_presses(&state, keys);
            }
            report("session_start", "nested");
            for _ in 0..prompts {
                report("prompt_submitted", "nested");
                report("turn_finished", "nested");
            }
            assert!(not_idle(&state, &repo, &token), "{kind} {prompts}");
            let err = close_child(&state, &repo).unwrap_err();
            assert!(err.contains("agent_at_work"), "{kind} {prompts}");

            drop(seen);
            drop(process);
            let _seen = ObservationOverride::set(claude_scan(Vec::new()));
            assert!(!not_idle(&state, &repo, &token), "{kind} {prompts}");
            close_child(&state, &repo).expect("its process is gone");
        }
    }

    /// Codex runs a new conversation in the same process, and nothing records the end of a turn
    /// that was interrupted. The kind that its hooks name is a guess where it was started by hand.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_conversation_is_over_once_its_process_went_on_to_another() {
        use crate::insights::live_sessions::{claude_scan, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let [own, next] = [1, 2].map(|n| format!("55555555-5555-4555-8555-55555555517{n}"));
        for (kind, reported) in [("codex", false), ("codex", true), ("claude", false)] {
            let (state, _guard, repo, token) = idle_agent("codex");
            let process = StandInProcess::spawn();
            let _seen = ObservationOverride::set(claude_scan(Vec::new()));
            let report = |event: &'static str, session: &str| {
                // The report of an interruption changes nothing in the agent's record.
                let recorded = if matches!(event, "prompt_submitted" | "turn_interrupted") {
                    "working"
                } else {
                    "idle"
                };
                hooks_record(&repo, kind, session, recorded, &process);
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            report("session_start", &own);
            report("prompt_submitted", &own);
            person_presses(&state, b"\x1b");
            if reported {
                began_a_minute_ago(&state, "term-100-b");
                report("turn_interrupted", &own);
            }
            report("session_start", &next);
            report("prompt_submitted", &next);
            assert!(not_idle(&state, &repo, &token), "{kind}");
            report("turn_finished", &next);
            assert!(!not_idle(&state, &repo, &token), "{kind}");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// An agent can clear the line that an interrupted prompt was put back on. The next Escape is
    /// then not for that turn, just as when the person clears it.
    #[cfg(unix)]
    #[test]
    fn a_line_that_an_agent_cleared_holds_nothing_of_the_turn_before() {
        for cleared_by in [InputOrigin::Human, InputOrigin::Orchestrator] {
            let (state, _guard, _repo, _token) = idle_agent("codex");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let held = || {
                let inner = state.orchestration.lock();
                inner.sessions["term-100-b"].agents.prompt_put_back.clone()
            };
            report("session_start", "own");
            report("prompt_submitted", "own");
            person_presses(&state, b"\x1b");
            began_a_minute_ago(&state, "term-100-b");
            report("turn_interrupted", "own");
            assert_eq!(held(), ["own"], "{cleared_by:?}");
            state
                .orchestration
                .note_input_with_origin("term-100-b", b"\x03", cleared_by);
            assert!(held().is_empty(), "{cleared_by:?}");
            report("session_start", "next");
            report("prompt_submitted", "next");
            person_presses(&state, b"\x1b");
            assert!(held().contains(&"next".into()), "{cleared_by:?}");
            report("turn_finished", "next");
            assert!(held().is_empty(), "{cleared_by:?}");
        }
    }

    /// A send that waits for an idle agent finds out what a close does: the turn reported last was
    /// interrupted, or its agent was killed and another one took its place.
    #[cfg(unix)]
    #[test]
    fn a_send_when_idle_goes_through_once_the_scan_says_that_a_turn_is_over() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let sid = "55555555-5555-4555-8555-555555555181";
        let report_to = |state: &TerminalSessions, event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            if session == "next" {
                notice.label = "Antigravity".into();
                notice.fully_idle = Some(event != "prompt_submitted");
            }
            state.orchestration.note_hook_lifecycle(&notice);
        };

        let (state, _guard, repo, token) = idle_agent("claude");
        let process = StandInProcess::spawn();
        report_to(&state, "session_start", sid);
        report_to(&state, "prompt_submitted", sid);
        began_a_minute_ago(&state, "term-100-b");
        for (status, busy) in [("busy", true), ("idle", false)] {
            let _seen = ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                status: status.into(),
                terminal_session_id: Some("term-100-b".into()),
                ..scanned_claude(&repo, sid, process.pid())
            }]));
            assert_eq!(not_idle(&state, &repo, &token), busy, "{status}");
        }

        // Antigravity reports no start, so its prompts do not say that the first one is gone.
        let (state, _guard, repo, token) = idle_agent("agy");
        let _seen = ObservationOverride::set(claude_scan(Vec::new()));
        let process = StandInProcess::spawn();
        hooks_record(&repo, "codex", sid, "working", &process);
        report_to(&state, "session_start", sid);
        report_to(&state, "prompt_submitted", sid);
        for _ in 0..3 {
            report_to(&state, "prompt_submitted", "next");
            report_to(&state, "turn_finished", "next");
        }
        began_a_minute_ago(&state, "term-100-b");
        assert!(not_idle(&state, &repo, &token));
        drop(process);
        assert!(!not_idle(&state, &repo, &token));
        close_child(&state, &repo).expect("its process is gone");
    }

    /// Antigravity reports no start, so its prompts do not say that an agent without a record was
    /// killed there. A key pressed before one of them does.
    #[cfg(unix)]
    #[test]
    fn a_killed_agent_without_a_record_goes_with_a_key_before_antigravitys_next_prompt() {
        use crate::insights::live_sessions::{claude_scan, ObservationOverride};
        let (state, _guard, repo, token) = idle_agent("agy");
        let _seen = ObservationOverride::set(claude_scan(Vec::new()));
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            if session == "next" {
                notice.label = "Antigravity".into();
                notice.fully_idle = Some(event != "prompt_submitted");
            }
            state.orchestration.note_hook_lifecycle(&notice);
        };
        report("session_start", "killed");
        report("prompt_submitted", "killed");
        for _ in 0..3 {
            report("prompt_submitted", "next");
            report("turn_finished", "next");
            assert!(not_idle(&state, &repo, &token));
        }
        // The line is cleared, so only an agent at work can refuse the send.
        person_presses(&state, b"\x1b");
        person_presses(&state, b"\x15");
        report("prompt_submitted", "next");
        report("turn_finished", "next");
        let why = why_not_sent(&state, &repo, &token);
        assert!(!why.contains("input_pending"), "{}", code_of(&why));
        assert!(!why.contains("child_not_idle"), "{}", code_of(&why));
        close_child(&state, &repo).expect("it was interrupted");
    }

    /// A call that the key stopped reports its end late, and so may the turn itself. Neither puts
    /// an interrupted agent back in its turn.
    #[cfg(unix)]
    #[test]
    fn a_late_report_of_an_interrupted_agent_does_not_bring_its_turn_back() {
        for late in [&["tool_finished"][..], &["turn_finished", "tool_finished"]] {
            let (state, _guard, repo, token) = idle_agent("codex");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, Some("aa"));
                notice.label = "Codex".into();
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            report("session_start", "own");
            report("prompt_submitted", "own");
            person_presses(&state, b"\x1b");
            report("session_start", "next");
            report("prompt_submitted", "next");
            if late.len() > 1 {
                interrupted_calls_are_over(&state);
            }
            for &event in late {
                report(event, "own");
            }
            report("turn_finished", "next");
            assert!(!not_idle(&state, &repo, &token), "{late:?}");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// Any number of agents may report from a terminal. The one in its turn is not the one that is
    /// forgotten for them.
    #[cfg(unix)]
    #[test]
    fn many_agents_in_one_terminal_do_not_push_out_the_one_at_work() {
        let (state, _guard, repo, token) = idle_agent("codex");
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, Some("aa"));
            notice.label = "Codex".into();
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        report("session_start", "own");
        report("prompt_submitted", "own");
        person_presses(&state, b"\x1b");
        for ends in [true, false] {
            for n in 0..MAX_AGENTS_HERE + 4 {
                let nested = format!("nested-{ends}-{n}");
                report("session_start", &nested);
                report("prompt_submitted", &nested);
                if ends {
                    report("turn_finished", &nested);
                }
            }
        }
        assert!(
            state.orchestration.lock().sessions["term-100-b"]
                .agents
                .list
                .len()
                <= MAX_AGENTS_HERE
        );
        interrupted_calls_are_over(&state);
        report("tool_finished", "own");
        assert!(not_idle(&state, &repo, &token));
        // The rest were tool calls of that turn, killed or not.
        report("turn_finished", "own");
        assert!(!not_idle(&state, &repo, &token));
    }

    /// Which agent a full list forgets: neither the one that works after an interrupted
    /// conversation, nor the person's own while it waits for a prompt.
    #[test]
    fn a_full_list_of_agents_forgets_none_that_matters() {
        let now = Instant::now();
        let said = |agents: &mut AgentsHere, session: &str, events: &[&str]| {
            for event in events {
                agents.note(event, session, false, false, now);
            }
        };
        let works = |agents: &AgentsHere, session: &str| {
            let agent = agents.list.iter().find(|agent| agent.session == session);
            agent.is_some_and(|agent| agent.turn.is_some() && !agent.in_doubt)
        };
        let started = ["session_start", "prompt_submitted"];

        let mut agents = AgentsHere::default();
        said(&mut agents, "interrupted", &started);
        agents.key_pressed(now);
        said(&mut agents, "own", &started);
        for n in 0..MAX_AGENTS_HERE + 4 {
            said(&mut agents, &format!("killed-{n}"), &started);
        }
        assert!(works(&agents, "own"));

        // Those it ran as tool calls ended their turns, or were killed in them.
        for ended in [true, false] {
            let mut agents = AgentsHere::default();
            said(&mut agents, "own", &started);
            for n in 1..MAX_AGENTS_HERE {
                let nested = format!("nested-{n}");
                said(&mut agents, &nested, &started);
                if ended {
                    said(&mut agents, &nested, &["turn_finished"]);
                }
            }
            said(&mut agents, "own", &["turn_finished"]);
            said(&mut agents, "background", &started);
            said(&mut agents, "own", &["prompt_submitted"]);
            said(&mut agents, "background", &["turn_finished"]);
            assert!(works(&agents, "own"), "{ended}");
        }
    }

    /// The hold after Escape ends with the turn it was for, whoever has the line, and an Escape that
    /// no turn can have been meant by starts none.
    #[test]
    fn the_hold_after_escape_ends_with_the_turn_it_was_for() {
        let now = Instant::now();
        let note = |agents: &mut AgentsHere, event: &str, session: &str| {
            agents.note(event, session, false, false, now);
        };
        let held = |agents: &AgentsHere| !agents.prompt_put_back.is_empty();

        // A new conversation does not have the line in its first turn: the one before it does.
        for ends in ["tool_finished", "turn_finished", "error", "gone"] {
            let mut agents = AgentsHere::default();
            for event in ["prompt_submitted", "turn_finished"] {
                note(&mut agents, event, "one");
            }
            note(&mut agents, "prompt_submitted", "two");
            assert!(!agents.has_line(Some("two")));
            agents.escape_pressed();
            assert!(held(&agents), "{ends}");
            note(&mut agents, "idle_prompt", "one");
            assert!(held(&agents), "{ends}");
            if ends == "gone" {
                agents.end("two");
            } else {
                note(&mut agents, ends, "two");
            }
            assert!(!held(&agents), "{ends}");
        }

        // One that was killed as a tool call is in no turn, once the agent that ran it is done.
        let mut agents = AgentsHere::default();
        note(&mut agents, "prompt_submitted", "main");
        note(&mut agents, "prompt_submitted", "killed");
        note(&mut agents, "turn_finished", "main");
        agents.escape_pressed();
        assert!(!held(&agents));

        // What an agent at work beside it starts says nothing about the person's line.
        let mut agents = AgentsHere::default();
        note(&mut agents, "prompt_submitted", "own");
        note(&mut agents, "prompt_submitted", "aside");
        agents.escape_pressed();
        note(&mut agents, "session_start", "run by aside");
        assert!(held(&agents));
        note(&mut agents, "turn_finished", "own");
        assert!(!held(&agents));
    }

    /// Where the Escape can have been for more than one agent, what one of them reports says nothing
    /// about the line of another: the hold stays until each of them has shown that it is not on it.
    #[test]
    fn the_hold_after_escape_stays_for_every_agent_it_can_have_been_for() {
        let start = Instant::now();
        let later = start + INTERRUPTED_CALL_GRACE;
        let note = |agents: &mut AgentsHere, event: &str, session: &str| {
            agents.note(event, session, false, false, later);
        };
        let escape = |agents: &mut AgentsHere| {
            agents.key_pressed(start);
            agents.escape_pressed();
        };
        let held = |agents: &AgentsHere| !agents.prompt_put_back.is_empty();

        // A new conversation without the line, and another agent at work beside it.
        for ends in ["tool_finished", "turn_finished", "error", "gone"] {
            let mut agents = AgentsHere::default();
            for event in ["prompt_submitted", "turn_finished"] {
                note(&mut agents, event, "one");
            }
            note(&mut agents, "prompt_submitted", "two");
            note(&mut agents, "prompt_submitted", "aside");
            escape(&mut agents);
            // What one of them starts does not say that the other went on.
            note(&mut agents, "session_start", "run by aside");
            assert!(held(&agents), "{ends}");
            if ends == "gone" {
                agents.end("aside");
            } else {
                note(&mut agents, ends, "aside");
            }
            assert!(held(&agents), "{ends}");
            note(&mut agents, "turn_finished", "two");
            assert!(!held(&agents), "{ends}");
        }

        // A prompt of another agent after a first Escape puts the one that has the line in doubt.
        // The next Escape can still have been for it, whether the other one is in its turn or not.
        for other_is_done in [false, true] {
            let mut agents = AgentsHere::default();
            note(&mut agents, "prompt_submitted", "own");
            escape(&mut agents);
            note(&mut agents, "prompt_submitted", "other");
            assert!(agents.find("own").unwrap().in_doubt);
            if other_is_done {
                note(&mut agents, "turn_finished", "other");
            }
            escape(&mut agents);
            assert!(held(&agents), "{other_is_done}");
            note(&mut agents, "turn_finished", "other");
            assert!(held(&agents), "{other_is_done}");
            note(&mut agents, "tool_finished", "own");
            assert!(!held(&agents), "{other_is_done}");
        }
    }

    /// Codex says that a turn was interrupted. The prompt may be back on the line, so the tab stays
    /// held for that Escape. A later one, in a new conversation, is not for the turn that is over:
    /// it holds the tab until the turn that it is for goes on. Without the report nothing says so.
    #[test]
    fn an_escape_is_not_for_a_turn_that_was_reported_interrupted() {
        // Each thing that happens comes well after the one before it.
        let now = std::cell::Cell::new(Instant::now());
        let time = || {
            now.set(now.get() + INTERRUPTION_REPORT_GRACE);
            now.get()
        };
        let note = |agents: &mut AgentsHere, event: &str, session: &str| {
            agents.note(event, session, false, false, time());
        };
        let escape = |agents: &mut AgentsHere| {
            agents.key_pressed(time());
            agents.escape_pressed();
        };
        let held = |agents: &AgentsHere| {
            let held = agents.prompt_put_back.clone();
            // What is noted about one that is held goes with the hold.
            assert!(agents.over_before.iter().all(|over| held.contains(over)));
            held
        };
        // An agent was interrupted, and the person sent something else.
        let interrupted = |reported: bool| {
            let mut agents = AgentsHere::default();
            note(&mut agents, "prompt_submitted", "own");
            escape(&mut agents);
            if reported {
                note(&mut agents, "turn_interrupted", "own");
            }
            assert_eq!(held(&agents), ["own"], "{reported}");
            agents.line_typed_on();
            agents
        };

        for reported in [true, false] {
            let mut agents = interrupted(reported);
            for turn in ["first", "second"] {
                note(&mut agents, "prompt_submitted", "next");
                escape(&mut agents);
                assert!(held(&agents).contains(&"next".into()), "{turn}");
                note(&mut agents, "turn_finished", "next");
                assert_eq!(held(&agents).is_empty(), reported, "{turn}");
                agents.line_typed_on();
            }
        }

        // The new conversation runs an agent as a tool call after an Escape that closed a menu. That
        // puts its own turn in doubt, and the next Escape can still be for it.
        let mut agents = interrupted(true);
        note(&mut agents, "prompt_submitted", "next");
        escape(&mut agents);
        for event in ["session_start", "prompt_submitted", "turn_finished"] {
            note(&mut agents, event, "nested");
        }
        agents.end("nested");
        note(&mut agents, "tool_finished", "next");
        assert!(held(&agents).is_empty());
        escape(&mut agents);
        assert!(!held(&agents).is_empty());

        // There the next Escape is for the new conversation, and the agent it ran ends after it. That
        // says nothing about the line, whether or not the interruption was reported by then.
        for reported in [true, false] {
            let mut agents = interrupted(true);
            for event in ["session_start", "prompt_submitted"] {
                note(&mut agents, event, "next");
            }
            agents.key_pressed(time());
            for event in ["session_start", "prompt_submitted"] {
                note(&mut agents, event, "nested");
            }
            escape(&mut agents);
            if reported {
                note(&mut agents, "turn_interrupted", "next");
            }
            note(&mut agents, "turn_finished", "nested");
            agents.end("nested");
            assert_eq!(held(&agents), ["own"], "{reported}");
        }

        // The report comes after the first prompt of the new conversation: that turn goes on.
        let mut agents = interrupted(false);
        note(&mut agents, "prompt_submitted", "next");
        note(&mut agents, "turn_interrupted", "own");
        escape(&mut agents);
        assert_eq!(held(&agents), ["own", "next"]);

        // The person sent nothing after the Escape, and an agent in the background gets a prompt:
        // what that one does says nothing about the line.
        let mut agents = AgentsHere::default();
        note(&mut agents, "prompt_submitted", "own");
        escape(&mut agents);
        note(&mut agents, "turn_interrupted", "own");
        note(&mut agents, "prompt_submitted", "aside");
        escape(&mut agents);
        note(&mut agents, "turn_finished", "aside");
        assert_eq!(held(&agents), ["own"]);

        // That agent is new, so the hold ended with its prompt. The next Escape brings it back.
        let mut agents = AgentsHere::default();
        note(&mut agents, "prompt_submitted", "own");
        for event in ["turn_interrupted", "prompt_submitted", "turn_finished"] {
            escape(&mut agents);
            let who = if event == "turn_interrupted" {
                "own"
            } else {
                "aside"
            };
            note(&mut agents, event, who);
        }
        assert_eq!(held(&agents), ["own"]);

        // No agent is in a turn as far as was reported, or the interrupted one was taken up again.
        let mut agents = interrupted(true);
        note(&mut agents, "prompt_submitted", "next");
        note(&mut agents, "turn_finished", "next");
        escape(&mut agents);
        assert_eq!(held(&agents), ["own"]);
        agents.line_typed_on();
        note(&mut agents, "prompt_submitted", "next");
        note(&mut agents, "session_start", "own");
        escape(&mut agents);
        note(&mut agents, "turn_finished", "next");
        assert_eq!(held(&agents), ["own"]);

        // It is about an earlier turn of the same conversation, or that conversation goes on: the
        // Escape can be for that one, also when it has started another agent.
        for goes_on in ["prompt_submitted", "tool_finished"] {
            let mut agents = interrupted(goes_on == "tool_finished");
            note(&mut agents, goes_on, "own");
            agents.key_pressed(now.get());
            if goes_on == "prompt_submitted" {
                agents.note("turn_interrupted", "own", false, false, now.get());
            }
            for event in ["prompt_submitted", "turn_finished"] {
                note(&mut agents, event, "nested");
            }
            escape(&mut agents);
            assert!(held(&agents).contains(&"own".into()), "{goes_on}");
        }
    }

    /// An agent waits in the background while a command of the shell runs any number of others.
    /// That it is in the background is not forgotten for them: its next prompt comes while that
    /// command runs, and the turn is not over with the command.
    #[test]
    fn a_full_list_of_agents_still_knows_which_wait_in_the_background() {
        let now = Instant::now();
        let mut agents = AgentsHere::default();
        // The first one has the person's line, which would keep it in the list by itself.
        for waits in ["first", "aside"] {
            agents.note("session_start", waits, false, false, now);
        }
        for n in 0..MAX_AGENTS_HERE + 4 {
            let nested = format!("nested-{n}");
            for event in ["session_start", "prompt_submitted", "turn_finished"] {
                agents.note(event, &nested, false, true, now);
            }
        }
        assert_eq!(agents.list.len(), MAX_AGENTS_HERE);
        agents.note("prompt_submitted", "aside", false, true, now);
        let aside = agents.find("aside").expect("it got a prompt");
        assert!(aside.in_turn());
        assert!(!aside.in_command);
        // One that ran in the command is over with it.
        let last = format!("nested-{}", MAX_AGENTS_HERE + 3);
        agents.note("prompt_submitted", &last, false, true, now);
        assert!(agents.find(&last).is_some_and(|agent| agent.in_command));
    }

    /// After a restart of the app, that an agent it does not know ended its turn is not forgotten
    /// when another one does the same. What the first one ran and was killed does not work on.
    #[test]
    fn the_end_of_an_unknown_agent_is_kept_beside_that_of_another() {
        let now = Instant::now();
        let mut agents = AgentsHere::default();
        for event in ["session_start", "prompt_submitted"] {
            agents.note(event, "killed", false, false, now);
        }
        for ended in ["own", "aside"] {
            agents.note("turn_finished", ended, false, false, now);
        }
        for ended in ["own", "aside"] {
            agents.note("prompt_submitted", ended, false, false, now);
            agents.note("turn_finished", ended, false, false, now);
            assert!(!agents.works_beside(ended, false, false), "{ended}");
        }
        // The list has an end.
        for n in 0..MAX_AGENTS_HERE + 4 {
            agents.note("turn_finished", &format!("gone-{n}"), false, false, now);
        }
        assert_eq!(agents.ended_unknown.len(), MAX_AGENTS_HERE);
    }

    /// An agent killed in a shell reports no end of its turn. The shell's next prompt says it.
    #[cfg(unix)]
    #[test]
    fn a_shell_back_at_its_prompt_is_in_no_agents_turn() {
        let (state, _guard, _repo, _token) = idle_agent("shell");
        // The shell runs the command that the agent is.
        {
            let inner = state.orchestration.lock();
            let mut tel = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
            tel.command_running = true;
        }
        for event in ["session_start", "prompt_submitted"] {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        }
        let in_turn = |running: bool| {
            let inner = state.orchestration.lock();
            let rec = &inner.sessions["term-100-b"];
            let mut tel = rec.telemetry.0.lock().unwrap();
            tel.prompt_key = Some("key".into());
            tel.command_running = running;
            let mut agents = rec.agents.list.iter();
            agents.any(|agent| agent.in_turn() && !command_is_over(agent, &tel))
        };
        assert!(in_turn(true));
        assert!(!in_turn(false));

        // An interrupted prompt that it put back on its line is gone with it.
        let held = || {
            !state.orchestration.lock().sessions["term-100-b"]
                .agents
                .prompt_put_back
                .is_empty()
        };
        person_presses(&state, b"\x1b");
        assert!(held());

        // The next agent is not one it started, and leaves nothing of it behind.
        let prints = |bytes: &[u8]| {
            state
                .orchestration
                .observe_output_from_host("term-100-b", bytes);
            let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
            let sync = state.orchestration.sync_screen("term-100-b", patient);
            assert!(sync.caught_up);
        };
        prints(b"\x1b]133;D;137\x07\x1b]133;A\x07\x1b]6973;prompt;key\x07");
        assert!(!held());
        prints(b"\x1b]133;C\x07");
        for event in ["session_start", "prompt_submitted", "session_ended"] {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some("next".into());
            state.orchestration.note_hook_lifecycle(&notice);
        }
        let inner = state.orchestration.lock();
        let tel = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
        assert!(tel.herdr_status.is_none());
    }

    /// A shell runs an agent in the background and is back at its line. That is not the end of a
    /// turn that began there, whatever is printed meanwhile.
    #[cfg(unix)]
    #[test]
    fn an_agent_in_the_background_of_a_shell_is_in_its_turn_until_its_end() {
        use crate::alerts::scan::HerdrState;
        use crate::insights::live_sessions::{claude_scan, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let runs: &[u8] = b"\x1b]133;C\x07";
        let is_over: &[u8] = b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]6973;prompt;key\x07";
        let sid = "55555555-5555-4555-8555-555555555191";
        let (state, _guard, repo, _token) = idle_agent("shell");
        let _seen = ObservationOverride::set(claude_scan(Vec::new()));
        let prints = |bytes: &[u8]| {
            state
                .orchestration
                .observe_output_from_host("term-100-b", bytes);
            let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
            let sync = state.orchestration.sync_screen("term-100-b", patient);
            assert!(sync.caught_up);
        };
        let report = |event: &'static str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(sid.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        // What a send with `if_idle` and a close ask.
        let works = || {
            let seen = agents_in_terminals(&state, &repo).unwrap();
            let inner = state.orchestration.lock();
            let rec = &inner.sessions["term-100-b"];
            let tel = rec.telemetry.0.lock().unwrap();
            agent_reports_work("term-100-b", rec, &tel, &seen)
        };

        prints(runs);
        prints(is_over);
        report("session_start");
        report("prompt_submitted");
        prints(b"what the agent prints");
        prints(runs);
        prints(is_over);
        {
            let inner = state.orchestration.lock();
            let tel = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
            let status = tel.herdr_status.as_ref().map(|s| s.state);
            assert_eq!(status, Some(HerdrState::Working));
        }
        assert!(works());
        let err = close_child(&state, &repo).unwrap_err();
        assert!(err.contains("agent_at_work"));
        report("turn_finished");
        assert!(!works());

        // A script started it and ended after its prompt. The shell cannot tell that from a kill.
        prints(runs);
        report("session_start");
        report("prompt_submitted");
        let process = StandInProcess::spawn();
        hooks_record(&repo, "codex", sid, "working", &process);
        prints(is_over);
        assert!(works());
        drop(process);
        assert!(!works());
        close_child(&state, &repo).expect("its process is gone");
    }

    /// An agent in the background gets a prompt while the shell runs something else. The end of that
    /// command is not the end of the turn, unless the agent was started again in it.
    #[cfg(unix)]
    #[test]
    fn a_command_beside_an_agent_in_the_background_does_not_end_its_turn() {
        use crate::alerts::scan::HerdrState;
        let runs: &[u8] = b"\x1b]133;C\x07";
        let is_over: &[u8] = b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]6973;prompt;key\x07";
        let (state, _guard, repo, _token) = idle_agent("shell");
        let prints = |bytes: &[u8]| {
            state
                .orchestration
                .observe_output_from_host("term-100-b", bytes);
            let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
            let sync = state.orchestration.sync_screen("term-100-b", patient);
            assert!(sync.caught_up);
        };
        let report = |event: &'static str| {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        };
        let status = || {
            let inner = state.orchestration.lock();
            let tel = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
            tel.herdr_status.as_ref().map(|s| s.state)
        };

        prints(runs);
        prints(is_over);
        report("session_start");
        prints(runs);
        report("prompt_submitted");
        prints(is_over);
        assert_eq!(status(), Some(HerdrState::Working));
        let err = close_child(&state, &repo).unwrap_err();
        assert!(err.contains("agent_at_work"));
        report("turn_finished");
        assert_eq!(status(), Some(HerdrState::Done));

        // The same conversation goes on in a command, and is killed there.
        prints(runs);
        report("session_start");
        report("prompt_submitted");
        assert_eq!(status(), Some(HerdrState::Working));
        prints(is_over);
        assert_eq!(status(), None);
        close_child(&state, &repo).expect("nobody works there");
    }

    /// An agent left running in the background, or as a tool call, can be killed without a word,
    /// and one that runs in another repository has no record here. The terminal is not busy for it
    /// after the turn of the agent that started it.
    #[cfg(unix)]
    #[test]
    fn an_agent_nothing_is_known_of_keeps_no_terminal_busy_after_the_turn_there() {
        // The terminal had another conversation before, the other agent was started between turns,
        // or it says something once more after the turn.
        for (earlier, between_turns, last_word) in [
            (false, false, true),
            (false, true, false),
            (true, false, false),
            (true, false, true),
        ] {
            let (state, _guard, repo, token) = idle_agent("codex");
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, Some("aa"));
                notice.label = "Codex".into();
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            let case = format!("{earlier} {between_turns} {last_word}");
            if earlier {
                for event in ["session_start", "prompt_submitted", "turn_finished"] {
                    report(event, "earlier");
                }
            }
            report("session_start", "own");
            report("prompt_submitted", "own");
            if between_turns {
                report("turn_finished", "own");
            }
            report("session_start", "nested");
            report("prompt_submitted", "nested");
            if between_turns {
                assert!(not_idle(&state, &repo, &token), "{case}");
                report("prompt_submitted", "own");
            }
            report("turn_finished", "own");
            if last_word {
                report("tool_finished", "nested");
            }
            assert!(!not_idle(&state, &repo, &token), "{case}");
            report("prompt_submitted", "own");
            assert!(not_idle(&state, &repo, &token), "{case}");
            report("turn_finished", "own");
            assert!(!not_idle(&state, &repo, &token), "{case}");
            close_child(&state, &repo).expect("its turn is over");
        }
    }

    /// One process can run several conversations at once. That another one was recorded later says
    /// that a turn is over only of one that was interrupted, and Antigravity reports that itself.
    #[cfg(unix)]
    #[test]
    fn two_conversations_of_one_process_are_each_in_their_own_turn() {
        use crate::insights::live_sessions::{claude_scan, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let [own, other] = [1, 2].map(|n| format!("55555555-5555-4555-8555-55555555520{n}"));
        // The first ends its turn while the other works on, or Escape only closed a menu and the
        // other ends first.
        for (kind, menu, works) in [
            ("codex", false, &other),
            ("agy", false, &other),
            ("agy", true, &own),
        ] {
            let (state, _guard, repo, token) = idle_agent(kind);
            let process = StandInProcess::spawn();
            let _seen = ObservationOverride::set(claude_scan(Vec::new()));
            let report = |event: &'static str, session: &str| {
                let recorded = if event == "prompt_submitted" {
                    "working"
                } else {
                    "idle"
                };
                hooks_record(&repo, kind, session, recorded, &process);
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            // Codex is typed into only once its hooks are known to report. Antigravity has no start.
            if kind == "codex" {
                report("session_start", &own);
                report("session_start", &other);
            }
            report("prompt_submitted", &own);
            if menu {
                person_presses(&state, b"\x1b");
            }
            report("prompt_submitted", &other);
            let ends = if *works == own { &other } else { &own };
            report("turn_finished", ends);
            assert!(not_idle(&state, &repo, &token), "{kind} {menu}");
            let err = close_child(&state, &repo).unwrap_err();
            assert!(err.contains("agent_at_work"), "{kind} {menu}");
            report("turn_finished", works);
            close_child(&state, &repo).expect("both turns are over");
        }
    }

    /// Ctrl-C goes through whatever the terminal does, so it does not wait for the session scan and
    /// does not fail with it.
    #[cfg(unix)]
    #[test]
    fn an_interrupt_sent_when_idle_does_not_ask_the_session_scan() {
        let (state, _guard, repo, token) = idle_agent("codex");
        for event in ["session_start", "prompt_submitted"] {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        }
        let lanes = Path::new(&repo).join(".git/gitpulse/lanes");
        std::fs::create_dir_all(&lanes).unwrap();
        std::fs::write(lanes.join("peers.json"), "{").unwrap();
        for (input, key, scans) in [
            ("go on", None, true),
            ("\x03", None, false),
            ("", Some("ctrl+c"), false),
        ] {
            // These children have no PTY, so what goes through fails later.
            let refused = execute(
                &state,
                &TestUiSink::default(),
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some("term-100-a".into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: "term-100-b".into(),
                    input: input.into(),
                    append_newline: None,
                    submit: None,
                    key: key.map(str::to_owned),
                    if_idle: Some(true),
                    allow_raw_multiline: Some(true),
                },
            )
            .err()
            .unwrap_or_default();
            let failed_with_it = refused.contains("cannot tell whether an agent is at work");
            assert_eq!(failed_with_it, scans, "{input:?} {key:?}");
        }
    }

    /// A shell that a person opened has no key to report its prompts with. The mark on the command
    /// that the agent ran in says when that is over.
    #[cfg(unix)]
    #[test]
    fn an_agent_killed_in_a_persons_shell_is_over_with_its_command() {
        let runs: &[u8] = b"\x1b]133;C\x07";
        let is_killed: &[u8] = b"\x1b]133;D;137\x07\x1b]133;A\x07";
        let prompt_only: &[u8] = b"\x1b]133;A\x07";
        // The last shell marks no command, so its prompts do not say what it runs.
        for (starts, ends, later, over) in [
            (runs, is_killed, false, true),
            (runs, is_killed, true, true),
            (prompt_only, prompt_only, true, false),
        ] {
            let (state, _guard, repo, _token) = idle_agent("shell");
            let prints = |bytes: &[u8]| {
                state
                    .orchestration
                    .observe_output_from_host("term-100-b", bytes);
                let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
                let sync = state.orchestration.sync_screen("term-100-b", patient);
                assert!(sync.caught_up);
            };
            let report = |event: &'static str, session: &str| {
                let mut notice = hook_report("term-100-b", event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            };
            prints(starts);
            report("session_start", "own");
            report("prompt_submitted", "own");
            assert!(close_child(&state, &repo).is_err());
            prints(ends);
            if later {
                prints(starts);
                for event in ["session_start", "prompt_submitted", "turn_finished"] {
                    report(event, "next");
                }
                report("session_ended", "next");
                prints(ends);
            }
            let closed = close_child(&state, &repo);
            assert_eq!(closed.is_ok(), over, "{later}");
        }
    }

    /// Interrupted, an agent stops the one it ran, and that one had reported last. Neither says
    /// anything more: the session list calls the first one idle, and the other's process is gone.
    #[cfg(unix)]
    #[test]
    fn an_agent_killed_with_an_interrupted_turn_keeps_no_terminal_open() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let sid = "55555555-5555-4555-8555-555555555151";
        let nested = "55555555-5555-4555-8555-555555555152";
        for (status, closes) in [("idle", true), ("busy", false)] {
            let (state, _guard, repo, _token) = idle_agent("claude");
            let id = "term-100-b";
            let process = StandInProcess::spawn();
            let runs = StandInProcess::spawn();
            crate::engine::agent_bus::upsert_peer(
                &repo,
                crate::engine::agent_bus::PeerUpsert {
                    provider: "codex".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(nested.into()),
                    terminal_session_id: Some(id.into()),
                    worktree_path: repo.clone(),
                    turn_state: Some("working".into()),
                    pid: Some(runs.pid()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(runs.pid()),
                    ..Default::default()
                },
            )
            .unwrap();
            for (event, session) in [
                ("session_start", sid),
                ("prompt_submitted", sid),
                ("session_start", nested),
                ("prompt_submitted", nested),
            ] {
                let mut notice = hook_report(id, event, None);
                notice.provider_session_id = Some(session.into());
                state.orchestration.note_hook_lifecycle(&notice);
            }
            person_presses(&state, b"\x1b");
            began_a_minute_ago(&state, id);
            let _seen = ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                status: status.into(),
                terminal_session_id: Some(id.into()),
                ..scanned_claude(&repo, sid, process.pid())
            }]));
            // It can run on in the background.
            let err = close_child(&state, &repo).unwrap_err();
            assert!(err.contains("agent_at_work"), "{status}");
            drop(runs);
            assert_eq!(close_child(&state, &repo).is_ok(), closes, "{status}");
        }
    }

    /// An agent killed in a shell leaves its last status behind. The shell's next prompt ends one
    /// of work, but not how a turn went, nor the status of an agent in the background.
    #[cfg(unix)]
    #[test]
    fn a_shell_back_at_its_prompt_keeps_no_status_of_work() {
        use crate::alerts::scan::HerdrState;
        let (state, _guard, repo, _token) = idle_agent("shell");
        let prints = |bytes: &[u8]| {
            state
                .orchestration
                .observe_output_from_host("term-100-b", bytes);
            let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
            let sync = state.orchestration.sync_screen("term-100-b", patient);
            assert!(sync.caught_up);
        };
        let report = |event: &'static str| {
            state
                .orchestration
                .note_hook_lifecycle(&hook_report("term-100-b", event, None));
        };
        let status = || {
            let inner = state.orchestration.lock();
            let telemetry = inner.sessions["term-100-b"].telemetry.0.lock().unwrap();
            telemetry.herdr_status.as_ref().map(|s| s.state)
        };
        let starts = b"\x1b]133;C\x07";
        let ends = b"\x1b]133;D;137\x07\x1b]133;A\x07\x1b]6973;prompt;key\x07";

        prints(starts);
        report("prompt_submitted");
        report("turn_finished");
        prints(ends);
        assert_eq!(status(), Some(HerdrState::Done));

        report("prompt_submitted");
        prints(b"$ ");
        assert_eq!(status(), Some(HerdrState::Working));

        prints(starts);
        report("prompt_submitted");
        prints(b"thinking");
        assert_eq!(status(), Some(HerdrState::Working));
        prints(ends);
        assert_eq!(status(), None);

        // An agent whose hooks name no session is in no list, but its status is over as well.
        let unnamed = || {
            let mut notice = hook_report("term-100-b", "prompt_submitted", None);
            notice.provider_session_id = None;
            state.orchestration.note_hook_lifecycle(&notice);
        };
        unnamed();
        prints(b"$ ");
        assert_eq!(status(), Some(HerdrState::Working));
        prints(starts);
        unnamed();
        prints(b"thinking");
        assert_eq!(status(), Some(HerdrState::Working));
        prints(ends);
        assert_eq!(status(), None);

        // An agent in the background goes on, whatever other command runs when it reports.
        let report = |event: &'static str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some("aside".into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        report("session_start");
        prints(starts);
        report("prompt_submitted");
        prints(ends);
        assert_eq!(status(), Some(HerdrState::Working));

        // Resumed as a command of its own it is in the foreground, and killed there.
        prints(starts);
        report("session_start");
        report("prompt_submitted");
        prints(ends);
        assert_eq!(status(), None);

        // One that ends hands the status back to the agent in the foreground, which has it no
        // longer than its command.
        let report_as = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        report_as("session_start", "aside");
        prints(starts);
        prints(ends);
        prints(starts);
        report_as("session_start", "front");
        report_as("prompt_submitted", "front");
        report_as("prompt_submitted", "aside");
        report_as("session_ended", "aside");
        assert_eq!(status(), Some(HerdrState::Working));
        prints(ends);
        assert_eq!(status(), None);
        close_child(&state, &repo).expect("nobody works there");
    }

    /// Interrupted after an agent it started had its turn, an agent never reports the end of its
    /// own. Input for an idle child goes by the session scan then, like a close.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_turn_holds_back_input_for_an_idle_child_no_longer() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let (state, _guard, repo, token) = idle_agent("claude");
        let [own, nested] = [1, 2].map(|n| format!("55555555-5555-4555-8555-55555555515{n}"));
        let process = StandInProcess::spawn();
        let report = |event: &'static str, session: &str| {
            let mut notice = hook_report("term-100-b", event, None);
            notice.provider_session_id = Some(session.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        let seen = |status: &str| {
            ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                status: status.into(),
                terminal_session_id: Some("term-100-b".into()),
                ..scanned_claude(&repo, &own, process.pid())
            }]))
        };
        report("session_start", &own);
        report("prompt_submitted", &own);
        report("prompt_submitted", &nested);
        report("turn_finished", &nested);
        {
            // The list may not say yet that the turn began.
            let _seen = seen("idle");
            assert!(not_idle(&state, &repo, &token));
        }
        began_a_minute_ago(&state, "term-100-b");
        {
            let _seen = seen("busy");
            assert!(not_idle(&state, &repo, &token));
        }
        let _seen = seen("idle");
        assert!(!not_idle(&state, &repo, &token));
    }

    /// Claude Code runs no hook when a turn is interrupted, so the last report says it works. Its
    /// own session list knows better, except of a turn that has only just begun.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_turn_keeps_a_terminal_open_no_longer() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let (_guard, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let id = "term-94100-1";
        let sid = "55555555-5555-4555-8555-555555555141";
        let process = StandInProcess::spawn();
        register_idle_child(&state, &repo, id, "claude");
        let report = |event: &'static str| {
            let mut notice = hook_report(id, event, None);
            notice.provider_session_id = Some(sid.into());
            state.orchestration.note_hook_lifecycle(&notice);
        };
        let seen = |sid: &str, status: &str| {
            ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                status: status.into(),
                terminal_session_id: Some(id.into()),
                ..scanned_claude(&repo, sid, process.pid())
            }]))
        };
        let left_open = || {
            let swept =
                teardown_idle_repo_sessions(&state, &ui, &repo, None, None, false, true).unwrap();
            let kept = swept["skipped_terminals"]
                == json!([{ "session_id": id, "reason": "agent_at_work" }]);
            let closed = swept["closed_terminals"] == json!([id]);
            assert!(kept != closed);
            kept
        };
        report("session_start");
        report("prompt_submitted");

        // The list may not say yet that the turn began.
        let idle = seen(sid, "idle");
        assert!(left_open());
        let err = close_repo_session(&state, &ui, &repo, id, None, None, false).unwrap_err();
        assert!(err.contains("agent_at_work"));
        drop(idle);

        began_a_minute_ago(&state, id);
        // It works, it cannot be told, or it is another session that is idle there.
        for (sid, status) in [
            (sid, "busy"),
            (sid, ""),
            ("55555555-5555-4555-8555-555555555142", "idle"),
        ] {
            let _seen = seen(sid, status);
            assert!(left_open(), "{status:?}");
        }
        let _idle = seen(sid, "idle");
        assert!(!left_open());
        // A question that waits for an answer is not over with the turn.
        report("permission_request");
        assert!(left_open());
        state
            .orchestration
            .lock()
            .sessions
            .get_mut(id)
            .unwrap()
            .asked
            .clear();
        report("permission_prompt");
        assert!(left_open());
        state.orchestration.clear_prompt(id, false);
        close_repo_session(&state, &ui, &repo, id, None, None, false).expect("it is idle");
    }

    /// An agent that registered without a hook to report for it: its record names no terminal, or
    /// the one it was resumed from, and calls it running for as long as it lives. The session scan
    /// knows both better.
    #[test]
    fn an_unforced_close_asks_the_session_scan_where_an_agent_is_and_whether_it_works() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::StandInProcess;
        let (_guard, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let [bare, moved, earlier, idle, waiting] =
            [1, 2, 3, 4, 5].map(|n| format!("term-94000-{n}"));
        let mut live = Vec::new();
        let mut processes = Vec::new();
        for (n, (tab, recorded, status)) in [
            (&bare, None, "busy"),
            (&moved, Some(&earlier), "busy"),
            (&idle, Some(&idle), "idle"),
            (&waiting, Some(&waiting), "waiting"),
        ]
        .into_iter()
        .enumerate()
        {
            let process = StandInProcess::spawn();
            let sid = format!("55555555-5555-4555-8555-55555555510{n}");
            crate::engine::agent_bus::upsert_peer(
                &repo,
                crate::engine::agent_bus::PeerUpsert {
                    peer_id: Some(format!("claude:{n}")),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(sid.clone()),
                    terminal_session_id: recorded.cloned(),
                    worktree_path: repo.clone(),
                    turn_state: Some("running".into()),
                    pid: Some(process.pid()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                        process.pid(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
            live.push(crate::insights::LiveSession {
                status: status.into(),
                terminal_session_id: Some(tab.clone()),
                ..scanned_claude(&repo, &sid, process.pid())
            });
            processes.push(process);
        }
        for tab in [&bare, &moved, &earlier, &idle, &waiting] {
            register_idle_child(&state, &repo, tab, "claude");
        }
        let _seen = ObservationOverride::set(claude_scan(live));

        for tab in [&bare, &moved, &waiting] {
            let err = close_repo_session(&state, &ui, &repo, tab, None, None, false).unwrap_err();
            assert!(err.contains("agent_at_work"), "{tab}");
        }
        let swept =
            teardown_idle_repo_sessions(&state, &ui, &repo, None, None, false, true).unwrap();
        let mut closed: Vec<String> =
            serde_json::from_value(swept["closed_terminals"].clone()).unwrap();
        closed.sort();
        assert_eq!(closed, [earlier, idle], "{swept}");
        // Force does not end another agent, in the tab it is really in.
        for (tab, refused) in [
            (bare.as_str(), true),
            (moved.as_str(), true),
            ("term-94000-3", false),
        ] {
            let forced = crate::mcp::a2a::refuse_forced_close(&repo, Some(tab));
            assert_eq!(forced.is_err(), refused, "{tab}: {forced:?}");
        }
    }

    /// One Antigravity process can have started several conversations. The scan knows them by the
    /// process, and calls each of them idle, whatever the agent is doing.
    #[cfg(unix)]
    #[test]
    fn an_antigravity_agent_at_work_is_not_idle_for_an_earlier_conversation() {
        use crate::insights::live_sessions::{
            scanned_claude, KindObservation, ObservationOverride,
        };
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let tab = "term-96000-1";
        let process = crate::mcp::a2a::StandInProcess::spawn();
        let [now, earlier] = [1, 2].map(|n| format!("55555555-5555-4555-8555-55555555513{n}"));
        let says = |turn: &str| {
            crate::engine::agent_bus::upsert_peer(
                &repo,
                crate::engine::agent_bus::PeerUpsert {
                    peer_id: Some("antigravity:worker".into()),
                    provider: "antigravity".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(now.clone()),
                    terminal_session_id: Some(tab.into()),
                    worktree_path: repo.clone(),
                    turn_state: Some(turn.into()),
                    pid: Some(process.pid()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                        process.pid(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        let conversation = |sid: &str, status: &str| crate::insights::LiveSession {
            kind: "antigravity".into(),
            status: status.into(),
            ..scanned_claude(&repo, sid, process.pid())
        };
        register_idle_child(&state, &repo, tab, "agy");
        let _seen = ObservationOverride::set(vec![KindObservation {
            kind: "antigravity".into(),
            ok: true,
            live: vec![conversation(&now, ""), conversation(&earlier, "idle")],
            ..Default::default()
        }]);

        says("running");
        let err = close_repo_session(&state, &ui, &repo, tab, None, None, false).unwrap_err();
        assert!(err.starts_with("agent_at_work: "), "{}", code_of(&err));
        let swept =
            teardown_idle_repo_sessions(&state, &ui, &repo, None, None, false, true).unwrap();
        assert_eq!(swept["closed_terminals"], json!([]), "{swept}");
        // Its own hooks say when the turn is over.
        says("idle");
        close_repo_session(&state, &ui, &repo, tab, None, None, false).expect("it is idle");
    }

    /// `--resume` can open one session in two tabs. It is one peer, in the tab its record names, and
    /// an agent is in each.
    #[test]
    fn a_session_open_in_two_tabs_keeps_both_open() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::{refuse_forced_close, StandInProcess, TestAncestor};
        let (_guard, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let [first, second] = [1, 2].map(|n| format!("term-95000-{n}"));
        let [one, two] = [(); 2].map(|()| StandInProcess::spawn());
        let sid = "55555555-5555-4555-8555-555555555121";
        crate::engine::agent_bus::upsert_peer(
            &repo,
            crate::engine::agent_bus::PeerUpsert {
                provider: "claude".into(),
                surface: "terminal".into(),
                provider_session_id: Some(sid.into()),
                terminal_session_id: Some(first.clone()),
                worktree_path: repo.clone(),
                pid: Some(one.pid()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(one.pid()),
                ..Default::default()
            },
        )
        .unwrap();
        for tab in [&first, &second] {
            register_idle_child(&state, &repo, tab, "claude");
        }
        let seen = |status: [&str; 2]| {
            let session = |tab: &String, process: &StandInProcess, status: &str| {
                crate::insights::LiveSession {
                    status: status.into(),
                    terminal_session_id: Some(tab.clone()),
                    ..scanned_claude(&repo, sid, process.pid())
                }
            };
            ObservationOverride::set(claude_scan(vec![
                session(&first, &one, status[0]),
                session(&second, &two, status[1]),
            ]))
        };
        for (status, busy) in [(["busy", "idle"], &first), (["idle", "busy"], &second)] {
            let _seen = seen(status);
            let err = close_repo_session(&state, &ui, &repo, busy, None, None, false).unwrap_err();
            assert!(err.contains("agent_at_work"), "{status:?}");
            for tab in [&first, &second] {
                refuse_forced_close(&repo, Some(tab)).expect_err("another agent is in it");
            }
            assert!(refuse_forced_close(&repo, Some("term-95000-3")).is_ok());
            let listing = crate::engine::agent_bus::list_reconciled_peers_reporting(&repo).unwrap();
            assert_eq!(listing.peers.len(), 1, "{listing:?}");
        }
        {
            let _seen = seen(["idle", "idle"]);
            let _ancestor = TestAncestor::bind(two.pid());
            refuse_forced_close(&repo, Some(&second)).expect("its own tab");
        }
        let _seen = seen(["busy", "idle"]);
        close_repo_session(&state, &ui, &repo, &second, None, None, false).expect("it is idle");
    }

    /// The process of the second tab had a session of its own before `/resume` opened the other
    /// one's there. The record of that session is over, and hides nobody.
    #[test]
    fn a_session_resumed_in_a_tab_that_left_another_keeps_that_tab_open() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        use crate::mcp::a2a::{refuse_forced_close, StandInProcess};
        for reason in [Some("resume"), Some("other"), None] {
            let (_guard, repo) = init_trusted_repo();
            let state = TerminalSessions::default();
            let ui = TestUiSink::default();
            let [first, second] = [1, 2].map(|n| format!("term-95100-{n}"));
            let [one, two] = [(); 2].map(|()| StandInProcess::spawn());
            let [shared, left] = [1, 2].map(|n| format!("55555555-5555-4555-8555-55555555513{n}"));
            for (sid, tab, process, state) in [
                (&left, &second, &two, "exited"),
                (&shared, &first, &one, "working"),
            ] {
                crate::engine::agent_bus::upsert_peer_with_meta(
                    &repo,
                    crate::engine::agent_bus::PeerRichUpsert {
                        base: crate::engine::agent_bus::PeerUpsert {
                            provider: "claude".into(),
                            surface: "terminal".into(),
                            provider_session_id: Some(sid.clone()),
                            terminal_session_id: Some(tab.clone()),
                            worktree_path: repo.clone(),
                            turn_state: Some(state.into()),
                            pid: Some(process.pid()),
                            proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                                process.pid(),
                            ),
                            ..Default::default()
                        },
                        end_reason: reason.map(str::to_string),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for tab in [&first, &second] {
                register_idle_child(&state, &repo, tab, "claude");
            }
            let session = |tab: &String, process: &StandInProcess, status: &str| {
                crate::insights::LiveSession {
                    status: status.into(),
                    terminal_session_id: Some(tab.clone()),
                    ..scanned_claude(&repo, &shared, process.pid())
                }
            };
            let _seen = ObservationOverride::set(claude_scan(vec![
                session(&first, &one, "idle"),
                session(&second, &two, "busy"),
            ]));
            let err =
                close_repo_session(&state, &ui, &repo, &second, None, None, false).unwrap_err();
            assert!(err.contains("agent_at_work"), "{reason:?}");
            refuse_forced_close(&repo, Some(&second)).expect_err("another agent is in it");
        }
    }

    /// On real Windows, with a real shell: the process table is what says
    /// whether something is running in it.
    #[cfg(windows)]
    #[test]
    fn a_shell_takes_typing_only_while_it_runs_nothing() {
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let (_guard, repo) = init_trusted_repo();
        let token = state
            .orchestration
            .register_test_parent("term-91003-1", Path::new(&repo));
        let call = |call: OrchestrateCall| execute(&state, &ui, call);
        let spawned = call(OrchestrateCall::Spawn {
            repo_path: repo.clone(),
            caller_session_id: Some("term-91003-1".into()),
            caller_token: Some(token.clone()),
            external_caller_id: None,
            launcher: Some("shell".into()),
            cwd: None,
            command: None,
            prompt: None,
            title: None,
            split: Some(false),
            rows: None,
            cols: None,
            agent: None,
            name: None,
            labels: None,
            outlive_parent: None,
            isolate_worktree: None,
            worktree_branch: None,
            pool_id: None,
            claimed_files: None,
            claimed_symbols: None,
            force: None,
        })
        .unwrap();
        let child = spawned["child_session_id"].as_str().unwrap().to_owned();
        let send = |input: &str, key: Option<&str>| {
            call(OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some("term-91003-1".into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: input.into(),
                append_newline: None,
                submit: None,
                key: key.map(str::to_owned),
                if_idle: None,
                allow_raw_multiline: None,
            })
        };
        let runs = |want: bool| {
            crate::test_support::wait_until(Duration::from_secs(30), || {
                program_running(&state, &child) == Some(want)
            })
        };
        assert!(runs(false), "an idle shell runs nothing");
        wait_for_line(&state, &child);
        let ping = send("ping -n 60 127.0.0.1", None);
        if child_shell_is_posix() {
            ping.expect("an idle shell takes typing");
        } else {
            let err = ping.unwrap_err();
            assert!(err.contains("shell_unsupported"), "{err}");
            write_input_with_origin(
                &state,
                &child,
                b"ping -n 60 127.0.0.1\r",
                InputOrigin::Human,
            )
            .expect("the person types it");
        }
        assert!(runs(true), "ping is seen under the shell");
        let refused = send("x", None).unwrap_err();
        assert!(
            refused.contains("child_state_unseen")
                || refused.contains("shell_unsupported")
                || refused.contains("human_typing_active"),
            "{refused}"
        );
        let busy = close_repo_session(&state, &ui, &repo, &child, None, None, false).unwrap_err();
        assert!(busy.contains("command currently running"), "{busy}");
        send("", Some("ctrl+c")).expect("an interrupt is still sent");
        assert!(runs(false), "ctrl+c ends ping");
        close_repo_session(&state, &ui, &repo, &child, None, None, false).expect("idle, it closes");
    }

    #[test]
    fn a_shells_console_host_is_not_a_program_it_runs() {
        use crate::terminal::has_program_under;
        assert!(!has_program_under([(1, "explorer.exe")], 40));
        assert!(!has_program_under([(40, "ConHost.exe")], 40));
        assert!(has_program_under(
            [(40, "conhost.exe"), (40, "claude.exe")],
            40
        ));
    }

    #[test]
    fn vt100_scrollback_read_returns_up_to_200_lines_beyond_28_row_viewport() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let parent = "term-100-a";
        let _parent_tok = state.orchestration.register_test_parent(parent, &repo);
        let child = "term-100-b";
        let child_tok = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                child,
                &child_tok,
                &repo,
                &repo,
                "shell",
                28,
                120,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: parent.into(),
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();

        let mut payload = String::new();
        for idx in 1..=120 {
            payload.push_str(&format!("SCROLL_ROW_{idx:03}\r\n"));
        }
        state
            .orchestration
            .observe_output(child, payload.as_bytes());
        // Output is parsed off the delivery path: wait for the screen before
        // looking at it directly (a `Read` does this itself).
        assert!(
            state
                .orchestration
                .sync_screen(
                    child,
                    crate::test_support::coverage_relaxed(Duration::from_secs(20))
                )
                .caught_up
        );

        let inner = state.orchestration.lock();
        let rec = inner.sessions.get(child).unwrap();
        let (text, lines_returned, total_lines, truncated) = render_redacted_screen(rec, 120);
        assert_eq!(
            total_lines, 120,
            "expected 120 lines across scrollback + viewport, got {total_lines}"
        );
        assert_eq!(lines_returned, 120);
        assert!(!truncated);
        assert!(
            text.contains("SCROLL_ROW_001"),
            "missing earliest scrollback row: {text}"
        );
        assert!(
            text.contains("SCROLL_ROW_120"),
            "missing newest viewport row: {text}"
        );
        assert_eq!(rec.parser.as_ref().unwrap().screen().scrollback(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn sticky_herdr_status_does_not_wake_subsequent_send_and_wait_in_zero_ms() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90004-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));

        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("sticky-test".into()),
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn child");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();

        // Turn 1: emit OSC 7501 idle + loopback URL (split across %s so TTY input
        // echo does not contain a literal http://localhost URL before printf runs).
        wait_for_line(&state, &child);
        execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: r#"printf '\033]7501;status;idle;Ready\007http://%s:4321/\n' localhost"#
                    .into(),
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .expect("send turn 1");

        let first_wait = execute(
            &state,
            &ui,
            OrchestrateCall::Wait {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: Some(child.clone()),
                timeout_ms: Some(5_000),
                pattern: None,
                wait_for_idle: Some(true),
                since_seq: None,
                child_session_ids: None,
                mode: None,
                wait_for_ready: None,
                quiesce_ms: None,
            },
        )
        .expect("first wait");
        assert_eq!(first_wait["matched_reason"], "herdr_status", "{first_wait}");

        // Turn 2: send a 500ms command; a short 80ms Wait MUST time out rather
        // than immediately returning the stale Turn-1 herdr_status/dev_server_url!
        wait_for_line(&state, &child);
        execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: r#"sleep 0.5; printf '\033]7501;status;done;Finished\007'"#.into(),
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .expect("send turn 2");

        let early_wait = execute(
            &state,
            &ui,
            OrchestrateCall::Wait {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: Some(child.clone()),
                timeout_ms: Some(80),
                pattern: None,
                wait_for_idle: Some(true),
                since_seq: None,
                child_session_ids: None,
                mode: None,
                wait_for_ready: None,
                quiesce_ms: None,
            },
        )
        .expect("early wait");
        assert_eq!(
            early_wait["timed_out"], true,
            "stale Turn-1 herdr_status woke Turn-2 Wait prematurely: {early_wait}"
        );

        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// A shell child that prints agy's permission dialog, driven only through
    /// `execute`. The command is typed with printf escapes, so the echoed input
    /// line never starts with the marker and only the output can raise it.
    #[cfg(unix)]
    #[test]
    fn a_shown_agy_permission_dialog_ends_a_wait_as_needs_input_and_input_clears_it() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90007-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("agy-dialog".into()),
                split: Some(false),
                rows: Some(24),
                cols: Some(100),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn child");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        let call = |call: OrchestrateCall| execute(&state, &ui, call).expect("call");
        let wait = |ms: u64| {
            call(OrchestrateCall::Wait {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: Some(child.clone()),
                timeout_ms: Some(ms),
                pattern: None,
                wait_for_idle: Some(true),
                since_seq: None,
                child_session_ids: None,
                mode: None,
                wait_for_ready: None,
                quiesce_ms: None,
            })
        };
        let read = || {
            call(OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                max_lines: None,
                offset_lines: None,
                grep: None,
                last_command_only: None,
            })
        };
        // Let the shell's own startup marks settle so the dialog is the news.
        let _ = wait(1_500);
        wait_for_line(&state, &child);
        call(OrchestrateCall::Send {
            repo_path: repo.clone(),
            caller_session_id: Some(parent.into()),
            caller_token: Some(token.clone()),
            external_caller_id: None,
            child_session_id: child.clone(),
            input: r#"printf 'Requesting permission for:\r\n   git status\r\n\r\nRun this command?\r\n> 1. Yes, run command\r\n  4. No, cancel\r\n'; sleep 30"#
                .into(),
            append_newline: Some(true),
            submit: None,
            key: None,
            if_idle: None,
            allow_raw_multiline: None,
        });
        let first = wait(8_000);
        assert_eq!(
            first["matched_reason"],
            "needs_input",
            "{first}\nscreen: {}",
            read()["text"]
        );
        assert_eq!(first["agent_prompt"]["kind"], "permission", "{first}");
        assert!(
            first["agent_prompt"]["detail"]
                .as_str()
                .is_some_and(|d| d.contains("git status")),
            "{first}"
        );
        let seen = read();
        assert_eq!(seen["agent_prompt"]["kind"], "permission", "{seen}");

        // Programmatic OrchestrateCall::Send cannot answer a permission dialog.
        let blocked_send = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.clone(),
                input: "1".into(),
                append_newline: Some(true),
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .unwrap_err();
        assert!(
            blocked_send.contains("child_needs_human_input"),
            "{blocked_send}"
        );

        // The user answers in the tab: the question is no longer open.
        crate::terminal::write_input(&state, &child, b"1\n").expect("human input");
        let after = read();
        assert!(after["agent_prompt"].is_null(), "{after}");

        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    #[derive(Default)]
    struct RecordedChildStates(Mutex<Vec<MaviChildStatePayload>>);

    impl ChildStateEmitter for RecordedChildStates {
        fn mavi_child_state(&self, payload: MaviChildStatePayload) {
            self.0.lock().unwrap().push(payload);
        }
    }

    fn registry_with_child(
        repo: &str,
        parent: &str,
        child: &str,
    ) -> (OrchestrationRegistry, Arc<RecordedChildStates>) {
        let registry = OrchestrationRegistry::default();
        let seen = Arc::new(RecordedChildStates::default());
        registry.set_child_state_emitter(seen.clone());
        let token = mint_session_token().unwrap();
        registry
            .register_session(
                child,
                &token,
                Path::new(repo),
                Path::new(repo),
                "shell",
                24,
                100,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: parent.into(),
                    launcher: "shell".into(),
                    title: Some("audit".into()),
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
        (registry, seen)
    }

    #[test]
    fn a_mavi_childs_end_is_announced_once_as_done_or_ended() {
        let (_dir, repo) = init_trusted_repo();
        let thread = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let owner = mavi_owner_key(thread).unwrap();
        for (code, state) in [(Some(0), "done"), (Some(2), "ended"), (None, "ended")] {
            let (registry, seen) = registry_with_child(&repo, &owner, "term-91000-1");
            registry.mark_ended("term-91000-1", code);
            registry.mark_ended("term-91000-1", code);
            let seen = seen.0.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].thread_id, thread);
            assert_eq!(seen[0].child_session_id, "term-91000-1");
            assert_eq!(seen[0].title.as_deref(), Some("audit"));
            assert_eq!((seen[0].state.as_str(), seen[0].exit_code), (state, code));
            let wire = serde_json::to_value(&seen[0]).unwrap();
            assert_eq!(wire["thread_id"], thread);
        }
    }

    #[test]
    fn only_mavi_owned_children_are_announced() {
        let (_dir, repo) = init_trusted_repo();
        for parent in ["term-90001-1", "ext-4242", "ext-mavi-not-a-uuid"] {
            let (registry, seen) = registry_with_child(&repo, parent, "term-91001-1");
            registry.mark_ended("term-91001-1", Some(0));
            assert!(seen.0.lock().unwrap().is_empty(), "{parent}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_open_dialog_is_announced_cleared_by_input_not_by_navigation_and_dropped_at_exit() {
        let (_dir, repo) = init_trusted_repo();
        let owner = mavi_owner_key("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b").unwrap();
        let child = "term-91002-1";
        let (registry, seen) = registry_with_child(&repo, &owner, child);
        let telemetry = registry.telemetry_for(child).unwrap();
        let open = |detail: &str| {
            registry.note_prompt_notice(&crate::alerts::bridge::screen_prompt_notice(
                child,
                "Antigravity",
                None,
                "permission_prompt",
                Some(detail.to_owned()),
            ));
        };
        open("git status");
        {
            let seen = seen.0.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].state, "needs_input");
            assert_eq!(seen[0].detail.as_deref(), Some("git status"));
        }
        // The host repeating the same dialog is the same dialog.
        open("git status");
        assert_eq!(seen.0.lock().unwrap().len(), 1);
        // Moving the highlight answers nothing; typing does.
        registry.note_input(child, b"\x1b[B\x1b[A");
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_some());
        registry.note_input(child, b"1\r");
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_none());
        assert_eq!(seen.0.lock().unwrap().last().unwrap().state, "cleared");
        // A second answer with nothing open announces nothing.
        let count = seen.0.lock().unwrap().len();
        registry.note_input(child, b"\r");
        assert_eq!(seen.0.lock().unwrap().len(), count);

        // A hook saying the agent works again closes it too.
        open("git log");
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_some());
        registry.note_hook_resolution(child);
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_none());

        // And so does the session ending, which says `ended`, never `cleared`.
        open("git diff");
        let before = seen.0.lock().unwrap().len();
        registry.mark_ended(child, Some(1));
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_none());
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen.len(), before + 1);
        assert_eq!(seen.last().unwrap().state, "ended");
    }

    /// A Claude or Codex child reports its permission prompt through its hook,
    /// not on the screen. That report must stand as the child's agent prompt
    /// too, or `wait` keeps answering "working" for an agent parked on the
    /// person, which is the stall this branch exists to end.
    #[cfg(unix)]
    #[test]
    fn a_hook_reported_permission_prompt_stands_as_the_childs_agent_prompt() {
        let (_dir, repo) = init_trusted_repo();
        let owner = mavi_owner_key("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b").unwrap();
        let child = "term-91003-1";
        let (registry, seen) = registry_with_child(&repo, &owner, child);
        let telemetry = registry.telemetry_for(child).unwrap();
        let hook = |event: &'static str, detail: Option<&str>| {
            let mut notice = crate::alerts::bridge::screen_prompt_notice(
                child,
                "Claude Code",
                None,
                event,
                detail.map(str::to_owned),
            );
            notice.channel = crate::alerts::bridge::HOOK_CHANNEL;
            notice
        };
        registry.note_prompt_notice(&hook("permission_prompt", Some("Bash(git -C /r log)")));
        {
            let state = telemetry.0.lock().unwrap();
            let prompt = state.agent_prompt.as_ref().expect("hook prompt stands");
            assert_eq!(prompt.kind, "permission");
            assert_eq!(prompt.detail.as_deref(), Some("Bash(git -C /r log)"));
        }
        {
            let seen = seen.0.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].state, "needs_input");
        }
        // The agent's next hook report that it works again closes it.
        registry.note_hook_resolution(child);
        assert!(telemetry.0.lock().unwrap().agent_prompt.is_none());
        assert_eq!(seen.0.lock().unwrap().last().unwrap().state, "cleared");
    }

    #[cfg(unix)]
    #[test]
    fn adopt_hosted_sessions_restores_lineage_and_caller_token_without_raw_secret() {
        let (_dir, repo) = init_trusted_repo();
        let parent_id = "term-90005-1";
        let child_id = "term-90005-2";
        let parent_token = mint_session_token().unwrap();
        let child_token = mint_session_token().unwrap();
        let parent_hash_hex = token_hash_hex(&parent_token).unwrap();
        let child_hash_hex = token_hash_hex(&child_token).unwrap();

        let state = TerminalSessions::default();
        state.orchestration.adopt_hosted_sessions(&[
            crate::terminal::HostedSessionMeta {
                session_id: parent_id.into(),
                repo: repo.clone(),
                cwd: repo.clone(),
                rows: 28,
                cols: 100,
                launcher: "claude".into(),
                token_hash_hex: Some(parent_hash_hex),
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                agent_meta: None,
                isolation_posture: crate::isolation::policy::IsolationPosture::Native,
                telemetry: crate::terminal::SessionTelemetry::default(),
            },
            crate::terminal::HostedSessionMeta {
                session_id: child_id.into(),
                repo: repo.clone(),
                cwd: repo.clone(),
                rows: 28,
                cols: 100,
                launcher: "shell".into(),
                token_hash_hex: Some(child_hash_hex),
                parent_session_id: Some(parent_id.into()),
                child_launcher: Some("shell".into()),
                child_title: Some("adopted-child".into()),
                agent_meta: None,
                isolation_posture: crate::isolation::policy::IsolationPosture::Native,
                telemetry: crate::terminal::SessionTelemetry::default(),
            },
        ]);

        let ui = TestUiSink::default();
        let listed = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo,
                caller_session_id: Some(parent_id.into()),
                caller_token: Some(parent_token),
                external_caller_id: None,
                include_repo_shells: None,
                label: None,
            },
        )
        .expect("list adopted children");
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["children"][0]["child_session_id"], child_id);
        assert_eq!(listed["children"][0]["title"], "adopted-child");
    }

    #[cfg(unix)]
    #[test]
    fn close_terminates_owned_child_frees_parent_slot_is_idempotent_and_refuses_foreign_sessions() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();

        let user_shell = spawn_at_with_isolation(
            &state,
            Place::Repo {
                repo_path: repo.clone(),
                start_dir: None,
            },
            24,
            80,
            None,
            None,
            None,
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            None,
            crate::terminal::session_ledger::SpawnHints::default(),
            None,
        )
        .expect("user shell");

        let parent_a = "term-90006-1";
        let token_a = state
            .orchestration
            .register_test_parent(parent_a, Path::new(&repo));
        let parent_b = "term-90006-2";
        let token_b = state
            .orchestration
            .register_test_parent(parent_b, Path::new(&repo));

        let mut children_a = Vec::new();
        for idx in 0..MAX_CHILDREN_PER_PARENT {
            let spawned = execute(
                &state,
                &ui,
                OrchestrateCall::Spawn {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent_a.into()),
                    caller_token: Some(token_a.clone()),
                    external_caller_id: None,
                    launcher: Some("shell".into()),
                    cwd: None,
                    command: None,
                    prompt: None,
                    title: Some(format!("worker-{idx}")),
                    split: Some(false),
                    rows: Some(24),
                    cols: Some(80),
                    agent: None,
                    name: None,
                    labels: None,
                    outlive_parent: None,
                    isolate_worktree: None,
                    worktree_branch: None,
                    pool_id: None,
                    claimed_files: None,
                    claimed_symbols: None,
                    force: None,
                },
            )
            .expect("spawn child within cap");
            children_a.push(spawned["child_session_id"].as_str().unwrap().to_string());
        }

        // At MAX_CHILDREN_PER_PARENT = 8, spawning a 9th child is refused.
        let ninth_err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("overflow".into()),
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap_err();
        assert!(
            ninth_err.contains("already has 8 active child sessions (limit 8)"),
            "the ninth child was not refused for the 8-session limit"
        );

        // Option A: Parent B cannot close Parent A's child, and Parent A cannot close user_shell or itself.
        for (caller_id, caller_tok, target) in [
            (parent_b, &token_b, children_a[0].as_str()),
            (parent_a, &token_a, user_shell.id.as_str()),
            (parent_a, &token_a, parent_a),
            (parent_a, &token_a, "term-90006-missing"),
        ] {
            let err = execute(
                &state,
                &ui,
                OrchestrateCall::Close {
                    repo_path: repo.clone(),
                    caller_session_id: Some(caller_id.into()),
                    caller_token: Some(caller_tok.clone()),
                    external_caller_id: None,
                    child_session_id: target.into(),
                },
            )
            .unwrap_err();
            assert_eq!(err, LINEAGE_REFUSAL, "target {target}");
        }

        // Closing one owned child terminates it, emits child_closed, and frees the slot immediately.
        let closed_first = execute(
            &state,
            &ui,
            OrchestrateCall::Close {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a.clone()),
                external_caller_id: None,
                child_session_id: children_a[0].clone(),
            },
        )
        .expect("close owned child");
        assert_eq!(closed_first["ok"], true);
        assert_eq!(closed_first["already_ended"], false);
        assert_eq!(ui.closed.lock().unwrap().len(), 1);
        assert_eq!(ui.closed.lock().unwrap()[0].id, children_a[0]);

        // Re-closing an already-ended child is idempotent.
        let closed_again = execute(
            &state,
            &ui,
            OrchestrateCall::Close {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a.clone()),
                external_caller_id: None,
                child_session_id: children_a[0].clone(),
            },
        )
        .expect("idempotent close");
        assert_eq!(closed_again["already_ended"], true);

        // Parent A can immediately spawn another child in the freed slot.
        let replacement = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo,
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(token_a),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("replacement".into()),
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn replacement in freed slot");
        let replacement_id = replacement["child_session_id"]
            .as_str()
            .unwrap()
            .to_string();

        let _ = crate::terminal::kill_session(&state, &user_shell.id, KillOrigin::Unspecified);
        let _ = crate::terminal::kill_session(&state, &replacement_id, KillOrigin::Unspecified);
        for cid in children_a.iter().skip(1) {
            let _ = crate::terminal::kill_session(&state, cid, KillOrigin::Unspecified);
        }
    }

    /// A stand-in program named `name`, so a spawn can start without the real
    /// agent. Returns its path.
    #[cfg(unix)]
    fn stand_in(dir: &Path, name: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        // Written with no process being created meanwhile. A child another
        // test thread forks while the file is open for writing keeps that
        // descriptor until its exec, and running the file before then fails
        // with "Text file busy" (one full parallel run in three on a four-core
        // runner).
        crate::procguard::with_inheritance_lock(|| {
            std::fs::write(&path, "#!/bin/sh\nsleep 30\n")?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        })
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn spawn_with(
        state: &TerminalSessions,
        repo: &str,
        program: String,
        hints: crate::terminal::session_ledger::SpawnHints,
        orchestrated: Option<ChildSpawnMeta>,
    ) -> crate::terminal::TerminalSpawned {
        crate::terminal::spawn_at_with_isolation(
            state,
            Place::Repo {
                repo_path: repo.to_owned(),
                start_dir: None,
            },
            24,
            80,
            Some(program),
            None,
            None,
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            orchestrated,
            hints,
            None,
        )
        .expect("spawned")
    }

    /// Spec 004 T-14. The launcher is what the caller named. It was read off
    /// the program's file stem, which is wrong both ways: a program called
    /// `claude` that was started as a shell is a shell, and an agent that is
    /// started through another program (`/usr/bin/env ... ssh ... claude`, or a
    /// renamed binary) is still that agent.
    #[cfg(unix)]
    #[test]
    fn launcher_resolves_from_hints_and_not_the_program_stem() {
        use crate::terminal::session_identity::Launcher;
        use crate::terminal::session_ledger::SpawnHints;
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let bin = tempfile::tempdir().unwrap();
        let hinted = |launcher| SpawnHints {
            launcher,
            ..Default::default()
        };

        let shell = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "claude"),
            hinted(None),
            None,
        );
        let identity = state
            .orchestration
            .identity_of(&shell.id)
            .expect("identity");
        assert_eq!(
            identity.launcher,
            Launcher::Shell,
            "a program named claude, started as a shell"
        );
        assert_eq!(
            state.session_ledger().brief(&shell.id).unwrap().launcher,
            "shell"
        );

        let agent = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "renamed-agent"),
            hinted(Some(Launcher::Claude)),
            None,
        );
        let identity = state
            .orchestration
            .identity_of(&agent.id)
            .expect("identity");
        assert_eq!(
            identity.launcher,
            Launcher::Claude,
            "a renamed agent binary, started as claude"
        );
        assert_eq!(
            state.session_ledger().brief(&agent.id).unwrap().launcher,
            "claude"
        );
        assert_eq!(identity.session_id, agent.id);

        let _ = crate::terminal::kill_session(&state, &shell.id, KillOrigin::Unspecified);
        let _ = crate::terminal::kill_session(&state, &agent.id, KillOrigin::Unspecified);
    }

    /// A tab for a remote agent runs `ssh`, so its launcher cannot come from
    /// the program; and the placement it was given is the one the identity
    /// carries. Its ledger row stays a shell row, which reopens nothing, until
    /// `v: 2` rows can say where it ran (T-15).
    #[cfg(unix)]
    #[test]
    fn placement_is_carried_and_a_remote_tab_keeps_its_launcher() {
        use crate::terminal::session_identity::{Gate, Launcher, Placement, Workspace};
        use crate::terminal::session_ledger::SpawnHints;
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let bin = tempfile::tempdir().unwrap();
        let placement = Placement::Ssh {
            runner_id: "r-0123456789ab".into(),
            host_alias: "mini".into(),
            resolved_target_hash: "ab".repeat(32),
            host_key_set: vec!["SHA256:abc".into()],
            remote_dir: ".waylode-runner/worktrees/0123456789abcdef".into(),
            workspace: Workspace::Snapshot,
            tmux_session: "wl-0123456789abcdef".into(),
            runner_session_id: Some("0123456789abcdef".into()),
        };
        let tab = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "env"),
            SpawnHints {
                launcher: Some(Launcher::Claude),
                placement: Some(placement.clone()),
                ..Default::default()
            },
            None,
        );
        let identity = state.orchestration.identity_of(&tab.id).expect("identity");
        assert_eq!(identity.placement, placement);
        assert_eq!(identity.launcher, Launcher::Claude);
        assert_eq!(identity.gate, Gate::None, "no gate runs on a remote host");
        assert_eq!(
            state.session_ledger().brief(&tab.id).unwrap().launcher,
            "shell"
        );

        let local = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "env"),
            SpawnHints {
                launcher: Some(Launcher::Claude),
                ..Default::default()
            },
            None,
        );
        let identity = state
            .orchestration
            .identity_of(&local.id)
            .expect("identity");
        assert_eq!(identity.placement, Placement::Local);
        assert_eq!(
            identity.gate,
            Gate::Advisory,
            "local Claude runs behind the advisory gate"
        );
        let _ = crate::terminal::kill_session(&state, &tab.id, KillOrigin::Unspecified);
        let _ = crate::terminal::kill_session(&state, &local.id, KillOrigin::Unspecified);
    }

    /// Rule 1 of the data model: a child an agent spawns inherits its parent's
    /// placement exactly, and cannot have a better gate.
    #[cfg(unix)]
    #[test]
    fn a_child_inherits_the_parents_placement_and_cannot_improve_its_gate() {
        use crate::terminal::session_identity::{Gate, Launcher, Placement, Workspace};
        use crate::terminal::session_ledger::SpawnHints;
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let bin = tempfile::tempdir().unwrap();
        let placement = Placement::Ssh {
            runner_id: "r-0123456789ab".into(),
            host_alias: "mini".into(),
            resolved_target_hash: "cd".repeat(32),
            host_key_set: vec!["SHA256:abc".into()],
            remote_dir: ".waylode-runner/worktrees/0123456789abcdef".into(),
            workspace: Workspace::Snapshot,
            tmux_session: "wl-0123456789abcdef".into(),
            runner_session_id: None,
        };
        let parent = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "env"),
            SpawnHints {
                launcher: Some(Launcher::Claude),
                placement: Some(placement.clone()),
                ..Default::default()
            },
            None,
        );
        let child = spawn_with(
            &state,
            &repo,
            stand_in(bin.path(), "claude"),
            SpawnHints::default(),
            Some(ChildSpawnMeta {
                parent_session_id: parent.id.clone(),
                launcher: "claude".into(),
                title: None,
                name: None,
                labels: BTreeMap::new(),
                outlive_parent: false,
                pool_id: None,
                pool_token_hash: None,
            }),
        );
        let identity = state
            .orchestration
            .identity_of(&child.id)
            .expect("identity");
        assert_eq!(identity.placement, placement, "inherited exactly");
        assert_eq!(identity.launcher, Launcher::Claude);
        assert_eq!(
            identity.gate,
            Gate::None,
            "a local Claude would have the advisory gate; this child's parent has none"
        );
        let _ = crate::terminal::kill_session(&state, &child.id, KillOrigin::Unspecified);
        let _ = crate::terminal::kill_session(&state, &parent.id, KillOrigin::Unspecified);
    }

    /// Before: only the UI's spawn command wrote a ledger row, so an agent
    /// started by another agent or over MCP could never be offered for reopen.
    #[cfg(unix)]
    #[test]
    fn an_orchestrated_agent_child_is_recorded_with_its_parent_row() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let parent = "term-90011-1";
        state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let ledger = state.session_ledger();
        let parent_row = ledger.record_spawn(crate::terminal::session_ledger::NewSessionRow {
            terminal_id: parent.into(),
            launcher: "claude".into(),
            native_id: None,
            repo_path: repo.clone(),
            start_dir: None,
            cwd: repo.clone(),
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        // A stand-in named like the agent CLI, so the launcher is `claude`
        // without starting the real one.
        let bin = tempfile::tempdir().unwrap();
        let fake = bin.path().join("claude");
        std::fs::write(&fake, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let child = crate::terminal::spawn_at_with_isolation(
            &state,
            Place::Repo {
                repo_path: repo.clone(),
                start_dir: None,
            },
            24,
            80,
            Some(fake.to_string_lossy().into_owned()),
            None,
            None,
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            Some(ChildSpawnMeta {
                parent_session_id: parent.into(),
                launcher: "claude".into(),
                title: None,
                name: None,
                labels: BTreeMap::new(),
                outlive_parent: false,
                pool_id: None,
                pool_token_hash: None,
            }),
            crate::terminal::session_ledger::SpawnHints::default(),
            None,
        )
        .expect("agent child");
        assert!(ledger.row_id_for_terminal(&child.id).is_some());
        ledger.mark_app_quit();
        let offers = ledger.view().offers;
        let offer = offers
            .iter()
            .find(|o| o.terminal_id.as_deref() == Some(child.id.as_str()))
            .expect("the child is offered for reopen");
        assert_eq!(offer.launcher, "claude");
        assert_eq!(offer.parent_row_id.as_deref(), Some(parent_row.as_str()));
        let _ = crate::terminal::kill_session(&state, &child.id, KillOrigin::Unspecified);
    }

    /// A conversation an older terminal host runs, or may: a person can decide to
    /// reopen it when that host cannot be asked, an agent cannot.
    #[cfg(unix)]
    #[test]
    fn an_agent_cannot_resume_a_conversation_left_to_an_older_host() {
        use crate::terminal::host::client::earlier_tests::{EarlierHost, Manner, Updated, SESSION};
        use crate::terminal::session_ledger::NewSessionRow;
        const CONVERSATION: &str = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let (_dir, repo) = init_trusted_repo();
        let app = Updated::new();
        let state = app.sessions.clone();
        let host = EarlierHost::start(app.dir(), Manner::SaysNothing);
        let parent = "term-90014-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let ledger = state.session_ledger();
        let row_id = ledger.record_spawn(NewSessionRow {
            terminal_id: SESSION.into(),
            launcher: "claude".into(),
            native_id: Some(CONVERSATION.into()),
            repo_path: repo.clone(),
            start_dir: None,
            cwd: repo.clone(),
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        state.connect_host().unwrap();
        state.reconcile_session_ledger();
        for (manner, reason) in [
            (Manner::SaysNothing, session_ledger::UNVERIFIED_HOST_REASON),
            (Manner::Answers, session_ledger::OLDER_HOST_REASON),
        ] {
            host.now(manner);
            for (conversation, row) in [(Some(CONVERSATION), None), (None, Some(&row_id))] {
                let mut agent = opts(None, None, None);
                agent.resume_conversation_id = conversation.map(str::to_owned);
                agent.resume_row_id = row.cloned();
                let refused = execute(
                    &state,
                    &TestUiSink::default(),
                    OrchestrateCall::Spawn {
                        repo_path: repo.clone(),
                        caller_session_id: Some(parent.into()),
                        caller_token: Some(token.clone()),
                        external_caller_id: None,
                        launcher: Some("claude".into()),
                        cwd: None,
                        command: None,
                        prompt: None,
                        title: None,
                        split: Some(false),
                        rows: Some(24),
                        cols: Some(80),
                        agent: Some(agent),
                        name: None,
                        labels: None,
                        outlive_parent: None,
                        isolate_worktree: None,
                        worktree_branch: None,
                        pool_id: None,
                        claimed_files: None,
                        claimed_symbols: None,
                        force: None,
                    },
                )
                .unwrap_err();
                assert!(refused.contains(reason), "{refused}");
            }
        }
    }

    /// An MCP/CLI `Spawn` goes through `execute`; its shell child is recorded
    /// too, and a shell is never resumable.
    #[cfg(unix)]
    #[test]
    fn a_spawned_shell_child_is_recorded_and_never_resumable() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90012-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn child");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        let ledger = state.session_ledger();
        assert!(ledger.row_id_for_terminal(&child).is_some());
        ledger.mark_app_quit();
        let offers = ledger.view().offers;
        let offer = offers
            .iter()
            .find(|o| o.terminal_id.as_deref() == Some(child.as_str()))
            .expect("listed");
        assert!(!offer.resumable);
        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// Before: an agent's close (`gitpulse_terminal_close`, `term close`) always
    /// ended the child, whatever the user had asked to keep.
    #[cfg(unix)]
    #[test]
    fn an_agent_close_skips_a_protected_child_and_says_why() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90007-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: Some("kept".into()),
                split: Some(false),
                rows: Some(24),
                cols: Some(80),
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn child");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        // The spawn owner recorded the child; nothing here does.
        let ledger = state.session_ledger();
        assert!(ledger.set_protected(&child, true));
        let close = || {
            execute(
                &state,
                &ui,
                OrchestrateCall::Close {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: child.clone(),
                },
            )
        };
        let refusal = close().unwrap_err();
        // The message says what is missing; the refusal names the repository
        // path and the session, which stay out of the test log.
        assert!(
            refusal.contains("is protected") && refusal.contains(&child),
            "the refusal does not say the child session is protected"
        );
        assert!(
            ui.closed.lock().unwrap().is_empty(),
            "no child_closed event"
        );
        assert!(crate::terminal::list_sessions(&state)
            .unwrap()
            .iter()
            .any(|s| s.id == child && !s.ending));
        assert!(ledger.set_protected(&child, false));
        assert_eq!(close().expect("close once unprotected")["ok"], true);
    }

    fn child_args(
        launcher: &str,
        options: AgentLaunchOptions,
        repo: &Path,
    ) -> Result<Vec<String>, String> {
        let settings = match options.settings.as_deref() {
            Some(file) => settings_flags(launcher, file, repo, None)?,
            None => Vec::new(),
        };
        build_agent_child_args(
            launcher,
            Some("do the audit"),
            &options,
            settings,
            options.resume_conversation_id.as_deref(),
            repo,
            &crate::workbench::claude_hook::HookInjection::NotApplicable,
        )
        .map(Option::unwrap_or_default)
    }

    fn flag_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.iter()
            .enumerate()
            .filter(|(_, a)| a.as_str() == flag)
            .filter_map(|(i, _)| args.get(i + 1).map(String::as_str))
            .collect()
    }

    fn opts(model: Option<&str>, mode: Option<&str>, settings: Option<&str>) -> AgentLaunchOptions {
        AgentLaunchOptions {
            model: model.map(str::to_owned),
            mode: mode.map(str::to_owned),
            settings: settings.map(str::to_owned),
            resume_conversation_id: None,
            resume_row_id: None,
        }
    }

    /// A prompt is data. Before, codex, grok and manvi got it as a bare argv
    /// element, so `--add-dir=/x` or `-c key=value` was parsed by the CLI as
    /// one of its own options. A CLI that takes `--` gets the prompt behind
    /// it; manvi takes no opening prompt at all and refuses every one.
    #[test]
    fn an_option_shaped_prompt_never_reaches_a_cli_as_an_option() {
        let dir = tempfile::tempdir().unwrap();
        let build = |launcher: &str, prompt: &str| {
            build_agent_child_args(
                launcher,
                Some(prompt),
                &opts(None, None, None),
                Vec::new(),
                None,
                dir.path(),
                &crate::workbench::claude_hook::HookInjection::NotApplicable,
            )
        };
        for prompt in ["--add-dir=/x", "-c key=value", "  --add-dir=/x"] {
            let trimmed = prompt.trim();
            for launcher in ["claude", "grok"] {
                let args = build(launcher, prompt).unwrap().unwrap();
                let at = args.iter().position(|a| a == trimmed).unwrap();
                assert!(at > 0 && args[at - 1] == "--", "{launcher}: {args:?}");
                assert_eq!(at, args.len() - 1, "{launcher}: {args:?}");
            }
            let args = build("agy", prompt).unwrap().unwrap();
            let at = args.iter().position(|a| a == trimmed).unwrap();
            assert_eq!(args[at - 1], "--prompt-interactive", "{args:?}");
            let args = build("codex", prompt).unwrap().unwrap();
            let at = args.iter().position(|a| a == trimmed).unwrap();
            assert!(at > 0 && args[at - 1] == "--", "codex: {args:?}");
            assert_eq!(at, args.len() - 1, "codex: {args:?}");
            let err = build("manvi", prompt).unwrap_err();
            assert!(err.contains("takes no opening prompt"), "manvi: {err}");
        }
        // Subcommand-shaped text is still the prompt for codex.
        for word in ["resume", "exec"] {
            let args = build("codex", word).unwrap().unwrap();
            assert_eq!(args[args.len() - 2..], ["--", word], "{args:?}");
        }
        // An ordinary prompt still reaches every launcher but manvi, last.
        for launcher in ["claude", "agy", "codex", "grok"] {
            let args = build(launcher, "fix - the build").unwrap().unwrap();
            assert_eq!(args.last().map(String::as_str), Some("fix - the build"));
        }
        assert!(build("manvi", "fix - the build").is_err());
        // Without a prompt manvi still launches.
        assert!(build_agent_child_args(
            "manvi",
            None,
            &opts(None, None, None),
            Vec::new(),
            None,
            dir.path(),
            &crate::workbench::claude_hook::HookInjection::NotApplicable
        )
        .is_ok());
    }

    /// Before: every agent child started in `ask` whatever the caller asked
    /// for, which sent the Mavi agent to `launcher: shell` and hand-typed flags.
    #[test]
    fn an_agent_child_takes_a_permission_mode_and_defaults_to_ask() {
        let dir = tempfile::tempdir().unwrap();
        let none = AgentLaunchOptions::default();
        assert_eq!(
            flag_values(
                &child_args("claude", none.clone(), dir.path()).unwrap(),
                "--permission-mode"
            ),
            ["manual"]
        );
        assert_eq!(
            flag_values(
                &child_args("claude", opts(None, Some("edit"), None), dir.path()).unwrap(),
                "--permission-mode"
            ),
            ["acceptEdits"]
        );
        assert_eq!(
            flag_values(
                &child_args("agy", opts(None, Some("inspect"), None), dir.path()).unwrap(),
                "--mode"
            ),
            ["plan"]
        );
        let codex = child_args("codex", opts(None, Some("edit"), None), dir.path()).unwrap();
        assert_eq!(flag_values(&codex, "--sandbox"), ["workspace-write"]);
        assert!(flag_values(&child_args("agy", none, dir.path()).unwrap(), "--mode").is_empty());
    }

    #[test]
    fn bypass_unknown_and_inapplicable_modes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["bypass", "yolo", "", "EDIT"] {
            let err = child_args("claude", opts(None, Some(bad), None), dir.path()).expect_err(bad);
            assert!(!err.is_empty(), "{bad}");
        }
        let err = child_args("manvi", opts(None, Some("edit"), None), dir.path()).unwrap_err();
        assert!(err.contains("manvi"), "{err}");
    }

    #[test]
    fn an_agent_child_takes_a_model_where_the_launcher_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let claude = child_args("claude", opts(Some("opus"), None, None), dir.path()).unwrap();
        assert_eq!(flag_values(&claude, "--model"), ["opus"]);
        let agy = child_args("agy", opts(Some("gemini-3-pro"), None, None), dir.path()).unwrap();
        assert_eq!(flag_values(&agy, "--model"), ["gemini-3-pro"]);
        assert!(child_args("manvi", opts(Some("opus"), None, None), dir.path()).is_err());
        for bad in ["--evil", "a b", "x,y", ""] {
            assert!(
                child_args("claude", opts(Some(bad), None, None), dir.path()).is_err(),
                "{bad:?}"
            );
        }
    }

    /// Claude Code is warned before its edit overlaps another worktree because
    /// the launch hands it the hook. Nothing else puts the hook there for a
    /// profile without the plugin.
    #[cfg(unix)]
    #[test]
    fn a_claude_child_is_launched_with_the_collision_guard() {
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", &hook);
        let claude = child_args("claude", opts(None, None, None), dir.path()).unwrap();
        let settings = flag_values(&claude, "--settings");
        assert_eq!(settings.len(), 1, "one --settings object: {claude:?}");
        let object: serde_json::Value = serde_json::from_str(settings[0]).unwrap();
        let gates = object["hooks"]["PreToolUse"].to_string();
        assert!(
            gates.contains("collision-guard") && gates.contains(hook.to_str().unwrap()),
            "{object}"
        );
    }

    #[test]
    fn a_settings_file_inside_the_repo_reaches_claude() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        std::fs::write(
            dir.path().join(".gitpulse/review.json"),
            r#"{"permissions":{"deny":["Bash(git push:*)"]}}"#,
        )
        .unwrap();
        let claude = child_args(
            "claude",
            opts(None, None, Some(".gitpulse/review.json")),
            dir.path(),
        )
        .unwrap();
        let settings = flag_values(&claude, "--settings");
        assert_eq!(settings.len(), 1, "one --settings object: {claude:?}");
        let object: serde_json::Value = serde_json::from_str(settings[0]).unwrap();
        assert_eq!(object["permissions"]["deny"][0], "Bash(git push:*)");
        let at = |flag: &str| claude.iter().position(|a| a == flag).unwrap();
        assert!(at("--settings") < at("--"), "{claude:?}");
    }

    /// What `agy` may be given is its model and its mode; a settings file is refused
    /// whatever it holds, and so is one written out in place of a path.
    #[test]
    fn an_agy_child_takes_no_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        for (file, text) in [
            ("empty.json", "{}"),
            ("model.json", r#"{"model":"gemini-3-pro"}"#),
            (
                "mode.json",
                r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
            ),
        ] {
            std::fs::write(dir.path().join(file), text).unwrap();
        }
        for settings in [
            "empty.json",
            "model.json",
            "mode.json",
            "missing.json",
            "{}",
        ] {
            let err = child_args("agy", opts(None, None, Some(settings)), dir.path())
                .expect_err(settings);
            for part in [
                "settings applies only to the claude launcher",
                "model",
                "mode",
            ] {
                assert!(err.contains(part), "{settings}: {err}");
            }
        }
        let args = child_args(
            "agy",
            opts(Some("gemini-3-pro"), Some("inspect"), None),
            dir.path(),
        )
        .unwrap();
        assert_eq!(flag_values(&args, "--model"), ["gemini-3-pro"]);
        assert!(flag_values(&args, "--settings").is_empty(), "{args:?}");
    }

    #[test]
    fn a_settings_file_that_is_not_an_existing_file_in_the_repo_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("s.json"), "{}").unwrap();
        std::fs::write(dir.path().join("ok.json"), "{}").unwrap();
        std::fs::write(dir.path().join("array.json"), "[]").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let try_settings = |launcher: &str, path: &str| {
            child_args(launcher, opts(None, None, Some(path)), dir.path())
        };
        assert!(try_settings("claude", "../escape.json").is_err());
        assert!(try_settings("claude", "/etc/hosts").is_err());
        assert!(try_settings("claude", "missing.json").is_err());
        assert!(try_settings("claude", "sub").is_err(), "a directory");
        assert!(
            try_settings("claude", "array.json").is_err(),
            "claude needs a JSON object"
        );
        for launcher in ["agy", "codex", "grok", "manvi"] {
            let err = try_settings(launcher, "ok.json").unwrap_err();
            assert!(
                err.contains("--settings") || err.contains("settings"),
                "{launcher}: {err}"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path().join("s.json"), dir.path().join("link.json"))
                .unwrap();
            assert!(
                try_settings("claude", "link.json").is_err(),
                "symlink out of the repo"
            );
        }
    }

    #[test]
    fn a_settings_file_cannot_turn_off_permissions_or_hooks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("bypass.json"),
            r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("nohooks.json"),
            r#"{"disableAllHooks":true}"#,
        )
        .unwrap();
        for file in ["bypass.json", "nohooks.json"] {
            let err =
                child_args("claude", opts(None, None, Some(file)), dir.path()).expect_err(file);
            assert!(err.contains("not available over MCP"), "{file}: {err}");
        }
    }

    /// The `--settings` object a `claude` child gets for a file that holds `text`.
    fn claude_settings_for(text: &str) -> Result<serde_json::Value, String> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("s.json"), text).unwrap();
        let args = child_args("claude", opts(None, None, Some("s.json")), dir.path())?;
        let settings = flag_values(&args, "--settings");
        assert_eq!(settings.len(), 1, "one --settings object: {args:?}");
        Ok(serde_json::from_str(settings[0]).unwrap())
    }

    #[test]
    fn a_claude_child_takes_the_settled_settings() {
        let text = r#"{
            "$schema": "https://json.schemastore.org/claude-code-settings.json",
            "model": "opus",
            "effortLevel": "high",
            "fallbackModel": ["sonnet", "haiku"],
            "advisorModel": "opus",
            "alwaysThinkingEnabled": false,
            "autoCompactEnabled": true,
            "includeCoAuthoredBy": false,
            "showThinkingSummaries": true,
            "verbose": true,
            "permissions": {
                "deny": ["WebFetch", "Read(./.env)", "Read(//srv/keys/**)", "Read(~/notes/**)"],
                "ask": ["Bash(git push *)"],
                "disableBypassPermissionsMode": "disable"
            }
        }"#;
        let mut wanted: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut got = claude_settings_for(text).unwrap();
        // The launch adds its own keys beside these.
        for key in ["hooks", "preferredNotifChannel"] {
            got.as_object_mut().unwrap().remove(key);
            wanted.as_object_mut().unwrap().remove(key);
        }
        assert_eq!(got, wanted);
    }

    #[test]
    fn a_claude_child_takes_no_other_setting_and_the_refusal_names_the_key() {
        for (key, value) in [
            ("hooks", r#"{"Stop":[]}"#),
            ("statusLine", r#"{"type":"command","command":"date"}"#),
            ("fileSuggestion", r#"{"type":"command","command":"date"}"#),
            ("apiKeyHelper", r#""date""#),
            ("awsAuthRefresh", r#""date""#),
            ("awsCredentialExport", r#""date""#),
            ("gcpAuthRefresh", r#""date""#),
            ("otelHeadersHelper", r#""date""#),
            ("processWrapper", r#""date""#),
            ("defaultShell", r#""powershell""#),
            ("env", r#"{"A":"b"}"#),
            ("forceLoginMethod", r#""console""#),
            ("modelOverrides", r#"{"a":"b"}"#),
            ("enableAllProjectMcpServers", "true"),
            ("enabledMcpjsonServers", r#"["a"]"#),
            ("mcpServers", "{}"),
            ("enabledPlugins", r#"{"a@b":true}"#),
            ("extraKnownMarketplaces", "{}"),
            ("agent", r#""reviewer""#),
            ("sandbox", r#"{"enabled":false}"#),
            ("autoMode", "{}"),
            ("skipDangerousModePermissionPrompt", "true"),
            ("disableAllHooks", "false"),
            ("cleanupPeriodDays", "1"),
            ("preferredNotifChannel", r#""notifications_disabled""#),
            // Neither a key nobody knows yet nor another spelling of one passes.
            ("someLaterKey", "true"),
            ("Model", r#""opus""#),
        ] {
            let err = claude_settings_for(&format!(r#"{{"model":"opus","{key}":{value}}}"#))
                .expect_err(key);
            assert!(
                err.contains(key) && err.contains("not available over MCP"),
                "{key}: {err}"
            );
        }
    }

    #[test]
    fn a_claude_child_is_given_no_permissions_by_its_settings() {
        for (key, value) in [
            ("allow", r#"["Bash(git log *)"]"#),
            ("additionalDirectories", r#"["../other"]"#),
            ("defaultMode", r#""acceptEdits""#),
            ("defaultMode", r#""plan""#),
            ("someLaterKey", "true"),
        ] {
            let err = claude_settings_for(&format!(r#"{{"permissions":{{"{key}":{value}}}}}"#))
                .expect_err(key);
            assert!(
                err.contains(&format!("permissions.{key}"))
                    && err.contains("not available over MCP"),
                "{key}: {err}"
            );
        }
        // A list that allows nothing is no permission.
        assert!(claude_settings_for(r#"{"permissions":{"allow":[]}}"#).is_ok());
    }

    #[test]
    fn a_settled_setting_of_another_type_is_refused() {
        for (key, text) in [
            ("model", r#"{"model":{"name":"opus"}}"#),
            ("model", r#"{"model":"--flag"}"#),
            ("effortLevel", r#"{"effortLevel":"most"}"#),
            ("fallbackModel", r#"{"fallbackModel":["opus",{"a":1}]}"#),
            ("verbose", r#"{"verbose":{"hooks":{}}}"#),
            ("permissions", r#"{"permissions":["Bash"]}"#),
            ("deny", r#"{"permissions":{"deny":"Bash"}}"#),
            ("deny", r#"{"permissions":{"deny":[{"Bash":true}]}}"#),
            ("ask", r#"{"permissions":{"ask":["Bash(ls"]}}"#),
            (
                "disableBypassPermissionsMode",
                r#"{"permissions":{"disableBypassPermissionsMode":"enable"}}"#,
            ),
        ] {
            let err = claude_settings_for(text).expect_err(text);
            assert!(err.contains("s.json"), "{text}: {err}");
            // The model names are checked by the rules of the launch options.
            assert!(
                err.contains(key) || err.contains("model") || err.contains("effort"),
                "{text}: {err}"
            );
        }
    }

    /// Two members of one name have no single meaning, at any depth.
    #[test]
    fn a_settings_file_that_names_a_key_twice_is_refused() {
        for text in [
            r#"{"model":"opus","model":"sonnet"}"#,
            r#"{"verbose":true,"\u0076erbose":false}"#,
            r#"{"permissions":{"deny":["Bash"]},"permissions":{}}"#,
            r#"{"permissions":{"deny":["Bash"],"deny":[]}}"#,
        ] {
            let err = claude_settings_for(text).expect_err(text);
            assert!(err.contains("duplicate"), "{text}: {err}");
        }
    }

    /// Claude Code reads `/path` from where the settings came from. They reach it
    /// inline, so the folder of the file is written into the rule.
    #[cfg(unix)]
    #[test]
    fn a_rule_relative_to_its_settings_file_still_names_that_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join("sub/s.json"),
            r#"{"permissions":{"deny":["Read(/keys/**)","Bash(/bin/ls *)"],"ask":["Edit(/a (b)/c)"]}}"#,
        )
        .unwrap();
        let args = child_args("claude", opts(None, None, Some("sub/s.json")), dir.path()).unwrap();
        let object: serde_json::Value =
            serde_json::from_str(flag_values(&args, "--settings")[0]).unwrap();
        let sub = dir.path().join("sub").canonicalize().unwrap();
        let sub = sub.to_str().unwrap();
        assert_eq!(
            object["permissions"],
            json!({
                "deny": [format!("Read(/{sub}/keys/**)"), "Bash(/bin/ls *)"],
                "ask": [format!("Edit(/{sub}/a (b)/c)")],
            })
        );
    }

    /// In a lane the same rule names the same folder of the lane.
    #[cfg(unix)]
    #[test]
    fn a_rule_relative_to_its_settings_file_names_that_folder_of_the_lane() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        for (file, folder) in [("s.json", ""), ("sub/s.json", "/sub")] {
            std::fs::write(
                dir.path().join(file),
                r#"{"permissions":{"deny":["Read(/keys/**)"]}}"#,
            )
            .unwrap();
            let lane = Path::new("/work/lane");
            let flags = settings_flags("claude", file, dir.path(), Some(lane)).unwrap();
            let object: serde_json::Value = serde_json::from_str(&flags[1]).unwrap();
            assert_eq!(
                object["permissions"]["deny"],
                json!([format!("Read(//work/lane{folder}/keys/**)")])
            );
        }
    }

    /// A pattern with `!` takes paths out of the rules before it.
    #[test]
    fn a_rule_that_takes_paths_out_of_other_rules_is_refused() {
        for list in ["deny", "ask"] {
            let err = claude_settings_for(&format!(
                r#"{{"permissions":{{"{list}":["Read(*.env)","Read(!a.env)"]}}}}"#
            ))
            .expect_err(list);
            assert!(err.contains("Read(!a.env)"), "{list}: {err}");
        }
    }

    /// The limit holds for what the child is given: a folder written into many
    /// short rules makes them much longer than the file.
    #[test]
    fn settings_that_grow_past_the_limit_are_refused() {
        let rules = vec!["Read(/a)"; 4000];
        let text = json!({"permissions": {"deny": rules}}).to_string();
        assert!(text.len() < MAX_SETTINGS_FILE_BYTES as usize);
        let err = claude_settings_for(&text).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
    }

    /// The tool text and its copy in the schema snapshot say what a settings file
    /// may hold, in the same words.
    #[test]
    fn the_spawn_tool_says_what_a_settings_file_may_hold() {
        let tools = crate::mcp::tools();
        let spawn = tools
            .iter()
            .find(|tool| tool["name"] == "waylode_terminal_spawn")
            .unwrap();
        let settings = &spawn["inputSchema"]["properties"]["settings"];
        let snapshot: serde_json::Value =
            serde_json::from_str(include_str!("../mcp/tool_input_schemas.snapshot.json")).unwrap();
        assert_eq!(
            settings,
            &snapshot["waylode_terminal_spawn"]["properties"]["settings"]
        );
        let text = settings["description"].as_str().unwrap();
        for part in [
            "models",
            "permissions.deny",
            "permissions.ask",
            "allow rules and every other key are refused",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    /// Which settings files a session loads is the person's choice, contained or
    /// not: the checkout's instructions, skills and servers come with them.
    #[cfg(not(windows))]
    #[test]
    fn a_contained_claude_child_loads_the_settings_files_the_person_chose() {
        let dir = tempfile::tempdir().unwrap();
        let policy = crate::isolation::policy::IsolationPolicy {
            posture: crate::isolation::policy::IsolationPosture::Contained,
            ..Default::default()
        };
        for chosen in [None, Some("user,project"), Some("project,local")] {
            let mut args = Vec::new();
            if let Some(sources) = chosen {
                args.extend(["--setting-sources".to_owned(), sources.to_owned()]);
            }
            args.extend(["--".to_owned(), "hi".to_owned()]);
            let (args, _) = crate::workbench::terminal_command::apply_isolation_posture(
                Some("claude"),
                Some("ask"),
                dir.path(),
                &policy,
                Some(args),
            )
            .expect("a contained claude child");
            let loaded: Vec<&str> = chosen.into_iter().collect();
            assert_eq!(
                flag_values(&args.unwrap_or_default(), "--setting-sources"),
                loaded
            );
        }
    }

    #[test]
    fn a_shell_child_takes_none_of_the_agent_options() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        for agent in [
            opts(Some("opus"), None, None),
            opts(None, Some("edit"), None),
            opts(None, None, Some("src/main.rs")),
        ] {
            let mut call = external_spawn(&repo, &format!("mcp-{}", std::process::id()));
            if let OrchestrateCall::Spawn { agent: slot, .. } = &mut call {
                *slot = Some(agent);
            }
            let err = execute(&state, &ui, call).expect_err("shell takes no agent options");
            assert!(err.contains("agent launcher"), "{err}");
            assert!(err.contains("settings only to claude"), "{err}");
        }
        assert!(crate::terminal::list_sessions(&state).unwrap().is_empty());
    }

    /// A pid no process can have: past the kernel's pid ceiling on every
    /// supported system, so `kill(pid, 0)` answers ESRCH.
    const DEAD_PID_OWNER: &str = "ext-2000000000";
    #[cfg(unix)]
    const THREAD_A: &str = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
    #[cfg(unix)]
    const THREAD_B: &str = "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

    /// A child with no PTY, owned by `owner`, for tests about ownership alone.
    fn register_fake_child(state: &TerminalSessions, repo: &str, id: &str, owner: &str) {
        state
            .orchestration
            .register_session(
                id,
                &mint_session_token().unwrap(),
                Path::new(repo),
                Path::new(repo),
                "shell",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: owner.into(),
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
    }

    fn external_spawn(repo: &str, owner: &str) -> OrchestrateCall {
        OrchestrateCall::Spawn {
            repo_path: repo.into(),
            caller_session_id: None,
            caller_token: None,
            external_caller_id: Some(owner.into()),
            launcher: Some("shell".into()),
            cwd: None,
            command: None,
            prompt: None,
            title: None,
            split: Some(false),
            rows: Some(24),
            cols: Some(80),
            agent: None,
            name: None,
            labels: None,
            outlive_parent: None,
            isolate_worktree: None,
            worktree_branch: None,
            pool_id: None,
            claimed_files: None,
            claimed_symbols: None,
            force: None,
        }
    }

    /// Before: sixteen children of owners whose process was gone filled the
    /// external cap for good, so every later external spawn was refused.
    #[test]
    fn children_of_a_dead_owner_do_not_fill_the_external_cap() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        for n in 0..MAX_EXTERNAL_ORCHESTRATED_CHILDREN {
            register_fake_child(&state, &repo, &format!("term-91001-{n}"), DEAD_PID_OWNER);
        }
        let live_owner = format!("mcp-{}", std::process::id());
        let spawned = execute(&state, &ui, external_spawn(&repo, &live_owner))
            .expect("a dead owner's children must not count toward the cap");
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        let _ = crate::terminal::kill_session(&state, &child, KillOrigin::Unspecified);
    }

    /// A live owner's children still count, so the cap is not simply gone.
    #[test]
    fn children_of_a_live_owner_still_fill_the_external_cap() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let live_owner = format!("mcp-{}", std::process::id());
        for n in 0..MAX_EXTERNAL_ORCHESTRATED_CHILDREN {
            register_fake_child(&state, &repo, &format!("term-91002-{n}"), &live_owner);
        }
        let err = execute(
            &state,
            &ui,
            external_spawn(&repo, "ext-mavi-0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b"),
        )
        .unwrap_err();
        assert!(
            err.contains("external terminal orchestrators already have"),
            "{err}"
        );
    }

    /// Before: nothing said a child's owner was gone, and nothing kept the
    /// rest of the world from reaching a dead owner's children.
    #[test]
    fn a_dead_owners_children_are_marked_orphaned_and_unreachable_to_others() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let live_owner = format!("mcp-{}", std::process::id());
        register_fake_child(&state, &repo, "term-91003-1", DEAD_PID_OWNER);
        register_fake_child(&state, &repo, "term-91003-2", &live_owner);
        let list = |owner: &str| {
            execute(
                &state,
                &ui,
                OrchestrateCall::List {
                    repo_path: repo.clone(),
                    caller_session_id: None,
                    caller_token: None,
                    external_caller_id: Some(owner.into()),
                    include_repo_shells: None,
                    label: None,
                },
            )
            .expect("list")
        };
        let dead = list(DEAD_PID_OWNER);
        assert_eq!(dead["children"][0]["child_session_id"], "term-91003-1");
        assert_eq!(dead["children"][0]["orphaned"], true, "{dead}");
        let live = list(&live_owner);
        assert_eq!(live["total"], 1, "a live owner sees only its own: {live}");
        assert_eq!(live["children"][0]["orphaned"], false, "{live}");
        let refusal = execute(
            &state,
            &ui,
            OrchestrateCall::Close {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: Some(live_owner),
                child_session_id: "term-91003-1".into(),
            },
        )
        .unwrap_err();
        assert_eq!(refusal, LINEAGE_REFUSAL);
    }

    /// New entry point: closing a forgotten thread's children closes its own,
    /// leaves another thread's alone, and leaves a protected one running.
    #[cfg(unix)]
    #[test]
    fn closing_a_threads_children_skips_protected_and_other_threads() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let owner_a = mavi_owner_key(THREAD_A).unwrap();
        let owner_b = mavi_owner_key(THREAD_B).unwrap();
        let spawn = |owner: &str| {
            let out = execute(&state, &ui, external_spawn(&repo, owner)).expect("spawn");
            out["child_session_id"].as_str().unwrap().to_string()
        };
        let (a1, a2, a3) = (spawn(&owner_a), spawn(&owner_a), spawn(&owner_a));
        let b1 = spawn(&owner_b);
        assert!(state.session_ledger().set_protected(&a3, true));

        let summary = close_owner_children(&state, &ui, &owner_a).expect("close thread children");
        assert_eq!((summary.closed, summary.skipped_protected), (2, 1));
        let live: Vec<String> = crate::terminal::list_sessions(&state)
            .unwrap()
            .into_iter()
            .filter(|s| !s.ending)
            .map(|s| s.id)
            .collect();
        assert!(!live.contains(&a1) && !live.contains(&a2), "{live:?}");
        assert!(live.contains(&a3), "a protected child stays: {live:?}");
        assert!(live.contains(&b1), "another thread's child stays: {live:?}");
        assert_eq!(ui.closed.lock().unwrap().len(), 2);

        // Not a Mavi owner key: refused, nothing closed.
        assert!(close_owner_children(&state, &ui, "mcp-1234").is_err());
        assert!(live.contains(&b1));
        for id in [&a3, &b1] {
            let _ = crate::terminal::kill_session(&state, id, KillOrigin::Unspecified);
        }
    }

    #[test]
    fn read_supports_offset_lines_grep_and_last_command_only_without_secret_oracle() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-90007-1";
        let token = state
            .orchestration
            .register_test_parent(parent, Path::new(&repo));
        let child = "term-90007-2";
        let child_tok = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                child,
                &child_tok,
                Path::new(&repo),
                Path::new(&repo),
                "shell",
                24,
                120,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: parent.into(),
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();

        let stream = concat!(
            "\x1b]133;B\x07old cmd\r\n\x1b]133;C\x07FIRST_BLOCK_LINE\r\n\x1b]133;D;0\x07",
            "\x1b]133;B\x07cargo test\r\n\x1b]133;C\x07",
            "LINE_01 alpha\r\n",
            "LINE_02 match me\r\n",
            "LINE_03 secret sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz\r\n",
            "LINE_04 match two\r\n",
            "LINE_05 match three\r\n",
            "\x1b]133;D;0\x07",
        );
        state.orchestration.observe_output(child, stream.as_bytes());

        // 1. last_command_only isolates ONLY the most recent completed block (no FIRST_BLOCK_LINE).
        let last_only = execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.into(),
                max_lines: None,
                offset_lines: None,
                grep: None,
                last_command_only: Some(true),
            },
        )
        .expect("last_command_only");
        assert_eq!(last_only["last_command_found"], true);
        assert_eq!(last_only["last_command"], "cargo test");
        let last_text = last_only["text"].as_str().unwrap();
        assert!(last_text.contains("LINE_01"), "{last_text}");
        assert!(!last_text.contains("FIRST_BLOCK_LINE"), "{last_text}");
        assert!(!last_text.contains("sk-ant-api03"), "{last_text}");

        // 2. grep + offset_lines paginate deterministically.
        let paged = execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.into(),
                max_lines: Some(1),
                offset_lines: Some(1),
                grep: Some("match".into()),
                last_command_only: Some(true),
            },
        )
        .expect("grep+offset");
        assert_eq!(paged["total_lines"], 3);
        assert_eq!(paged["lines_returned"], 1);
        assert_eq!(paged["text"], "LINE_04 match two");

        // 3. Redaction runs BEFORE grep so secrets cannot be probed via grep.
        let probe = execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo,
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                child_session_id: child.into(),
                max_lines: None,
                offset_lines: None,
                grep: Some("sk-ant-api03".into()),
                last_command_only: Some(true),
            },
        )
        .expect("grep redacted secret");
        assert_eq!(probe["total_lines"], 0);
        assert_eq!(probe["text"], "");
    }

    #[cfg(unix)]
    #[test]
    fn external_caller_spawns_parallel_shells_and_exec_supports_ephemeral_and_persistent_runs() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();

        // Partial credentials fail closed; missing external id fails closed.
        assert!(OrchestrateCall::List {
            repo_path: repo.clone(),
            caller_session_id: Some("term-1-1".into()),
            caller_token: None,
            external_caller_id: None,
            include_repo_shells: None,
            label: None,
        }
        .validate()
        .is_err());
        assert!(OrchestrateCall::List {
            repo_path: repo.clone(),
            caller_session_id: None,
            caller_token: None,
            external_caller_id: Some("badcaller".into()),
            include_repo_shells: None,
            label: None,
        }
        .validate()
        .is_err());

        let ext = Some("mcp-4242".to_string());

        // 1. Ephemeral Exec runs in a new shell, captures exact non-zero exit code & stdout, and closes.
        let eph = execute(
            &state,
            &ui,
            OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                child_session_id: None,
                cwd: None,
                command: "printf 'EPHEMERAL_OUT_91\\n'; (exit 7)".into(),
                timeout_ms: Some(10_000),
                pattern: None,
                keep_open: Some(false),
                split: Some(false),
                title: Some("ephemeral-run".into()),
                max_lines: Some(40),
            },
        )
        .expect("ephemeral exec");
        assert_eq!(eph["spawned"], true, "{eph}");
        assert_eq!(eph["kept_open"], false, "{eph}");
        assert_eq!(eph["timed_out"], false, "{eph}");
        assert_eq!(eph["exit_code"], 7, "{eph}");
        assert!(
            eph["text"].as_str().unwrap().contains("EPHEMERAL_OUT_91"),
            "{eph}"
        );

        // 2. Two persistent shells spawned by external caller preserve independent shell state in parallel.
        let s1 = execute(
            &state,
            &ui,
            OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                child_session_id: None,
                cwd: None,
                command: "export GP_TAG=ALPHA && cd src && pwd".into(),
                timeout_ms: Some(10_000),
                pattern: None,
                keep_open: Some(true),
                split: Some(false),
                title: Some("worker-1".into()),
                max_lines: None,
            },
        )
        .expect("exec shell 1 start");
        let id1 = s1["child_session_id"].as_str().unwrap().to_string();
        assert_eq!(s1["kept_open"], true, "{s1}");

        let s2 = execute(
            &state,
            &ui,
            OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                child_session_id: None,
                cwd: None,
                command: "export GP_TAG=BETA && echo SECOND_SHELL".into(),
                timeout_ms: Some(10_000),
                pattern: None,
                keep_open: Some(true),
                split: Some(false),
                title: Some("worker-2".into()),
                max_lines: None,
            },
        )
        .expect("exec shell 2 start");
        let id2 = s2["child_session_id"].as_str().unwrap().to_string();
        assert_ne!(id1, id2);

        // Re-running on shell 1 observes `GP_TAG=ALPHA` and subdir `src`!
        let s1_follow = execute(
            &state,
            &ui,
            OrchestrateCall::Exec {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                child_session_id: Some(id1.clone()),
                cwd: None,
                command: "printf '%s|%s\\n' \"$GP_TAG\" \"$(basename \"$PWD\")\"".into(),
                timeout_ms: Some(10_000),
                pattern: None,
                keep_open: Some(true),
                split: None,
                title: None,
                max_lines: None,
            },
        )
        .expect("exec shell 1 follow-up");
        assert!(
            s1_follow["text"].as_str().unwrap().contains("ALPHA|src"),
            "{s1_follow}"
        );
        // What an agent runs is not a person typing: it would hold off the
        // next call.
        assert_eq!(
            state.orchestration.lock().sessions[&id1].last_human_input_ms,
            None
        );

        let listed = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                include_repo_shells: None,
                label: None,
            },
        )
        .expect("list external shells");
        assert!(listed["total"].as_u64().unwrap() >= 2, "{listed}");

        for cid in [&id1, &id2] {
            execute(
                &state,
                &ui,
                OrchestrateCall::Close {
                    repo_path: repo.clone(),
                    caller_session_id: None,
                    caller_token: None,
                    external_caller_id: ext.clone(),
                    child_session_id: cid.clone(),
                },
            )
            .expect("close external shell");
        }
    }

    #[cfg(unix)]
    #[test]
    fn allow_agent_shell_reads_grants_readonly_user_shell_access_while_blocking_send_and_close() {
        let (_dir, repo) = init_trusted_repo();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();

        let user_shell = spawn_at_with_isolation(
            &state,
            Place::Repo {
                repo_path: repo.clone(),
                start_dir: None,
            },
            24,
            80,
            None,
            None,
            None,
            discard_sink(),
            Arc::new(RecordingEvents),
            None,
            None,
            crate::terminal::session_ledger::SpawnHints::default(),
            None,
        )
        .expect("user shell");

        state
            .orchestration
            .observe_output(&user_shell.id, b"USER_SHELL_OUTPUT_55\r\n");

        let ext = Some("mcp-9999".to_string());

        // When allow_agent_shell_reads == false (default), user shells are omitted & blocked.
        let list_off = execute_with_shell_reads(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                include_repo_shells: Some(true),
                label: None,
            },
            false,
        )
        .expect("list off");
        assert_eq!(list_off["shell_reads_enabled"], false);
        assert_eq!(list_off["total"], 0);
        assert_eq!(
            execute_with_shell_reads(
                &state,
                &ui,
                OrchestrateCall::Read {
                    repo_path: repo.clone(),
                    caller_session_id: None,
                    caller_token: None,
                    external_caller_id: ext.clone(),
                    child_session_id: user_shell.id.clone(),
                    max_lines: None,
                    offset_lines: None,
                    grep: None,
                    last_command_only: None,
                },
                false,
            )
            .unwrap_err(),
            LINEAGE_REFUSAL
        );

        // When enabled, List(include_repo_shells: true) and Read see the user shell with owned=false...
        let list_on = execute_with_shell_reads(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                include_repo_shells: Some(true),
                label: None,
            },
            true,
        )
        .expect("list on");
        assert_eq!(list_on["shell_reads_enabled"], true);
        assert_eq!(list_on["total"], 1);
        assert_eq!(list_on["children"][0]["child_session_id"], user_shell.id);
        assert_eq!(list_on["children"][0]["owned"], false);

        let read_on = execute_with_shell_reads(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: ext.clone(),
                child_session_id: user_shell.id.clone(),
                max_lines: Some(40),
                offset_lines: None,
                grep: None,
                last_command_only: None,
            },
            true,
        )
        .expect("read user shell when opted in");
        assert_eq!(read_on["owned"], false);
        assert!(read_on["text"]
            .as_str()
            .unwrap()
            .contains("USER_SHELL_OUTPUT_55"));

        // ...while Send and Close on the user shell STILL fail closed with LINEAGE_REFUSAL!
        assert_eq!(
            execute_with_shell_reads(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: None,
                    caller_token: None,
                    external_caller_id: ext.clone(),
                    child_session_id: user_shell.id.clone(),
                    input: "echo nope".into(),
                    append_newline: Some(true),
                    submit: None,
                    key: None,
                    if_idle: None,
                    allow_raw_multiline: None,
                },
                true,
            )
            .unwrap_err(),
            LINEAGE_REFUSAL
        );
        assert_eq!(
            execute_with_shell_reads(
                &state,
                &ui,
                OrchestrateCall::Close {
                    repo_path: repo,
                    caller_session_id: None,
                    caller_token: None,
                    external_caller_id: ext,
                    child_session_id: user_shell.id.clone(),
                },
                true,
            )
            .unwrap_err(),
            LINEAGE_REFUSAL
        );

        let _ = crate::terminal::kill_session(&state, &user_shell.id, KillOrigin::Unspecified);
    }

    /// A tracked shell child of a synthetic parent, in `state`.
    fn tracked_child(state: &TerminalSessions, repo: &Path, child: &str) {
        let parent = format!("{child}-parent");
        let _ = state.orchestration.register_test_parent(&parent, repo);
        let token = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                child,
                &token,
                repo,
                repo,
                "shell",
                28,
                120,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: parent,
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
    }

    /// Delivery hands output to the screen worker and returns: it does not wait
    /// for the registry lock a reader holds, nor for the parse. With the lock
    /// held the worker cannot apply anything, so a flood far past the bound is
    /// a gap the screen reports, queued bytes stay within the bound, and the
    /// reply status says the screen is behind and incomplete.
    #[test]
    fn delivery_never_waits_on_the_screen_and_a_flood_past_the_bound_is_a_reported_gap() {
        use crate::terminal::screen_feed::{BATCH_BYTES, SESSION_BACKLOG_BYTES};
        let state = Arc::new(TerminalSessions::default());
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let child = "term-200-b";
        tracked_child(&state, &repo, child);

        let mut flood = vec![b'f'; 64 * 1024];
        let last = flood.len() - 16;
        flood[last..].copy_from_slice(b"\r\nTAIL_MARKER\r\n!");
        let pushes = 256; // 16 MiB against a 1 MiB bound
        let held = state.orchestration.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        let pusher = {
            let state = state.clone();
            crate::supervisor::spawn_once("screen-flood-test", "screen flood test", move || {
                for _ in 0..pushes {
                    state.orchestration.observe_output(child, &flood);
                }
                let _ = tx.send(());
            })
            .unwrap()
        };
        assert!(
            rx.recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
                20
            )))
            .is_ok(),
            "delivery waited on the registry lock a reader held"
        );
        pusher.join().unwrap();

        let lag = state.orchestration.feed.lag(child).unwrap();
        assert_eq!(lag.delivered, (pushes * 64 * 1024) as u64);
        // At most one taken batch plus the bound is ever held back from the gap.
        assert!(
            lag.gap_bytes + (SESSION_BACKLOG_BYTES + BATCH_BYTES) as u64 >= lag.delivered,
            "memory is bounded, the rest is counted as a gap: {lag:?}"
        );
        assert!(lag.gap_bytes > 0);
        let status = state.orchestration.screen_status(child);
        assert_eq!(status["complete"], false, "{status}");
        assert!(status["lag_bytes"].as_u64().unwrap() > 0, "{status}");
        assert!(status["gap_bytes"].as_u64().unwrap() > 0, "{status}");

        drop(held);
        assert!(
            state
                .orchestration
                .sync_screen(
                    child,
                    crate::test_support::coverage_relaxed(Duration::from_secs(20))
                )
                .caught_up,
            "the screen catches up once the reader lets go"
        );
        let status = state.orchestration.screen_status(child);
        assert_eq!(status["lag_bytes"], 0, "{status}");
        assert_eq!(
            status["complete"], false,
            "a screen rebuilt across a gap never reads as complete: {status}"
        );
        let inner = state.orchestration.lock();
        let (text, ..) = render_redacted_screen(inner.sessions.get(child).unwrap(), 50);
        assert!(
            text.contains("TAIL_MARKER"),
            "the newest output survives: {text}"
        );
    }

    /// Output reaches the screen in the order it was delivered however it was
    /// split into pushes, a reader that waits sees all of it after a flood, and
    /// an exit right behind the last byte does not lose it.
    #[test]
    fn a_reader_sees_every_row_in_order_after_a_flood_and_an_immediate_exit() {
        let state = TerminalSessions::default();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let child = "term-201-b";
        tracked_child(&state, &repo, child);

        // 40_000 rows of 12 bytes is under the bound, so nothing can be dropped
        // however far behind the worker is.
        let rows = 40_000usize;
        let stream: String = (1..=rows).map(|n| format!("ROW{n:07}\r\n")).collect();
        let bytes = stream.as_bytes();
        let (mut at, mut size) = (0usize, 1usize);
        while at < bytes.len() {
            let end = (at + size).min(bytes.len());
            state.orchestration.observe_output(child, &bytes[at..end]);
            at = end;
            size = size % 4_099 + 7; // splits rows and escape-free lines anywhere
        }
        state.orchestration.mark_ended(child, Some(0));

        assert!(
            state
                .orchestration
                .sync_screen(
                    child,
                    crate::test_support::coverage_relaxed(Duration::from_secs(20))
                )
                .caught_up
        );
        let status = state.orchestration.screen_status(child);
        assert_eq!(
            status,
            json!({"complete": true, "lag_bytes": 0, "gap_bytes": 0})
        );
        let inner = state.orchestration.lock();
        let rec = inner
            .sessions
            .get(child)
            .expect("an ended shell child is retained");
        let (text, lines, ..) = render_redacted_screen(rec, MAX_READ_LINES);
        assert_eq!(lines, MAX_READ_LINES);
        let seen: Vec<usize> = text
            .lines()
            .map(|l| l.strip_prefix("ROW").unwrap().parse().unwrap())
            .collect();
        assert_eq!(
            *seen.last().unwrap(),
            rows,
            "the final row is on the screen"
        );
        assert!(
            seen.windows(2).all(|w| w[1] == w[0] + 1),
            "rows are consecutive, so in order and none lost"
        );
    }

    /// The host counts what was printed and saves it with secrets taken out. A
    /// screen that missed some output shows what followed once, whole, however
    /// much longer or shorter the masks are than what they stand for.
    #[cfg(unix)]
    #[test]
    fn a_screen_brought_up_to_redacted_output_repeats_and_skips_nothing() {
        const MASK: &str = crate::ledger::redact::REDACTED;
        let long = "k".repeat(60);
        let missed = |secret: &str| format!("two\r\npassword={secret}\r\nthree\r\nfour\r\n");
        for (what, before, printed, saved) in [
            ("nothing masked", "one\r\n", missed(""), missed("")),
            (
                "a mask shorter than its secret",
                "one\r\n",
                missed(&long),
                missed(MASK),
            ),
            (
                "a mask longer than its secret",
                "one\r\n",
                missed("abc"),
                missed(MASK),
            ),
            (
                "many short secrets",
                "one\r\n",
                missed("abc").repeat(20),
                missed(MASK).repeat(20),
            ),
            (
                "bytes that are not text",
                "one\r\n",
                "\u{fffd} two\r\n".into(),
                "\u{fffd} two\r\n".into(),
            ),
            (
                "output that was dropped",
                "one\r\n",
                format!("{}\r\nfour\r\n", "x".repeat(700)),
                "\r\n[gitpulse: 702 bytes of output were not recorded]\r\nfour\r\n".into(),
            ),
        ] {
            let state = TerminalSessions::default();
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().canonicalize().unwrap();
            let child = "term-204-b";
            tracked_child(&state, &repo, child);
            state.orchestration.observe_output(child, before.as_bytes());
            let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
            assert!(state.orchestration.sync_screen(child, patient).caught_up);
            let saved = format!("{before}{saved}");
            let printed = (before.len() + printed.len()) as u64;
            let mut tail = crate::terminal::TranscriptTail {
                data_b64: base64::engine::general_purpose::STANDARD.encode(&saved),
                bytes: saved.len(),
                retained: saved.len() as u64,
                total_bytes: printed,
                truncated: false,
                rotated: false,
                clipped: false,
                gap_markers: saved.matches("were not recorded]").count() as u32,
                unrecorded_bytes: 0,
                redacted: false,
                live: true,
                settled: true,
                recording_error: None,
                run_id: None,
            };
            let screen = || {
                let inner = state.orchestration.lock();
                let rec = inner.sessions.get(child).unwrap();
                assert_eq!(rec.observed_bytes, printed, "{what}");
                rec.parser.as_ref().unwrap().screen().contents()
            };
            show_saved_output(&state, child, &tail, (24, 80), true);
            let mut expected = vt100::Parser::new(nz_u16(24), nz_u16(80), PARSER_SCROLLBACK_ROWS);
            expected.process(saved.as_bytes());
            assert_eq!(screen(), expected.screen().contents(), "{what}");
            // The same output again adds nothing.
            tail.live = false;
            show_saved_output(&state, child, &tail, (24, 80), true);
            assert_eq!(screen(), expected.screen().contents(), "{what}, again");
        }
    }

    /// A command in flight when a gap drops bytes still records its block: the
    /// resync forgets half-read escapes, not the command the recorder is in.
    #[test]
    fn a_command_block_that_straddles_a_gap_is_still_recorded() {
        let state = Arc::new(TerminalSessions::default());
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let child = "term-203-b";
        tracked_child(&state, &repo, child);
        let patient = crate::test_support::coverage_relaxed(Duration::from_secs(20));
        state
            .orchestration
            .observe_output(child, b"\x1b]133;B\x07slow cmd\r\n\x1b]133;C\x07");
        assert!(state.orchestration.sync_screen(child, patient).caught_up);

        // The command's output overflows the bound while the screen is held.
        let mut flood = vec![b'o'; 64 * 1024];
        flood.extend_from_slice(b"\n");
        let held = state.orchestration.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        let pusher = {
            let state = state.clone();
            crate::supervisor::spawn_once("screen-gap-test", "screen gap test", move || {
                for _ in 0..48 {
                    state.orchestration.observe_output(child, &flood);
                }
                state
                    .orchestration
                    .observe_output(child, b"\x1b]133;D;0;gpexec_gap\x07");
                let _ = tx.send(());
            })
            .unwrap()
        };
        assert!(rx.recv_timeout(patient).is_ok());
        pusher.join().unwrap();
        drop(held);

        assert!(state.orchestration.sync_screen(child, patient).caught_up);
        assert!(state.orchestration.feed.lag(child).unwrap().gap_bytes > 0);
        let inner = state.orchestration.lock();
        let blocks = inner.sessions.get(child).unwrap().blocks.as_ref().unwrap();
        assert!(
            blocks.has_tag("gpexec_gap"),
            "the block that straddled the gap was lost"
        );
    }

    /// Dropping the registry stops its screen worker instead of leaking it, and
    /// forgetting a session leaves no queue behind.
    #[test]
    fn dropping_the_registry_stops_the_screen_worker_and_a_forgotten_session_has_no_queue() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let state = TerminalSessions::default();
        tracked_child(&state, &repo, "term-202-b");
        state
            .orchestration
            .observe_output("term-202-b", b"hello\r\n");
        state.orchestration.remove_aborted("term-202-b");
        assert!(state.orchestration.feed.lag("term-202-b").is_none());
        assert_eq!(state.orchestration.screen_status("term-202-b"), Value::Null);
        let worker_started = state.orchestration.worker.lock().unwrap().is_some();
        assert!(worker_started, "a tracked session starts the worker");

        let (tx, rx) = std::sync::mpsc::channel();
        crate::supervisor::spawn_once("screen-drop-test", "screen drop test", move || {
            drop(state);
            let _ = tx.send(());
        })
        .unwrap();
        assert!(
            rx.recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
                20
            )))
            .is_ok(),
            "dropping the registry did not stop its worker"
        );
    }

    #[test]
    fn orchestrate_rate_governor_caps_agent_spawns_and_releases_on_mark_ended() {
        use crate::workbench::rate_governor::{RateGovernor, RateGovernorConfig};

        // The 429 backoff is a minute, far longer than any pause a loaded
        // runner puts between recording it and the acquire that must still
        // see it. At 50 ms a pause of about 40 ms let the acquire's own 10 ms
        // wait outlast the backoff and succeed (macOS CI, 2026-12-03). Nothing
        // here waits for the backoff to end.
        let gov = RateGovernor::new(RateGovernorConfig {
            default_max_concurrent: 2,
            base_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(120),
            jitter_ratio: 0.1,
            ..Default::default()
        });

        // Shell spawns are ungoverned.
        assert!(
            acquire_agent_launch_permit("shell", &gov, Duration::from_millis(10))
                .unwrap()
                .is_none()
        );

        // Agent spawns respect the cap and release cleanly when mark_ended clears the record.
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let state = TerminalSessions::default();
        tracked_child(&state, &repo, "agent-1");
        tracked_child(&state, &repo, "agent-2");

        let p1 = acquire_agent_launch_permit("codex", &gov, Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let p2 = acquire_agent_launch_permit("codex", &gov, Duration::from_millis(10))
            .unwrap()
            .unwrap();
        {
            let mut inner = state.orchestration.lock();
            inner.sessions.get_mut("agent-1").unwrap().rate_permit = Some(p1);
            inner.sessions.get_mut("agent-2").unwrap().rate_permit = Some(p2);
        }

        // 3rd parallel codex spawn is throttled until one child finishes.
        let throttled =
            acquire_agent_launch_permit("codex", &gov, Duration::from_millis(20)).unwrap_err();
        assert!(throttled.contains("rate governor throttled"), "{throttled}");

        state.orchestration.mark_ended("agent-1", Some(0));
        let p3 = acquire_agent_launch_permit("codex", &gov, Duration::from_millis(50))
            .unwrap()
            .unwrap();
        drop(p3);
        state.orchestration.mark_ended("agent-2", Some(0));
        assert_eq!(gov.snapshot("codex").in_flight, 0);

        // 429 output signal triggers backoff on that provider only.
        let cooldown =
            record_agent_output_rate_limit("codex", "HTTP 429 Too Many Requests", &gov).unwrap();
        assert!(cooldown >= Duration::from_secs(54), "{cooldown:?}");
        assert!(acquire_agent_launch_permit("codex", &gov, Duration::from_millis(10)).is_err());
        assert!(acquire_agent_launch_permit("claude", &gov, Duration::from_millis(10)).is_ok());
    }

    #[test]
    fn security_limits_and_input_validation_enforced() {
        assert!(validate_child_input_bytes("\x03").is_ok());
        assert!(validate_child_input_bytes("line1\nline2").is_ok());
        assert!(validate_child_input_bytes("bad\u{0085}c1").is_err());
        assert!(validate_child_input_bytes("bad\x1b[200~").is_err());
        assert!(validate_child_input_bytes("bad\x1a").is_err());
        assert!(validate_child_input_bytes("bad\x7f").is_err());

        let token_16 = "gpst_0123456789abcdef";
        let scrubbed = scrub_screen_text(&format!("secret={token_16}"));
        assert!(
            !scrubbed.contains(token_16),
            "expected 16-hex gpst_ redacted: {scrubbed}"
        );

        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let root_id = "term-91001-1";
        let root = state.orchestration.register_test_parent(root_id, repo_path);
        let tok_c1 = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                "term-91001-2",
                &tok_c1,
                repo_path,
                repo_path,
                "claude",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: root_id.into(),
                    launcher: "claude".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
        let tok_c2 = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                "term-91001-3",
                &tok_c2,
                repo_path,
                repo_path,
                "agy",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: "term-91001-2".into(),
                    launcher: "agy".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: false,
                    pool_id: None,
                    pool_token_hash: None,
                }),
            )
            .unwrap();
        let depth_err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some("term-91001-3".into()),
                caller_token: Some(tok_c2),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: None,
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap_err();
        assert!(depth_err.contains("nesting depth limit"), "{depth_err}");

        // Global child cap across distinct parents.
        for i in 0..22 {
            let p_id = format!("term-92{i:03}-1");
            let c_id = format!("term-92{i:03}-2");
            let _ = state.orchestration.register_test_parent(&p_id, repo_path);
            let t = mint_session_token().unwrap();
            state
                .orchestration
                .register_session(
                    &c_id,
                    &t,
                    repo_path,
                    repo_path,
                    "shell",
                    24,
                    80,
                    crate::terminal::new_shared_telemetry(),
                    Some(ChildSpawnMeta {
                        parent_session_id: p_id,
                        launcher: "shell".into(),
                        title: None,
                        name: None,
                        labels: BTreeMap::new(),
                        outlive_parent: false,
                        pool_id: None,
                        pool_token_hash: None,
                    }),
                )
                .unwrap();
        }
        let cap_err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo,
                caller_session_id: Some(root_id.into()),
                caller_token: Some(root),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: None,
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap_err();
        assert!(cap_err.contains("global limit"), "{cap_err}");
    }

    #[test]
    fn send_safety_guards_bracketed_paste_and_keys() {
        /// Waits until `cid` has printed nothing for a second, at most 20 s.
        fn wait_for_quiet_child(state: &TerminalSessions, cid: &str) {
            const QUIET_MS: u64 = 1_000;
            let started = clock_ms();
            let quiet = crate::test_support::wait_until(std::time::Duration::from_secs(20), || {
                let tel = state.orchestration.telemetry_for(cid).unwrap();
                let last = tel.0.lock().unwrap().last_output_ms;
                clock_ms().saturating_sub(last.max(started)) >= QUIET_MS
            });
            assert!(quiet, "the child kept printing for 20 s");
        }

        /// Waits until `cid`'s shell is done starting. It is also at its line
        /// for moments between two commands of its start-up files.
        fn wait_for_first_prompt(state: &TerminalSessions, cid: &str) {
            let shown = crate::test_support::wait_until(Duration::from_secs(30), || {
                let _ = settle_screen(state, cid, Duration::ZERO);
                let inner = state.orchestration.lock();
                let startup = inner.sessions[cid].startup.as_ref();
                !startup.is_some_and(Startup::prompt_unreported)
            });
            assert!(shown, "the shell never showed its first prompt");
            wait_for_quiet_child(state, cid);
            wait_for_line(state, cid);
        }

        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-91002-1";
        let token = state.orchestration.register_test_parent(parent, repo_path);

        let mut labels = BTreeMap::new();
        labels.insert("role".into(), "reviewer".into());
        let spawned = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: Some("worker-1".into()),
                labels: Some(labels),
                outlive_parent: Some(false),
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .expect("spawn named child");
        let cid = spawned["child_session_id"].as_str().unwrap().to_string();
        assert_eq!(spawned["name"], "worker-1");

        // Label filtering matches.
        let filtered = execute(
            &state,
            &ui,
            OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                include_repo_shells: None,
                label: Some("role=reviewer".into()),
            },
        )
        .unwrap();
        assert_eq!(filtered["total"], 1);

        // Human typing blocks programmatic send, while interrupt still works.
        state
            .orchestration
            .note_input_with_origin(&cid, b"partial draft", InputOrigin::Human);
        assert!(!state.orchestration.can_deliver_peer_wake(&cid));
        let human_err = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: "worker-1".into(),
                input: "echo hi".into(),
                append_newline: None,
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .unwrap_err();
        assert!(human_err.contains("human_typing_active"), "{human_err}");

        // Clear human draft & test agent_prompt refusal + bracketed paste + key.
        {
            let mut inner = state.orchestration.lock();
            let rec = inner.sessions.get_mut(&cid).unwrap();
            rec.human_dirty_prompt = false;
            rec.last_human_input_ms = None;
            let mut tel = rec.telemetry.0.lock().unwrap();
            tel.agent_prompt = Some(crate::terminal::AgentPrompt {
                kind: "permission_prompt".into(),
                detail: Some("Run rm?".into()),
                since_ms: clock_ms(),
            });
        }
        let prompt_err = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: "worker-1".into(),
                input: "y".into(),
                append_newline: None,
                submit: None,
                key: None,
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .unwrap_err();
        assert!(
            prompt_err.contains("child_needs_human_input"),
            "{prompt_err}"
        );

        // Non-human Orchestrator/PeerWake input MUST NOT clear agent_prompt.
        state
            .orchestration
            .note_input_with_origin(&cid, b"x", InputOrigin::PeerWake);
        assert!(state
            .orchestration
            .telemetry_for(&cid)
            .unwrap()
            .0
            .lock()
            .unwrap()
            .agent_prompt
            .is_some());

        // Wait briefly for initial shell startup, then simulate busy + bracketed paste.
        let _ = wait_child_internal_with_ready(
            &state,
            parent,
            &cid,
            &repo,
            Some(500),
            None,
            Some(false),
            Some(true),
            Some(50),
            None,
            None,
            false,
        );
        if child_shell_is_posix() {
            wait_for_first_prompt(&state, &cid);
        }
        // Hosted sessions feed their output through the host path; the in-process
        // sessions Windows runs feed the same screen through observe_output.
        #[cfg(unix)]
        state
            .orchestration
            .observe_output_from_host(&cid, b"\x1b[?2004h");
        #[cfg(not(unix))]
        state.orchestration.observe_output(&cid, b"\x1b[?2004h");
        let _ = settle_screen(&state, &cid, Duration::from_millis(200));
        {
            let tel = state.orchestration.telemetry_for(&cid).unwrap();
            let mut guard = tel.0.lock().unwrap();
            guard.agent_prompt = None;
            guard.event_seq = guard.event_seq.saturating_add(1);
            guard.last_herdr_event_seq = guard.event_seq;
            guard.herdr_status = Some(crate::alerts::scan::HerdrStatus {
                state: crate::alerts::scan::HerdrState::Working,
                detail: None,
            });
            guard.bracketed_paste_mode = true;
        }
        if child_shell_is_posix() {
            wait_for_line(&state, &cid);
        }
        let busy_err = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: "worker-1".into(),
                input: "echo test".into(),
                append_newline: None,
                submit: None,
                key: None,
                if_idle: Some(true),
                allow_raw_multiline: None,
            },
        )
        .unwrap_err();
        let wanted = if child_shell_is_posix() {
            "child_not_idle"
        } else {
            "shell_unsupported"
        };
        assert!(busy_err.contains(wanted), "{busy_err}");

        // What follows types a line, which only a supported shell takes.
        if child_shell_is_posix() {
            // The child is a real shell. On Windows its console prints its first
            // screen only once its cursor request is answered, which can land
            // between the reset below and the send and make the child read as
            // busy. Let its output settle first.
            wait_for_quiet_child(&state, &cid);
            {
                let tel = state.orchestration.telemetry_for(&cid).unwrap();
                let mut guard = tel.0.lock().unwrap();
                guard.command_running = false;
                guard.event_seq = guard.event_seq.saturating_add(1);
                guard.last_herdr_event_seq = guard.event_seq;
                guard.herdr_status = Some(crate::alerts::scan::HerdrStatus {
                    state: crate::alerts::scan::HerdrState::Idle,
                    detail: None,
                });
                guard.last_output_ms = 0;
            }
            wait_for_line(&state, &cid);
            let paste_res = execute(
                &state,
                &ui,
                OrchestrateCall::Send {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: "worker-1".into(),
                    input: "line a\nline b".into(),
                    append_newline: None,
                    submit: Some(true),
                    key: None,
                    if_idle: Some(true),
                    allow_raw_multiline: None,
                },
            )
            .expect("bracketed paste via alias");
            assert_eq!(paste_res["bracketed_paste"], true);
        }

        // Asking for Enter after Ctrl-C adds none.
        let interrupted = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: "worker-1".into(),
                input: String::new(),
                append_newline: None,
                submit: Some(true),
                key: Some("ctrl+c".into()),
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .expect("key ctrl+c with submit");
        assert_eq!(interrupted["bytes_sent"], 1);

        let key_res = execute(
            &state,
            &ui,
            OrchestrateCall::Send {
                repo_path: repo,
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                child_session_id: "worker-1".into(),
                input: String::new(),
                append_newline: None,
                submit: Some(false),
                key: Some("ctrl+c".into()),
                if_idle: None,
                allow_raw_multiline: None,
            },
        )
        .expect("key ctrl+c via alias");
        assert_eq!(key_res["bytes_sent"], 1);
    }

    #[test]
    fn ready_wait_fanin_read_cancel_pool_adoption_grant_and_parent_exit() {
        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent_a = "term-91003-1";
        let tok_a = state
            .orchestration
            .register_test_parent(parent_a, repo_path);
        let parent_b = "term-91003-2";
        let tok_b = state
            .orchestration
            .register_test_parent(parent_b, repo_path);

        let s1 = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(tok_a.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: Some("c1".into()),
                labels: None,
                outlive_parent: Some(true),
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: Some("workers".into()),
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap();
        let c1 = s1["child_session_id"].as_str().unwrap().to_string();
        let pool_token = s1["pool_token"].as_str().unwrap().to_string();

        let s2 = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(tok_a.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: Some("c2".into()),
                labels: None,
                outlive_parent: Some(false),
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: Some("workers".into()),
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap();
        let c2 = s2["child_session_id"].as_str().unwrap().to_string();

        // Mark both boot_ready + quiesced (no output timestamp with quiesce_ms=0).
        for cid in [&c1, &c2] {
            let tel = state.orchestration.telemetry_for(cid).unwrap();
            tel.0.lock().unwrap().boot_ready = true;
        }
        let fanin = execute(
            &state,
            &ui,
            OrchestrateCall::Wait {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_a.into()),
                caller_token: Some(tok_a),
                external_caller_id: None,
                child_session_id: None,
                child_session_ids: Some(vec!["c1".into(), "c2".into()]),
                mode: Some("ready".into()),
                wait_for_ready: Some(true),
                quiesce_ms: Some(0),
                timeout_ms: Some(2_000),
                pattern: None,
                wait_for_idle: None,
                since_seq: None,
            },
        )
        .expect("fan-in ready wait");
        assert_eq!(fanin["matched"], true);
        assert_eq!(
            fanin["completed_child_session_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // read_cancel aborts Wait cleanly.
        let cancel = crate::engine::process::read_cancel::ReadCancel::new();
        cancel.cancel();
        let _guard = crate::engine::process::read_cancel::enter(Some(&cancel));
        let cancel_err = wait_child_internal_with_ready(
            &state,
            parent_a,
            &c1,
            &repo,
            Some(1_000),
            Some("NEVER_PRESENT"),
            Some(false),
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap_err();
        drop(_guard);
        assert_eq!(
            cancel_err,
            crate::engine::process::read_cancel::CANCELLED_MESSAGE
        );

        // Parent A exits: closer fires ONLY for outlive_parent=false (c2), NOT c1!
        let closed_by_exit: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let closed_capture = closed_by_exit.clone();
        state
            .orchestration
            .set_parent_exit_closer(Arc::new(move |_p, ids| {
                *closed_capture.lock().unwrap() = ids;
            }));
        state.orchestration.mark_ended(parent_a, Some(0));
        assert_eq!(*closed_by_exit.lock().unwrap(), vec![c2.clone()]);

        // Parent B adopts pool and can see c1 & c2.
        let adopted = execute(
            &state,
            &ui,
            OrchestrateCall::AdoptPool {
                repo_path: repo.clone(),
                caller_session_id: Some(parent_b.into()),
                caller_token: Some(tok_b),
                external_caller_id: None,
                pool_id: "workers".into(),
                pool_token,
            },
        )
        .expect("adopt pool");
        assert_eq!(adopted["adopted_count"], 2);

        // Grant a manually opened session to parent_b.
        let tok_manual = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                "term-91003-99",
                &tok_manual,
                repo_path,
                repo_path,
                "agy",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                None,
            )
            .unwrap();
        state
            .orchestration
            .grant_session_to_parent("term-91003-99", parent_b, &repo, Some("manual-agy"))
            .expect("grant manual session");
        assert_eq!(
            state
                .orchestration
                .lock()
                .sessions
                .get("term-91003-99")
                .unwrap()
                .parent_session_id
                .as_deref(),
            Some(parent_b)
        );

        // resume_conversation_id generates resume flags cleanly.
        let mut r_opts = opts(None, None, None);
        r_opts.resume_conversation_id = Some("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into());
        let args = child_args("claude", r_opts, repo_path).unwrap();
        assert_eq!(
            flag_values(&args, "--resume"),
            vec!["0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b"]
        );
    }

    /// An MCP caller with no session token has no sandbox of its own, so it
    /// inherits the posture the host is configured for. Before, it counted as
    /// `Native` whatever the policy said, which let it skip
    /// `authorize_host_mutation` and adopt a pool at any posture.
    #[test]
    fn an_external_caller_takes_the_effective_posture_not_native() {
        use crate::isolation::policy::IsolationPosture::{Contained, Container, Native};
        let external = CallerIdentity::External("mcp-4242".to_owned());
        for effective in [Native, Contained, Container] {
            assert_eq!(external.isolation_posture(effective), effective);
        }
        assert!(
            authorize_host_mutation(external.isolation_posture(Contained), "create_worktree")
                .is_err()
        );
        assert!(
            authorize_host_mutation(external.isolation_posture(Native), "create_worktree").is_ok()
        );
        let session = CallerIdentity::Session {
            id: "term-1-1".to_owned(),
            posture: Contained,
        };
        assert_eq!(session.isolation_posture(Native), Contained);
    }

    #[test]
    fn session_token_tracks_isolation_posture_and_enforces_monotonic_containment() {
        use crate::isolation::policy::IsolationPosture;

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let state = TerminalSessions::default();

        let token = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                "term-100-1",
                &token,
                &repo,
                &repo,
                "claude",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                None,
            )
            .unwrap();
        state
            .orchestration
            .set_session_isolation_posture("term-100-1", IsolationPosture::Contained);

        assert_eq!(
            state.orchestration.session_isolation_posture("term-100-1"),
            Some(IsolationPosture::Contained)
        );
        let caller = authorize_caller(
            &state.orchestration,
            Some("term-100-1"),
            Some(&token),
            None,
            &repo_str,
        )
        .unwrap();
        assert_eq!(
            caller.isolation_posture(IsolationPosture::Native),
            IsolationPosture::Contained
        );

        // Monotonic containment: Contained cannot spawn Native; Container cannot spawn Contained/Native.
        assert!(
            enforce_child_spawn_posture(IsolationPosture::Contained, IsolationPosture::Native)
                .is_err()
        );
        assert!(enforce_child_spawn_posture(
            IsolationPosture::Contained,
            IsolationPosture::Contained
        )
        .is_ok());
        assert!(enforce_child_spawn_posture(
            IsolationPosture::Contained,
            IsolationPosture::Container
        )
        .is_ok());
        assert!(enforce_child_spawn_posture(
            IsolationPosture::Container,
            IsolationPosture::Contained
        )
        .is_err());
        assert!(enforce_child_spawn_posture(
            IsolationPosture::Container,
            IsolationPosture::Container
        )
        .is_ok());

        // Contained / Container sessions cannot run unsandboxed host-mutating ops.
        assert!(
            authorize_host_mutation(IsolationPosture::Native, "spawn_unsandboxed_child").is_ok()
        );
        assert!(
            authorize_host_mutation(IsolationPosture::Contained, "spawn_unsandboxed_child")
                .is_err()
        );
        assert!(
            authorize_host_mutation(IsolationPosture::Container, "spawn_unsandboxed_child")
                .is_err()
        );

        // Hosted adoption preserves isolation_posture. Only the Unix terminal
        // host adopts sessions.
        #[cfg(unix)]
        {
            let adopted_tok = mint_session_token().unwrap();
            let adopted_hash = token_hash_hex(&adopted_tok).unwrap();
            state
                .orchestration
                .adopt_hosted_sessions(&[crate::terminal::HostedSessionMeta {
                    session_id: "term-100-2".into(),
                    repo: repo_str.clone(),
                    cwd: repo_str,
                    rows: 24,
                    cols: 80,
                    launcher: "codex".into(),
                    token_hash_hex: Some(adopted_hash),
                    parent_session_id: None,
                    child_launcher: None,
                    child_title: None,
                    agent_meta: None,
                    isolation_posture: IsolationPosture::Container,
                    telemetry: crate::terminal::SessionTelemetry::default(),
                }]);
            assert_eq!(
                state.orchestration.session_isolation_posture("term-100-2"),
                Some(IsolationPosture::Container)
            );
        }
    }

    #[test]
    fn contained_caller_is_refused_before_a_lane_worktree_is_created() {
        use crate::isolation::policy::IsolationPosture;

        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-91100-1";
        let token = state.orchestration.register_test_parent(parent, repo_path);
        state
            .orchestration
            .set_session_isolation_posture(parent, IsolationPosture::Contained);
        let branch = "agent/contained-refused";
        let wt_path = crate::engine::worktree::resolve_worktree_path_for_branch_with_layout(
            &repo,
            branch,
            crate::engine::worktree::WorktreeLayout::Lane,
        )
        .map_err(|e| e.into_message())
        .unwrap();

        let err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: None,
                title: None,
                split: None,
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: Some(true),
                worktree_branch: Some(branch.into()),
                pool_id: None,
                claimed_files: None,
                // A declared scope gets the spawn past the launch gate, which
                // refuses an unscoped isolated launch, so the isolation check
                // under test is the one that answers.
                claimed_symbols: Some(vec!["contained_lane".into()]),
                force: None,
            },
        )
        .unwrap_err();
        assert!(err.contains("isolation violation"), "{err}");
        assert!(
            !wt_path.exists(),
            "a refused spawn must not create {}",
            wt_path.display()
        );
    }

    /// Whatever is wrong with the settings file is found before anything is made
    /// for the child.
    #[test]
    fn a_refused_settings_file_leaves_no_lane_worktree_branch_or_pool() {
        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let large = format!(r#"{{"model":"{}"}}"#, "a".repeat(64 * 1024));
        for (file, text) in [
            ("ok.json", "{}"),
            ("key.json", r#"{"env":{"A":"b"}}"#),
            ("allow.json", r#"{"permissions":{"allow":["Bash(ls *)"]}}"#),
            ("type.json", r#"{"verbose":"yes"}"#),
            ("twice.json", r#"{"model":"opus","model":"sonnet"}"#),
            ("rule.json", r#"{"permissions":{"deny":["Read(./a"]}}"#),
            ("large.json", large.as_str()),
            ("hooks.json", r#"{"disableAllHooks":true}"#),
        ] {
            std::fs::write(repo_path.join(file), text).unwrap();
        }
        // In a commit, so that a lane made from it has the files as well.
        crate::test_support::git_in(repo_path, &["add", "."]);
        crate::test_support::git_in(repo_path, &["commit", "-q", "-m", "settings"]);

        let made = || {
            let git = |args: &[&str]| crate::test_support::git_stdout(repo_path, args);
            (
                git(&["worktree", "list", "--porcelain"]),
                git(&["for-each-ref", "refs/heads"]),
            )
        };
        let before = made();
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-91102-1";
        let token = state.orchestration.register_test_parent(parent, repo_path);
        for (launcher, file) in [
            ("claude", "key.json"),
            ("claude", "allow.json"),
            ("claude", "type.json"),
            ("claude", "twice.json"),
            ("claude", "rule.json"),
            ("claude", "large.json"),
            ("claude", "missing.json"),
            ("agy", "ok.json"),
            ("codex", "ok.json"),
        ] {
            for branch in [Some("agent/refused-settings"), None] {
                let err = execute(
                    &state,
                    &ui,
                    OrchestrateCall::Spawn {
                        repo_path: repo.clone(),
                        caller_session_id: Some(parent.into()),
                        caller_token: Some(token.clone()),
                        external_caller_id: None,
                        launcher: Some(launcher.into()),
                        cwd: None,
                        command: None,
                        prompt: Some("review the change".into()),
                        title: None,
                        split: Some(false),
                        rows: None,
                        cols: None,
                        agent: Some(opts(None, None, Some(file))),
                        name: None,
                        labels: None,
                        outlive_parent: None,
                        isolate_worktree: Some(true),
                        worktree_branch: branch.map(str::to_owned),
                        pool_id: Some("workers".into()),
                        claimed_files: None,
                        claimed_symbols: Some(vec!["settings_lane".into()]),
                        force: Some(true),
                    },
                )
                .unwrap_err();
                assert!(err.contains("settings"), "{launcher} {file}: {err}");
                assert_eq!(made(), before, "{launcher} {file}");
                assert!(
                    state.orchestration.lock().pool_hashes.is_empty(),
                    "{launcher} {file}"
                );
            }
        }
    }

    #[test]
    fn contained_caller_cannot_adopt_a_less_contained_pool_child() {
        use crate::isolation::policy::IsolationPosture;

        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let owner = "term-91101-1";
        let _ = state.orchestration.register_test_parent(owner, repo_path);
        let pool_token = mint_session_token().unwrap();
        let pool_hash = hash_token(&pool_token).unwrap();
        let child_token = mint_session_token().unwrap();
        state
            .orchestration
            .register_session(
                "term-91101-2",
                &child_token,
                repo_path,
                repo_path,
                "shell",
                24,
                80,
                crate::terminal::new_shared_telemetry(),
                Some(ChildSpawnMeta {
                    parent_session_id: owner.into(),
                    launcher: "shell".into(),
                    title: None,
                    name: None,
                    labels: BTreeMap::new(),
                    outlive_parent: true,
                    pool_id: Some("workers".into()),
                    pool_token_hash: Some(pool_hash),
                }),
            )
            .unwrap();
        let adopter = "term-91101-3";
        let adopter_token = state.orchestration.register_test_parent(adopter, repo_path);
        state
            .orchestration
            .set_session_isolation_posture(adopter, IsolationPosture::Contained);

        let err = execute(
            &state,
            &ui,
            OrchestrateCall::AdoptPool {
                repo_path: repo.clone(),
                caller_session_id: Some(adopter.into()),
                caller_token: Some(adopter_token),
                external_caller_id: None,
                pool_id: "workers".into(),
                pool_token,
            },
        )
        .unwrap_err();
        assert!(err.contains("monotonic isolation violation"), "{err}");
        assert_eq!(
            state
                .orchestration
                .lock()
                .sessions
                .get("term-91101-2")
                .unwrap()
                .parent_session_id
                .as_deref(),
            Some(owner)
        );
    }

    #[test]
    fn corrupt_isolation_policy_and_codex_default_mode_do_not_degrade_or_duplicate_sandbox() {
        use crate::isolation::policy::{IsolationPolicy, IsolationPosture};

        // B3: corrupt isolation-policy.json MUST fail closed rather than defaulting to Native.
        let cfg_dir = tempfile::tempdir().unwrap();
        std::fs::write(cfg_dir.path().join("isolation-policy.json"), "{not-json").unwrap();
        assert!(
            crate::isolation::effective::effective_isolation_policy_from_dir(Some(cfg_dir.path()))
                .is_err()
        );

        // #29: Codex child spawn with `mode: None` defaults to `"ask"` (`--sandbox read-only`)
        // and MUST NOT receive a duplicate `--sandbox workspace-write`.
        let repo_dir = tempfile::tempdir().unwrap();
        let initial = build_agent_child_args(
            "codex",
            Some("check status"),
            &AgentLaunchOptions::default(),
            Vec::new(),
            None,
            repo_dir.path(),
            &crate::workbench::claude_hook::HookInjection::NotApplicable,
        )
        .unwrap();
        let contained = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        let (final_args, _) = crate::workbench::terminal_command::apply_isolation_posture(
            Some("codex"),
            Some("ask"),
            repo_dir.path(),
            &contained,
            initial,
        )
        .unwrap();
        let final_args = final_args.unwrap();
        let sandbox_flags = final_args
            .iter()
            .filter(|a| a.as_str() == "--sandbox")
            .count();
        assert_eq!(
            sandbox_flags, 1,
            "codex must not receive duplicate --sandbox flags: {final_args:?}"
        );
    }

    #[test]
    fn orchestrate_spawn_infers_prompt_scope_blocks_unscoped_isolated_and_allows_force() {
        let (_trusted, repo) = init_trusted_repo();
        let repo_path = Path::new(&repo);
        std::fs::create_dir_all(repo_path.join("src")).unwrap();
        std::fs::write(repo_path.join("src/conflict.rs"), "pub fn clash() {}\n").unwrap();
        crate::test_support::git_in(repo_path, &["add", "src/conflict.rs"]);
        crate::test_support::git_in(repo_path, &["commit", "-q", "-m", "add conflict.rs"]);

        // Active sibling lane claims src/conflict.rs.
        crate::engine::agent_bus::register_or_update_lane(
            &repo,
            "agent-holder",
            "feat/holder",
            None,
            &[],
            &["src/conflict.rs".to_string()],
            &[],
        )
        .unwrap();

        let state = TerminalSessions::default();
        let ui = TestUiSink::default();
        let parent = "term-91201-1";
        let token = state.orchestration.register_test_parent(parent, repo_path);

        // 1. Prompt naming `src/conflict.rs` (without claimed_files) is blocked via scope inference.
        let inferred_err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: Some("Refactor `src/conflict.rs` to simplify error handling".into()),
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: Some(true),
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap_err();
        assert!(
            inferred_err.contains("src/conflict.rs"),
            "inferred prompt overlap must name src/conflict.rs: {inferred_err}"
        );

        // 2. Unscoped isolated spawn with no file/symbol mentions is strictly blocked while sibling holds claims.
        let unscoped_err = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: None,
                prompt: Some("Investigate performance".into()),
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: Some(true),
                worktree_branch: None,
                pool_id: None,
                claimed_files: None,
                claimed_symbols: None,
                force: None,
            },
        )
        .unwrap_err();
        assert!(
            unscoped_err.contains("unscoped isolated launch")
                && unscoped_err.contains("agent-holder"),
            "unscoped isolated spawn must name strict block and holding lane: {unscoped_err}"
        );

        // 3. Explicit force: Some(true) bypasses preflight.
        let forced = execute(
            &state,
            &ui,
            OrchestrateCall::Spawn {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token),
                external_caller_id: None,
                launcher: Some("shell".into()),
                cwd: None,
                command: Some("true".into()),
                prompt: None,
                title: None,
                split: Some(false),
                rows: None,
                cols: None,
                agent: None,
                name: None,
                labels: None,
                outlive_parent: None,
                isolate_worktree: None,
                worktree_branch: None,
                pool_id: None,
                claimed_files: Some(vec!["src/conflict.rs".into()]),
                claimed_symbols: None,
                force: Some(true),
            },
        )
        .expect("force=true must bypass preflight");
        assert_eq!(forced["ok"], true);
    }
}
