// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bidirectional Agent-to-Agent (A2A) MCP handlers (`waylode_agent_*`) and
//! unattended `waylode_kickoff_agent` `spawn` bridge.
//!
//! Coordinates Claude Code (`claude` hosted tab or external CLI), Antigravity
//! (`agy` hosted tab, external CLI, or Antigravity IDE), and Manvi Managed runs
//! across worktrees via:
//! - `<git-common-dir>/gitpulse/lanes/{peers.json, messages.json}` (under `.bus.lock`),
//! - `<config>/agent-mailbox/<provider_session_uuid>/` (under `0600` `flock`),
//! - `desktop::instance::Request::AgentDeliver` (when a live Waylode GUI
//!   owner is running on macOS, Linux, or Windows; falls back to
//!   `agent-mailbox` when no desktop owner is reachable).

use crate::agent_mailbox::{EnvelopeProvenance, Mailbox, MailboxError, PeerDeposit};
use crate::engine::agent_bus::identity::{
    answers_to_callsign, answers_to_name, provider_session_key,
};
use crate::engine::agent_bus::split_groups::{self, SplitLookup};
use crate::engine::agent_bus::{
    self, AgentBusMessage, ClaimConflict, PeerCapabilities, PeerDeliveryReceipt, PeerPresence,
    PeerRecord, PeerResolutionError, PeerRichUpsert, PeerUpsert, PeerWriter, ReconciledPeer,
    SelectorClass,
};
use crate::insights::change_brief::ChangeBrief;
use crate::ipc_error::CommandError;
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Environment variable overriding `waylode-mcp`'s per-request call budget.
pub const CALL_BUDGET_ENV: &str = "WAYLODE_MCP_CALL_TIMEOUT_MS";
/// Legacy environment variable for [`CALL_BUDGET_ENV`].
pub const LEGACY_CALL_BUDGET_ENV: &str = "GITPULSE_MCP_CALL_TIMEOUT_MS";
/// Default MCP per-call watchdog budget (`60s`).
pub const DEFAULT_CALL_BUDGET_MS: u64 = 60_000;
/// Hard ceiling on `WAYLODE_MCP_CALL_TIMEOUT_MS` (`10m`).
pub const MAX_CALL_BUDGET_MS: u64 = 10 * 60 * 1_000;
/// Maximum concurrent `waylode_agent_wait` calls per MCP server process so
/// parked waiters can never starve `MAX_IN_FLIGHT` (`32`).
pub const MAX_WAIT_CALLS: usize = 8;
/// Hard ceiling on a single `waylode_agent_wait` call (`45s`), strictly inside
/// the `60s` default MCP call budget.
pub const MAX_WAIT_TIMEOUT_MS: u64 = 45_000;

static ACTIVE_WAIT_CALLS: AtomicUsize = AtomicUsize::new(0);
static RPC_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn in_process_bus_waker() -> &'static (Mutex<u64>, Condvar) {
    static WAKER: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
    WAKER.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

pub(crate) fn notify_in_process_waiters() {
    let (lock, cvar) = in_process_bus_waker();
    if let Ok(mut gen) = lock.lock() {
        *gen = gen.wrapping_add(1);
        cvar.notify_all();
    }
}

struct CallerIdentity {
    env_session_id: Option<String>,
    env_terminal_id: Option<String>,
    anc_pid: Option<u32>,
    anc_start_ns: Option<u64>,
    anc_provider: Option<&'static str>,
}

/// The registry provider a process-scan agent kind registers under.
fn provider_for_agent_kind(kind: crate::sysload::procscan::AgentKind) -> &'static str {
    use crate::sysload::procscan::AgentKind;
    match kind {
        AgentKind::Claude => "claude",
        AgentKind::Antigravity => "agy",
        AgentKind::Codex => "codex",
        AgentKind::Cursor => "cursor",
        AgentKind::Grok => "grok",
        AgentKind::DevCouncil => "devcouncil",
        AgentKind::Manvi => "manvi",
    }
}

#[cfg(test)]
thread_local! {
    static TEST_ANCESTOR: std::cell::Cell<Option<Option<u32>>> =
        const { std::cell::Cell::new(None) };
    static TEST_ANCESTOR_KIND: std::cell::Cell<&'static str> =
        const { std::cell::Cell::new("claude") };
}

/// Makes the calling thread's handlers see `pid` as their agent ancestor process, until dropped.
/// The caller's environment cannot do this. Unbound, the real processes above the test are read,
/// and there is an agent among them when an agent runs the tests.
#[cfg(test)]
pub(crate) struct TestAncestor(Option<Option<u32>>);

#[cfg(test)]
impl TestAncestor {
    pub(crate) fn bind(pid: u32) -> Self {
        Self(TEST_ANCESTOR.with(|cell| cell.replace(Some(Some(pid)))))
    }

    /// No agent process above the caller, whoever runs the test.
    pub(crate) fn none() -> Self {
        Self(TEST_ANCESTOR.with(|cell| cell.replace(Some(None))))
    }
}

#[cfg(test)]
impl Drop for TestAncestor {
    fn drop(&mut self) {
        TEST_ANCESTOR.with(|cell| cell.set(self.0));
    }
}

/// A live process that is not the test's own, for a peer record another agent's process owns.
///
/// One process, not a shell around one, so `Drop`'s kill ends what the pid names: `sleep` on
/// Unix, and on Windows the system's own `PING.EXE` (`-n 301` waits about 300 s), named by its
/// path under `%SystemRoot%\System32` so a `ping` earlier on `PATH` (Git for Windows ships a
/// Unix one, where `-n` means numeric output) cannot stand in for it.
#[cfg(test)]
pub(crate) struct StandInProcess(std::process::Child);

#[cfg(test)]
impl StandInProcess {
    pub(crate) fn spawn() -> Self {
        use crate::procguard::LockedSpawn;
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sleep");
            command.arg("300");
            command
        };
        #[cfg(windows)]
        let mut command = {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot names the Windows directory");
            let ping = std::path::Path::new(&system_root)
                .join("System32")
                .join("PING.EXE");
            let mut command = std::process::Command::new(ping);
            command.args(["-n", "301", "127.0.0.1"]);
            command
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        Self(command.spawn_locked().expect("spawn a stand-in process"))
    }

    pub(crate) fn pid(&self) -> u32 {
        self.0.id()
    }
}

#[cfg(test)]
impl Drop for StandInProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn resolve_caller_identity() -> CallerIdentity {
    let (env_session_id, env_terminal_id) = super::read_caller_env(|| {
        let env_terminal_id =
            crate::env_compat::var_compat("WAYLODE_TERMINAL_SESSION", "GITPULSE_TERMINAL_SESSION")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        // Waylode's own panes put the pane id here, which is no provider session.
        let env_session_id =
            crate::env_compat::var_compat("WAYLODE_SESSION_ID", "GITPULSE_SESSION_ID")
                .and_then(|s| provider_session_key(&s, env_terminal_id.as_deref()));
        (env_session_id, env_terminal_id)
    });
    #[cfg(test)]
    if let Some(anc_pid) = TEST_ANCESTOR.with(std::cell::Cell::get) {
        return CallerIdentity {
            env_session_id,
            env_terminal_id,
            anc_pid,
            anc_start_ns: None,
            anc_provider: anc_pid.map(|_| TEST_ANCESTOR_KIND.with(std::cell::Cell::get)),
        };
    }
    let (anc_pid, anc_start_ns, anc_provider) =
        match crate::sysload::procscan::ancestor_agent_process_identity() {
            Some((pid, start_ns, kind)) => {
                (Some(pid), start_ns, Some(provider_for_agent_kind(kind)))
            }
            None => (None, None, None),
        };
    CallerIdentity {
        env_session_id,
        env_terminal_id,
        anc_pid,
        anc_start_ns,
        anc_provider,
    }
}

/// The caller's own terminal pane: its `WAYLODE_TERMINAL_SESSION` when that is a plain id, else
/// the pane recorded by the live peer its ancestor agent process registered as. A claim, like the
/// rest of the caller's environment: it scopes what the caller is shown, never what it may do.
fn caller_terminal_session(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
) -> Option<String> {
    if let Some(tid) = caller
        .env_terminal_id
        .as_deref()
        .filter(|t| split_groups::is_plain_id(t))
    {
        return Some(tid.to_string());
    }
    reconciled
        .iter()
        .find(|p| p.liveness == "live" && caller_is_peer_process(caller, p))
        .and_then(ReconciledPeer::terminal)
        .map(str::to_owned)
        .filter(|t| split_groups::is_plain_id(t))
}

/// Where the caller's pane stands, and the pane itself.
fn caller_split(
    repo_path: &str,
    reconciled: &[agent_bus::ReconciledPeer],
) -> (Option<String>, SplitLookup) {
    let caller = resolve_caller_identity();
    match caller_terminal_session(&caller, reconciled) {
        Some(tid) => {
            let lookup = split_groups::lookup(repo_path, &tid);
            (Some(tid), lookup)
        }
        None => (
            None,
            SplitLookup::Unknown(
                "this caller is not running in a Waylode terminal pane (no WAYLODE_TERMINAL_SESSION, and no live peer of its agent process names one)".to_string(),
            ),
        ),
    }
}

/// Whether the caller's own agent ancestor process is the one process that is `peer`'s
/// ([`ReconciledPeer::process`]): the same pid and, where both sides recorded one, the same start
/// stamp (a reused pid has another).
fn caller_is_peer_process(caller: &CallerIdentity, peer: &agent_bus::ReconciledPeer) -> bool {
    peer.process().is_some_and(|(pid, start)| {
        caller.anc_pid == Some(pid)
            && match (start, caller.anc_start_ns) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    })
}

/// [`caller_is_peer_process`] for a peer that is there ([`ReconciledPeer::is_running`]).
fn caller_is_running_peer(caller: &CallerIdentity, peer: &agent_bus::ReconciledPeer) -> bool {
    peer.is_running() && caller_is_peer_process(caller, peer)
}

/// The provider session the caller provably holds, or `None`.
///
/// The only evidence is the caller's own agent ancestor process, found by walking the process
/// table and matched against the pid (and start stamp) a live peer is registered under. The
/// caller's environment (`WAYLODE_SESSION_ID`, `WAYLODE_TERMINAL_SESSION`) is a claim, not
/// evidence: every live peer's session and terminal ids are listed to any caller by
/// `waylode_agent_peers`, and a process writes its own environment, so a plain shell could
/// present any of them. A session token is not consulted here either: it is verified inside the
/// desktop app, which this resolution does not reach.
fn proven_caller_session(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
) -> Option<String> {
    reconciled
        .iter()
        .filter(|p| {
            p.liveness == "live"
                && p.record.provider_session_id.is_some()
                && caller_is_peer_process(caller, p)
        })
        // A record whose process is seen to run another session is the last to speak for it.
        .min_by_key(|p| p.is_leftover())
        .and_then(|p| p.record.provider_session_id.clone())
}

/// Every session a Claude Code caller's process is registered under. Claude Code runs one session
/// at a time and `/clear` starts another in the same process, so all of them are that one agent's,
/// those that a hook has recorded as ended included.
/// Empty for the other hosts: a process of theirs holds several sessions at once.
fn own_claude_sessions(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
) -> Vec<String> {
    if caller.anc_provider != Some("claude") {
        return Vec::new();
    }
    reconciled
        .iter()
        .filter(|p| p.record.provider == "claude" && caller_is_running_peer(caller, p))
        .filter_map(|p| p.record.provider_session_id.clone())
        .collect()
}

/// Every session the caller provably holds: [`own_claude_sessions`], or for another host the one
/// [`proven_caller_session`] finds.
fn caller_sessions(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
) -> Vec<String> {
    let own = own_claude_sessions(caller, reconciled);
    if own.is_empty() {
        proven_caller_session(caller, reconciled)
            .into_iter()
            .collect()
    } else {
        own
    }
}

/// Refuses session `sid` to a caller that does not hold it while another Claude Code process, in
/// any repository, runs it. A mailbox goes by the session alone, so registering it would open that
/// session's mail, and this repository's peers do not name one that runs elsewhere. A scan that
/// could not look has not shown that nobody runs it, so a registration that has to do with Claude
/// Code (its provider, its caller, or a session with a saved conversation) waits for one that can.
fn refuse_session_of_another_process(
    caller: &CallerIdentity,
    observation: &crate::insights::live_sessions::Observation,
    provider: &str,
    sid: &str,
) -> Result<(), String> {
    if let Some(pid) = session_runs_elsewhere(caller, observation, sid) {
        return Err(format!(
            "session_in_use: session '{sid}' runs in process {pid}, which is not the caller's; register with your own provider_session_id"
        ));
    }
    let unseen = unreadable_claude_scan(observation).filter(|_| {
        provider == "claude"
            || caller.anc_provider == Some("claude")
            || crate::workbench::conversation::has_saved_transcript("claude", sid)
    });
    match unseen {
        Some(kind) => Err(format!(
            "session_unverified: the running Claude Code sessions could not be read ({}), so whether another process runs session '{sid}' is unknown; try again, or register with a peer_id and no provider_session_id",
            kind.error
        )),
        None => Ok(()),
    }
}

/// The scan for Claude Code when it could not look: a session it does not show may still run.
fn unreadable_claude_scan(
    observation: &crate::insights::live_sessions::Observation,
) -> Option<&crate::insights::live_sessions::KindObservation> {
    observation
        .iter()
        .find(|kind| kind.kind == "claude" && !kind.ok)
}

/// The process other than the caller's that `observation` shows running Claude Code session `sid`.
/// Only Claude Code names a session's process itself; the other kinds are matched by guess.
fn session_runs_elsewhere(
    caller: &CallerIdentity,
    observation: &crate::insights::live_sessions::Observation,
    sid: &str,
) -> Option<u32> {
    let mut running = observation
        .iter()
        .filter(|kind| kind.kind == "claude")
        .flat_map(|kind| &kind.live)
        .filter(|sess| {
            sess.session_id
                .as_deref()
                .is_some_and(|runs| runs.eq_ignore_ascii_case(sid))
        })
        .map(|sess| sess.pid)
        .peekable();
    let first = *running.peek()?;
    (!running.any(|pid| caller.anc_pid == Some(pid))).then_some(first)
}

fn parse_capabilities_tags(
    tags: Option<&[String]>,
    auto_wake: Option<bool>,
) -> Option<PeerCapabilities> {
    if tags.is_none() && auto_wake.is_none() {
        return None;
    }
    let mut caps = PeerCapabilities {
        supports_idle_wake: auto_wake.unwrap_or(false),
        ..Default::default()
    };
    if let Some(list) = tags {
        for raw in list {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed {
                "idle_wake" | "supports_idle_wake" => caps.supports_idle_wake = true,
                "ungated" => caps.ungated = true,
                _ => {
                    if let Some(lbl) = trimmed.strip_prefix("gating:") {
                        let clean = lbl.trim();
                        if !clean.is_empty() {
                            caps.gating_label = Some(clean.to_string());
                        }
                    } else if let Some(lbl) = trimmed.strip_prefix("idle_wake_label:") {
                        let clean = lbl.trim();
                        if !clean.is_empty() {
                            caps.idle_wake_label = Some(clean.to_string());
                        }
                    } else if let Some(num) = trimmed.strip_prefix("max_continuations:") {
                        if let Ok(parsed) = num.trim().parse::<u32>() {
                            caps.max_continuations = Some(parsed);
                        }
                    }
                }
            }
        }
    }
    Some(caps)
}

/// Effective per-call budget in milliseconds from `WAYLODE_MCP_CALL_TIMEOUT_MS`
/// (falling back to `GITPULSE_MCP_CALL_TIMEOUT_MS`).
pub fn effective_call_budget_ms() -> u64 {
    crate::env_compat::var_compat(CALL_BUDGET_ENV, LEGACY_CALL_BUDGET_ENV)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map_or(DEFAULT_CALL_BUDGET_MS, |ms| ms.min(MAX_CALL_BUDGET_MS))
}

/// Clamps requested `timeout_ms` to `min(requested_ms, 45_000, call_budget.saturating_sub(5_000))`.
pub fn clamp_wait_timeout_ms(requested_ms: Option<u64>, call_budget_ms: u64) -> u64 {
    let requested = requested_ms.unwrap_or(15_000);
    requested
        .min(MAX_WAIT_TIMEOUT_MS)
        .min(call_budget_ms.saturating_sub(5_000))
}

pub(crate) struct WaitCallSlot<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> WaitCallSlot<'a> {
    pub(crate) fn acquire(counter: &'a AtomicUsize) -> Result<Self, String> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= MAX_WAIT_CALLS {
                return Err(format!(
                    "wait_slots_saturated: at most {MAX_WAIT_CALLS} concurrent waylode_agent_wait calls are allowed per server"
                ));
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Ok(Self { counter }),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for WaitCallSlot<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

fn next_rpc_id(prefix: &str) -> String {
    let seq = RPC_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    format!("{prefix}-{}-{ms}-{seq}", std::process::id())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn reach_desktop_agent_deliver(
    repo_root: &str,
    peer_id: &str,
    msg_id: &str,
    spawn: Option<String>,
    provider: Option<String>,
    branch: Option<String>,
    prompt: Option<String>,
    task_id: Option<String>,
) -> Option<Result<Value, String>> {
    reach_desktop_agent_deliver_as(
        repo_root,
        peer_id,
        msg_id,
        spawn,
        provider,
        branch,
        prompt,
        task_id,
        &DeliverCaller::default(),
    )
}

/// Who a request to the app comes from: a terminal session with its token (a
/// teardown gives the session in `branch`), or the Mavi thread its agent says it
/// is.
#[derive(Clone, Default)]
pub(crate) struct DeliverCaller {
    pub(crate) session_id: Option<String>,
    pub(crate) token: Option<String>,
    pub(crate) thread: Option<String>,
}

impl DeliverCaller {
    fn is_known(&self) -> bool {
        self.session_id.is_some() || self.token.is_some() || self.thread.is_some()
    }
}

/// [`reach_desktop_agent_deliver`] naming its caller, which only a teardown
/// ([`reach_desktop_teardown`]) and a kickoff do.
#[allow(clippy::too_many_arguments)]
fn reach_desktop_agent_deliver_as(
    repo_root: &str,
    peer_id: &str,
    msg_id: &str,
    spawn: Option<String>,
    provider: Option<String>,
    branch: Option<String>,
    prompt: Option<String>,
    task_id: Option<String>,
    caller: &DeliverCaller,
) -> Option<Result<Value, String>> {
    let profile = crate::browser::profile_dir()?;
    let owner = crate::desktop::instance::reach_owner(&profile, Duration::from_millis(800))?;
    let req = crate::desktop::instance::Request::AgentDeliver {
        id: next_rpc_id("agtdlv"),
        // The desktop shows it and hands it to the page, where the `\\?\`
        // identity spelling Windows admission uses names no open repository.
        repo: crate::engine::process::plain_path_text(repo_root),
        peer_id: peer_id.to_string(),
        msg_id: msg_id.to_string(),
        spawn,
        provider,
        branch,
        prompt,
        task_id,
        caller_token: caller.token.clone(),
        caller_session_id: caller.session_id.clone(),
        caller_thread: caller.thread.clone(),
    };
    Some(owner.agent_deliver(&req, Duration::from_millis(3_200)))
}

/// Outcome of attempting live desktop wake delivery with explicit mailbox fallback.
#[cfg(any(feature = "research-watchdog", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentDeliverFallbackOutcome {
    pub(crate) channel: &'static str,
    pub(crate) delivery_outcome: String,
    pub(crate) desktop_attempted: bool,
    pub(crate) mailbox_deposited: bool,
}

/// Attempts live desktop wake via [`reach_desktop_agent_deliver`] on Unix hosts,
/// falling back explicitly to atomic [`Mailbox::deposit_peer_or_overflow`] when
/// running on non-Unix hosts or when no desktop instance is reachable.
#[cfg(any(feature = "research-watchdog", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn deliver_agent_or_mailbox_fallback(
    repo_root: &str,
    peer_id: &str,
    msg_id: &str,
    session_id: Option<&str>,
    body: &str,
    provenance: EnvelopeProvenance,
    mailbox_override: Option<&Path>,
) -> AgentDeliverFallbackOutcome {
    let mailbox_deposited = match session_id.filter(|s| !s.trim().is_empty()) {
        Some(sid) => {
            let mb_res = match mailbox_override {
                Some(root) => Ok(Mailbox::new(root.to_path_buf())),
                None => Mailbox::at_default(),
            };
            mb_res
                .and_then(|mb| {
                    mb.deposit_peer_or_overflow(sid, msg_id, body, provenance, SystemTime::now())
                })
                .is_ok()
        }
        None => false,
    };

    let desktop_attempted = cfg!(unix);
    if let Some(Ok(reply)) =
        reach_desktop_agent_deliver(repo_root, peer_id, msg_id, None, None, None, None, None)
    {
        let outcome = reply["delivery_outcome"]
            .as_str()
            .unwrap_or("queued_for_hook_boundary")
            .to_string();
        let channel = match reply["channel"].as_str() {
            Some("managed") => "managed",
            Some("banner") => "banner",
            Some("mailbox") => "mailbox",
            _ => "desktop_socket",
        };
        return AgentDeliverFallbackOutcome {
            channel,
            delivery_outcome: outcome,
            desktop_attempted,
            mailbox_deposited,
        };
    }

    AgentDeliverFallbackOutcome {
        channel: if mailbox_deposited {
            "mailbox_fallback"
        } else {
            "bus_only"
        },
        delivery_outcome: if mailbox_deposited {
            "queued_for_hook_boundary".to_string()
        } else {
            "bus_only".to_string()
        },
        desktop_attempted,
        mailbox_deposited,
    }
}

/// Whether an app's refusal is only that it is too old to know who may ask: its
/// frame names every field, and it does not have the caller's.
fn predates_kickoff_callers(refusal: &str) -> bool {
    refusal.contains("malformed request") && refusal.contains("unknown field `caller_")
}

/// Who asks for a kickoff. A session and its token given in the call are checked
/// as the terminal tools check them; what the environment holds, or lacks, never
/// stops a kickoff, which needs neither.
pub(super) fn kickoff_caller(
    repo_path: &str,
    caller_session_id: Option<String>,
    caller_token: Option<String>,
) -> Result<DeliverCaller, String> {
    let explicit = caller_session_id.is_some() || caller_token.is_some();
    // The app refuses a request that holds a longer or an unprintable one.
    let sendable = |value: &Option<String>| {
        value.as_deref().is_none_or(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        })
    };
    match super::resolve_orchestrate_context(repo_path, caller_session_id, caller_token) {
        Ok((_, session_id, token, standalone)) => {
            let caller = DeliverCaller {
                session_id,
                token,
                thread: standalone
                    .as_deref()
                    .and_then(crate::terminal::orchestrate::mavi_thread_of_owner)
                    .map(str::to_string),
            };
            let known = explicit
                || [&caller.session_id, &caller.token, &caller.thread]
                    .into_iter()
                    .all(sendable);
            Ok(if known {
                caller
            } else {
                DeliverCaller::default()
            })
        }
        Err(error) if explicit => Err(error),
        Err(_) => Ok(DeliverCaller::default()),
    }
}

/// What the app says about a kickoff before anything is made for it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum KickoffCheck {
    /// No app, one too old to know the question, or one that failed to answer.
    /// The start itself is decided by the app again.
    NotChecked,
    /// It may start; with a mode, in that one and not in what was asked for.
    Allowed {
        mode: Option<String>,
    },
    Refused(String),
}

pub(super) fn check_kickoff_spawn(
    repo_path: &str,
    surface: &str,
    provider: &str,
    task_id: &str,
    permission_mode: Option<&str>,
    caller: &DeliverCaller,
) -> KickoffCheck {
    let wanted = permission_mode.map(str::trim).unwrap_or_default();
    let reply = reach_desktop_agent_deliver_as(
        repo_path,
        &format!("kickoff-check:{surface}:{wanted}"),
        "kickoff-check",
        None,
        Some(provider.to_string()),
        None,
        None,
        Some(task_id.to_string()),
        caller,
    );
    let Some(Ok(reply)) = reply else {
        return KickoffCheck::NotChecked;
    };
    // An app that does not know the question answers it as a message to a peer
    // it does not know, with no mode in it.
    let Some(mode) = reply.get("effective_mode") else {
        return KickoffCheck::NotChecked;
    };
    if let Some(why) = reply["refusal"].as_str() {
        return KickoffCheck::Refused(why.to_string());
    }
    KickoffCheck::Allowed {
        mode: (reply["held"] == true)
            .then(|| mode.as_str().map(str::to_string))
            .flatten(),
    }
}

pub(crate) struct KickoffSpawnOutcome {
    pub(crate) delivery_outcome: String,
    pub(crate) warnings: Vec<String>,
    pub(crate) run_id: Option<String>,
    pub(crate) worktree_path: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_kickoff_spawn(
    worktree_path: &str,
    mode: &str,
    provider: &str,
    branch: &str,
    prompt: &str,
    task_id: &str,
    msg_id: &str,
    permission_mode: Option<&str>,
    caller: &DeliverCaller,
) -> Result<KickoffSpawnOutcome, String> {
    let target_repo = crate::engine::git_cli::find_git_root(Path::new(worktree_path))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| worktree_path.to_string());
    let encoded_peer = match permission_mode.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pm) => format!("kickoff:{pm}"),
        // The app's own default, or less if the caller may do less.
        None => "kickoff:".to_string(),
    };
    let ask = |caller: &DeliverCaller| {
        reach_desktop_agent_deliver_as(
            &target_repo,
            &encoded_peer,
            msg_id,
            Some(mode.to_string()),
            Some(provider.to_string()),
            Some(branch.to_string()),
            Some(prompt.to_string()),
            Some(task_id.to_string()),
            caller,
        )
    };
    let mut warnings = Vec::new();
    let mut answer = ask(caller);
    if caller.is_known()
        && matches!(&answer, Some(Err(refusal)) if predates_kickoff_callers(refusal))
    {
        // It refused to read the frame, so nothing started.
        warnings.push(
            "The running Waylode app is older than these tools: it was not told who asked for this start, and did not compare their permissions."
                .to_string(),
        );
        answer = ask(&DeliverCaller::default());
    }
    match answer {
        Some(Ok(reply)) => Ok(KickoffSpawnOutcome {
            warnings: warnings
                .into_iter()
                .chain(
                    reply["warnings"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|warning| warning.as_str().map(str::to_string)),
                )
                .collect(),
            delivery_outcome: reply["delivery_outcome"]
                .as_str()
                .unwrap_or("queued_for_hook_boundary")
                .to_string(),
            run_id: reply["run_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            worktree_path: reply["worktree_path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or(Some(target_repo)),
        }),
        Some(Err(err)) => Err(format!("desktop kickoff spawn failed: {err}")),
        None => Ok(KickoffSpawnOutcome {
            warnings,
            delivery_outcome: unreached_spawn_outcome(cfg!(not(feature = "gui"))).to_string(),
            run_id: None,
            worktree_path: Some(target_repo),
        }),
    }
}

/// What a kickoff reports when no desktop owner answered the spawn request.
///
/// With a desktop build the owner may simply not be running yet, and the
/// request waits for it (`owner_offline_queued`). A headless host has no
/// desktop that could ever come, so saying "queued" would promise a delivery
/// that cannot happen; `no_desktop_on_host` says the spawn was not made.
/// A pure function of `headless` so both answers are tested in one build.
pub(crate) fn unreached_spawn_outcome(headless: bool) -> &'static str {
    if headless {
        "no_desktop_on_host"
    } else {
        "owner_offline_queued"
    }
}

/// Asks the desktop owner for a `teardown:*` operation. `caller_session_id` and
/// `caller_token` go together or not at all: the owner checks the pair before it
/// spares that session or records it as the actor.
pub(crate) fn reach_desktop_teardown(
    repo_root: &str,
    op: &str,
    target_id: Option<&str>,
    caller_session_id: Option<&str>,
    caller_token: Option<&str>,
) -> Option<Result<Value, String>> {
    reach_desktop_agent_deliver_as(
        repo_root,
        op,
        target_id.unwrap_or("teardown"),
        None,
        None,
        caller_session_id.map(str::to_string),
        None,
        target_id.map(str::to_string),
        &DeliverCaller {
            token: caller_token.map(str::to_string),
            ..DeliverCaller::default()
        },
    )
}

pub(crate) fn handle_agent_register(a: super::AgentRegisterArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;

    if let Some(ref explicit_provider) = a.provider {
        agent_bus::require_agent_sender(explicit_provider).map_err(CommandError::into_message)?;
    }
    if let Some(ref explicit_id) = a.peer_id {
        agent_bus::require_agent_sender(explicit_id).map_err(CommandError::into_message)?;
    }
    let named_role = a
        .role
        .as_deref()
        .map(str::trim)
        .filter(|role| !role.is_empty());
    if let Some(explicit_role) = named_role {
        agent_bus::require_role_not_steward(explicit_role).map_err(CommandError::into_message)?;
    }

    // Bounded and sanitized before anything is written, so a bad value half-applies nothing.
    let presence = PeerPresence {
        model: a.model.clone(),
        skills: a.skills.clone(),
        status_note: a.status_note.clone(),
    }
    .sanitized()
    .map_err(CommandError::into_message)?;

    crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;

    let worktree_pb =
        match crate::engine::worktree::resolve_worktree_family(&a.repo_path, &a.repo_path) {
            Ok(family) => family.worktree,
            Err(err) if err.origin() == Some(crate::ipc_error::IpcErrorKind::DeferredUnderLoad) => {
                let pair = crate::engine::worktree::admit_worktree_pair(&a.repo_path, &a.repo_path)
                    .map_err(CommandError::into_message)?;
                let registered = pair.best_effort_registered_checkouts();
                if !registered.iter().any(|p| p == pair.repo_path()) {
                    return Err(err.into_message());
                }
                pair.repo_path().to_path_buf()
            }
            Err(err) => return Err(err.into_message()),
        };
    // As `git worktree list` and the hooks spell it, not the `\\?\` identity
    // spelling Windows admission uses.
    let worktree_path = crate::engine::process::plain_path_text(&worktree_pb.to_string_lossy());
    let branch = a.branch.clone().or_else(|| {
        crate::engine::worktree::list_worktrees_lite(&a.repo_path)
            .ok()
            .and_then(|wts| {
                wts.into_iter()
                    .find(|w| agent_bus::same_worktree_path(&w.path, &worktree_path))
                    .and_then(|w| w.branch)
            })
            .or_else(|| crate::engine::worktree::head_branch_from_metadata(&worktree_pb))
    });

    let caller = resolve_caller_identity();
    // As the upsert reads it, so that every check below sees the name that is written.
    let mut peer_id = a.peer_id.as_deref().map(|id| id.trim().to_string());
    let mut provider_session_id = a.provider_session_id.clone();
    let mut terminal_session_id = a.terminal_session_id.clone();
    let mut pid = a.pid;
    // The start stamp and creation identity of `pid`, kept together: a clock step moves the
    // stamp on Linux but never the identity, and an identity must never describe another pid.
    let initial_stamp = pid.and_then(crate::workbench::process_birth::stamp);
    let mut proc_start_ns = initial_stamp.as_ref().map(|stamp| stamp.start_ns);
    let mut proc_identity = initial_stamp.map(|stamp| stamp.identity);

    if peer_id.is_none()
        && provider_session_id.is_none()
        && terminal_session_id.is_none()
        && pid.is_none()
    {
        if let Some(ref csid) = caller.env_session_id {
            provider_session_id = Some(csid.clone());
        }
        if let Some(ref ctid) = caller.env_terminal_id {
            terminal_session_id = Some(ctid.clone());
        }
    }

    let observed = crate::insights::live_sessions::observe();
    let listing = agent_bus::list_reconciled_peers_beside(
        &a.repo_path,
        &observed,
        &agent_bus::list_worktrees_for_peers,
    )
    .map(|listing| listing.peers);
    let unlisted = listing.as_ref().err().map(|e| e.message().to_owned());
    let reconciled = listing.unwrap_or_default();
    let proven_sid = proven_caller_session(&caller, &reconciled);
    // An agent that gives only the name it was launched as is still the session it runs in: its
    // record gets that name, and with it a mailbox. One process of the hosts below holds several
    // sessions, and an agent that already chose an id is registering somebody else, unless the
    // name is that of a session which `/clear` or `/resume` ended here: the agent goes on under it,
    // and since one session is one peer, the record it has now becomes this one, both ids kept.
    if provider_session_id.is_none() && terminal_session_id.is_none() && pid.is_none() {
        // A record that already has the name says which session is its own; the process can have
        // another record from before a `/clear`.
        let is_mine = |p: &&ReconciledPeer| {
            p.liveness == "live"
                && !p.is_leftover()
                && p.record.provider_session_id.is_some()
                && caller_is_peer_process(&caller, p)
        };
        let named = |p: &&ReconciledPeer| Some(&p.record.peer_id) == peer_id.as_ref();
        let own = reconciled
            .iter()
            .find(|p| named(p) && is_mine(p))
            .or_else(|| {
                reconciled
                    .iter()
                    .find(|p| proven_sid.is_some() && p.record.provider_session_id == proven_sid)
            });
        if let (Some(asked), Some(own)) = (peer_id.as_deref(), own) {
            let same_provider = a
                .provider
                .as_deref()
                .is_none_or(|p| agent_bus::providers_match(&own.record.provider, p));
            if same_provider
                && !matches!(own.record.provider.as_str(), "codex" | "cursor" | "agy")
                && (own.record.peer_id == asked
                    || own.record.has_automatic_id()
                    || reconciled.iter().any(|p| {
                        named(&p)
                            && (p.liveness != "live" || p.is_leftover())
                            && caller_is_running_peer(&caller, p)
                    }))
            {
                provider_session_id.clone_from(&own.record.provider_session_id);
                terminal_session_id.clone_from(&own.record.terminal_session_id);
            }
        }
    }
    let inferred_from_id = peer_id.as_deref().and_then(|id| {
        id.split_once(':')
            .map(|(prefix, _)| prefix)
            .filter(|p| {
                matches!(
                    *p,
                    "claude" | "agy" | "antigravity" | "codex" | "cursor" | "grok"
                )
            })
            .map(agent_bus::canonical_provider)
    });
    let explicit_match = reconciled.iter().find(|p| {
        (peer_id.is_some() && Some(p.record.peer_id.as_str()) == peer_id.as_deref())
            || (provider_session_id.is_some()
                && p.record.provider_session_id.as_deref() == provider_session_id.as_deref())
            || (terminal_session_id.is_some()
                && p.record.terminal_session_id.as_deref() == terminal_session_id.as_deref())
            || (pid.is_some() && p.record.pid == pid)
    });

    let mut resolved_provider = a
        .provider
        .as_deref()
        .map(agent_bus::canonical_provider)
        .or(inferred_from_id)
        .or_else(|| explicit_match.map(|p| agent_bus::canonical_provider(&p.record.provider)))
        .or_else(|| {
            (provider_session_id.is_none() && terminal_session_id.is_none())
                .then_some(())
                .and(caller.anc_provider.map(str::to_string))
        });

    if peer_id.is_none()
        && provider_session_id.is_none()
        && terminal_session_id.is_none()
        && pid.is_none()
    {
        let mut live_in_wt: Vec<_> = reconciled
            .iter()
            .filter(|p| {
                p.liveness == "live"
                    && agent_bus::same_worktree_path(&p.record.worktree_path, &worktree_path)
                    && resolved_provider
                        .as_deref()
                        .is_none_or(|prov| agent_bus::providers_match(&p.record.provider, prov))
            })
            .cloned()
            .collect();
        if live_in_wt.len() > 1 {
            let by_anc: Vec<_> = live_in_wt
                .iter()
                .filter(|p| caller_is_peer_process(&caller, p))
                .cloned()
                .collect();
            if by_anc.len() == 1 {
                live_in_wt = by_anc;
            }
        }
        if live_in_wt.len() > 1 {
            return Err(PeerResolutionError::AmbiguousPeer {
                target: resolved_provider.unwrap_or_else(|| worktree_path.clone()),
                candidates: live_in_wt,
            }
            .into_command_error()
            .into_message());
        }
        if let Some(found) = live_in_wt.into_iter().next() {
            resolved_provider = Some(found.record.provider);
            peer_id = Some(found.record.peer_id);
            provider_session_id = found.record.provider_session_id;
            terminal_session_id = found.record.terminal_session_id;
            if found.seen.as_ref().is_some_and(|s| s.process.is_some()) {
                // The process it holds is not its session's any more: left out, so that the
                // caller's own is recorded below when the session is the caller's.
            } else if found.record.proc_start_ns.is_some() {
                pid = found.record.pid;
                // The record's own (pid, start, identity), exactly as it holds them.
                proc_start_ns = found.record.proc_start_ns;
                proc_identity = found.record.proc_identity.clone();
            } else {
                pid = found.record.pid;
                let stamp = pid.and_then(crate::workbench::process_birth::stamp);
                proc_start_ns = stamp.as_ref().map(|stamp| stamp.start_ns);
                proc_identity = stamp.map(|stamp| stamp.identity);
            }
        } else {
            if let Some(cpid) = caller.anc_pid {
                pid = Some(cpid);
                let stamp = crate::workbench::process_birth::stamp(cpid);
                // The ancestor's start as the process scan saw it, when it did; the identity
                // only when it describes that same start.
                proc_identity = stamp
                    .as_ref()
                    .filter(|stamp| caller.anc_start_ns.is_none_or(|ns| ns == stamp.start_ns))
                    .map(|stamp| stamp.identity.clone());
                proc_start_ns = caller
                    .anc_start_ns
                    .or_else(|| stamp.map(|stamp| stamp.start_ns));
            }
            if let Some(ref prov) = resolved_provider {
                if let Some(role) = named_role {
                    peer_id = Some(format!("{prov}:{role}"));
                } else {
                    peer_id = Some(format!("{prov}:{}", branch.as_deref().unwrap_or("main")));
                }
            }
        }
    }

    let Some(provider) = resolved_provider else {
        return Err(
            "missing_provider: pass provider ('claude', 'agy', 'codex' or 'cursor') when registering a peer without an active session in this worktree"
                .to_string(),
        );
    };

    let auto_wake = a.wake_mode.as_deref().map(|mode| mode == "auto");
    let capabilities = parse_capabilities_tags(a.capabilities.as_deref(), auto_wake);

    // As the upsert reads it: an id that is not one is no id. The check below and the upsert
    // are given this same value, so the first cannot see a session where the second sees none
    // and goes on to match by terminal.
    let provider_session_id = provider_session_id
        .and_then(|id| provider_session_key(&id, terminal_session_id.as_deref()));

    let mut rich = PeerRichUpsert {
        base: PeerUpsert {
            peer_id,
            provider,
            surface: a.surface.clone().unwrap_or_default(),
            provider_session_id: provider_session_id.clone(),
            terminal_session_id: terminal_session_id.clone(),
            run_id: a.run_id.clone(),
            worktree_path,
            branch: branch.clone(),
            role: a.role.clone(),
            callsign: a.callsign.clone(),
            job_id: a.job_id.clone(),
            turn_state: Some("running".to_string()),
            auto_wake,
            pid,
            proc_start_ns,
            proc_identity,
            transcript_path: None,
            // The caller chose its names and is there to choose others.
            names: agent_bus::NamePolicy::Refuse,
        },
        capabilities,
        model: a.model.clone(),
        availability: a.availability,
        current_task_id: a.current_task_id,
        current_task_summary: a.current_task_summary,
        workspace_paths: a.workspace_paths,
        artifact_dir: None,
        // Only the host's own hook says how a session ended.
        end_reason: None,
        surface_if_new: None,
    };

    if let Some(why) = unlisted {
        return Err(format!(
            "cannot register: the peers already here could not be read, so whether this would replace one is unknown: {why}"
        ));
    }
    let matched_another = refuse_peer_takeover(
        &caller,
        &reconciled,
        &rich.base,
        a.claimed_files.is_some()
            || a.claimed_symbols.is_some()
            || !presence.is_empty()
            || rich.capabilities.is_some()
            || rich.model.is_some()
            || rich.availability.is_some()
            || rich.current_task_id.is_some()
            || rich.current_task_summary.is_some()
            || rich.workspace_paths.is_some(),
    )?;
    let target = registered_as(&reconciled, &rich.base);
    // The surface is worked out for the caller. A record that the caller does not prove to be its
    // own keeps the one it has when this is written, which can be another than the one listed
    // above, or gets the one the scan sees, whatever the call says.
    if let Some(held) = target.filter(|_| matched_another) {
        rich.base.surface = String::new();
        rich.surface_if_new = Some(held.record.surface.clone());
    } else if !matched_another && rich.base.surface.trim().is_empty() {
        rich.base.surface = if terminal_session_id.is_some() {
            "terminal"
        } else if a.run_id.is_some() {
            "managed"
        } else {
            "external_cli"
        }
        .to_string();
    }
    if !matched_another {
        refuse_name_of_a_peer_elsewhere(&caller, &reconciled, target, &observed, &rich.base)?;
    }
    agent_bus::refuse_names_of_listed_peers(&reconciled, &rich.base, &|p| {
        let given = &rich.base;
        given.peer_id.as_deref() == Some(p.record.peer_id.as_str())
            // An id that an ended peer had before a rename is the registry's to judge.
            || (matches!(p.liveness.as_str(), "exited" | "resumable")
                && !p.is_running()
                && had_id(&p.record, given))
            || holds_session_of(&p.record, given)
            || (given.provider_session_id.is_none()
                && given.terminal_session_id.is_some()
                && p.record.terminal_session_id == given.terminal_session_id
                && agent_bus::providers_match(&p.record.provider, &given.provider))
            || (proven_sid.is_some() && p.record.provider_session_id == proven_sid)
            || caller_is_peer_process(&caller, p)
    })
    .map_err(CommandError::into_message)?;

    let stays_ended = target.is_some_and(|held| {
        keeps_ended_session(held, &rich.base)
            && !session_is_seen(&observed, held)
            && (matched_another || !caller_runs_session_of(&caller, &reconciled, held, &rich.base))
    });
    if stays_ended {
        rich.base.turn_state = None;
    }
    // An agent usually gives only its ids. Its process is what proves it later, so the one
    // found above this call is kept, unless the record is another's to prove.
    if pid.is_none()
        && !matched_another
        && !stays_ended
        && speaks_for_its_process(&caller, &reconciled, &rich.base)
    {
        let stamp = caller
            .anc_pid
            .and_then(crate::workbench::process_birth::stamp)
            .filter(|stamp| caller.anc_start_ns.is_none_or(|ns| ns == stamp.start_ns));
        pid = caller.anc_pid;
        rich.base.pid = pid;
        rich.base.proc_start_ns = caller
            .anc_start_ns
            .or_else(|| stamp.as_ref().map(|stamp| stamp.start_ns));
        rich.base.proc_identity = stamp.map(|stamp| stamp.identity);
    }
    // One process of these hosts several sessions, so another session it holds does not speak
    // for the one that is registering.
    let proven_sid = proven_sid.filter(|held| {
        !matches!(rich.base.provider.as_str(), "codex" | "cursor" | "agy")
            || provider_session_id.as_ref().is_none_or(|sid| sid == held)
    });
    // A Claude Code process has a new session after `/clear` or `/resume`, and says which. It may
    // give any record of its own that session, but not one a record or a process of another has.
    let own_sessions = if rich.base.provider == "claude" {
        own_claude_sessions(&caller, &reconciled)
    } else {
        Vec::new()
    };
    // Saying that another's session is still there, which is all that got this far, binds nothing.
    if let Some(sid) = provider_session_id.as_deref().filter(|sid| {
        !matched_another
            && !caller_sessions(&caller, &reconciled)
                .iter()
                .any(|own| own == sid)
    }) {
        refuse_session_of_another_process(&caller, &observed, &rich.base.provider, sid)?;
    }

    let has_bindings = provider_session_id.is_some()
        || terminal_session_id.is_some()
        || a.run_id.is_some()
        || pid.is_some()
        || auto_wake == Some(true);
    // Between the hooks of a `/clear` the process has no live session, and its name is its own.
    let is_its_own =
        proven_sid.is_some() || target.is_some_and(|held| caller_is_running_peer(&caller, held));
    let writer = if !own_sessions.is_empty() && is_its_own {
        Some(PeerWriter::Process {
            provider_session_ids: own_sessions,
        })
    } else if let Some(sid) = proven_sid {
        Some(PeerWriter::Session {
            provider_session_id: sid,
        })
    } else {
        (!has_bindings).then_some(PeerWriter::Unproven)
    };
    let mut peer = match writer {
        Some(writer) => agent_bus::upsert_peer_with_meta_as(&a.repo_path, rich, writer)
            .map_err(|e| e.into_command_error().into_message())?,
        None => agent_bus::upsert_peer_with_meta(&a.repo_path, rich)
            .map_err(CommandError::into_message)?,
    };
    // Registering again is how a peer updates its status, so a presence field present here
    // replaces the stored one (an empty value clears it).
    if !presence.is_empty() {
        peer = agent_bus::update_peer_presence(&a.repo_path, &peer.peer_id, presence)
            .map_err(CommandError::into_message)?;
    }

    let claim_conflicts: Vec<ClaimConflict> =
        if a.claimed_files.is_some() || a.claimed_symbols.is_some() {
            let claim_branch = peer
                .branch
                .clone()
                .or(branch)
                .unwrap_or_else(|| "main".to_string());
            let (_, conflicts) = agent_bus::register_or_update_lane_with_conflicts(
                &a.repo_path,
                &peer.peer_id,
                &claim_branch,
                Some(&peer.worktree_path),
                &[],
                a.claimed_files.as_deref().unwrap_or(&[]),
                a.claimed_symbols.as_deref().unwrap_or(&[]),
            )
            .map_err(CommandError::into_message)?;
            #[cfg(feature = "research-watchdog")]
            super::maybe_trigger_claim_collision_push(&a.repo_path);
            conflicts
        } else {
            Vec::new()
        };

    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "peer": peer,
        "claim_conflicts": claim_conflicts,
    }))
}

/// The listed peer whose record a registration changes, as the upsert picks it: the one it names,
/// else the one that has its session, or its terminal when it gives no session.
fn registered_as<'a>(
    reconciled: &'a [ReconciledPeer],
    update: &PeerUpsert,
) -> Option<&'a ReconciledPeer> {
    let find = |is_it: &dyn Fn(&PeerRecord) -> bool| reconciled.iter().find(|p| is_it(&p.record));
    let (id, sid, tid) = (
        &update.peer_id,
        &update.provider_session_id,
        &update.terminal_session_id,
    );
    find(&|p| Some(&p.peer_id) == id.as_ref())
        .or_else(|| find(&|p| holds_session_of(p, update)))
        .or_else(|| {
            find(&|p| {
                sid.is_none()
                    && tid.is_some()
                    && p.terminal_session_id == *tid
                    && agent_bus::providers_match(&p.provider, &update.provider)
            })
        })
}

/// Whether `held` is bound to the session `update` gives, by the rule the upsert uses.
fn holds_session_of(held: &PeerRecord, update: &PeerUpsert) -> bool {
    update.provider_session_id.as_deref().is_some_and(|sid| {
        let own = held.provider_session_id.as_deref();
        agent_bus::is_same_session(&held.provider, own, &update.provider, sid)
    })
}

/// Whether `held` had the id `update` asks for before it was renamed.
fn had_id(held: &PeerRecord, update: &PeerUpsert) -> bool {
    let id = update.peer_id.as_ref();
    id.is_some_and(|id| held.former_ids.contains(id))
}

/// Refuses the name of a peer whose session another Claude Code process runs in another
/// repository, or may run there while the scan could not look. The listing of this one calls that
/// peer ended, and its name free. `target` is the record this registration changes: a terminal
/// finds one, and its name, without naming it.
fn refuse_name_of_a_peer_elsewhere(
    caller: &CallerIdentity,
    reconciled: &[ReconciledPeer],
    target: Option<&ReconciledPeer>,
    observation: &crate::insights::live_sessions::Observation,
    update: &PeerUpsert,
) -> Result<(), String> {
    let has_name =
        |p: &PeerRecord| Some(&p.peer_id) == update.peer_id.as_ref() || had_id(p, update);
    for peer in reconciled {
        let held = &peer.record;
        let is_changed = target.is_some_and(|target| std::ptr::eq(target, peer));
        if !(has_name(held) || is_changed) || holds_session_of(held, update) {
            continue;
        }
        let Some(sid) = held.provider_session_id.as_deref() else {
            continue;
        };
        // The terminal leads to this record whatever peer_id the caller gives.
        let by_terminal = !has_name(held);
        if let Some(pid) = session_runs_elsewhere(caller, observation, sid) {
            let instead = if by_terminal {
                "register with your own provider_session_id, or with a peer_id of your own and no terminal_session_id: its record has the one that this call goes by"
            } else {
                "register under a peer_id of your own"
            };
            return Err(format!(
                "peer_takeover_refused: '{}' is a running peer in another repository, in process {pid}, and the caller does not prove to be it; {instead}",
                held.peer_id
            ));
        }
        // One that is running here, or may be, is the caller's own: another's was refused before.
        let has_ended_here =
            matches!(peer.liveness.as_str(), "exited" | "resumable") && !peer.is_running();
        if let Some(kind) = unreadable_claude_scan(observation)
            .filter(|_| has_ended_here && agent_bus::canonical_provider(&held.provider) == "claude")
        {
            // A provider_session_id does not help here: this scan cannot confirm that one either.
            let instead = if by_terminal {
                "register with a peer_id of your own and no terminal_session_id: its record has the one that this call goes by"
            } else {
                "register under a peer_id of your own"
            };
            return Err(format!(
                "session_unverified: the running Claude Code sessions could not be read ({}), so whether '{}' runs on in another repository is unknown; try again, or {instead}",
                kind.error, held.peer_id
            ));
        }
    }
    Ok(())
}

/// Whether `held` is bound to a session that is over, and `update` gives it no other one.
fn keeps_ended_session(held: &ReconciledPeer, update: &PeerUpsert) -> bool {
    let (sid, given) = (
        &held.record.provider_session_id,
        &update.provider_session_id,
    );
    matches!(held.liveness.as_str(), "exited" | "resumable")
        && sid.is_some()
        && (given.is_none() || given == sid)
}

/// Whether the scan shows a Claude Code process, in any repository, running the session of `held`.
fn session_is_seen(
    observation: &crate::insights::live_sessions::Observation,
    held: &ReconciledPeer,
) -> bool {
    observation
        .iter()
        .filter(|kind| kind.kind == "claude")
        .flat_map(|kind| &kind.live)
        .filter_map(|sess| sess.session_id.as_deref())
        .any(|runs| {
            held.record
                .provider_session_id
                .as_deref()
                .is_some_and(|sid| runs.eq_ignore_ascii_case(sid))
        })
}

/// Whether a registration that gives the session of `held`, which had ended, comes from the agent
/// that runs it again. A Claude Code process runs one session, so not from one that has another,
/// nor from the one that this session ended in.
fn caller_runs_session_of(
    caller: &CallerIdentity,
    reconciled: &[ReconciledPeer],
    held: &ReconciledPeer,
    update: &PeerUpsert,
) -> bool {
    let own_kind = caller
        .anc_provider
        .is_some_and(|kind| agent_bus::providers_match(kind, &held.record.provider));
    own_kind
        && update.provider_session_id.is_some()
        && (caller.anc_provider != Some("claude")
            || (proven_caller_session(caller, reconciled).is_none()
                && !caller_is_peer_process(caller, held)))
}

/// Whether the agent process above this call may be recorded as the one behind `update`. Not
/// when the record is of another provider (one agent registering another), when the process
/// already has a record and no session tells the two apart, or when the record is bound to a
/// session the call does not name.
fn speaks_for_its_process(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
    update: &PeerUpsert,
) -> bool {
    let provider = agent_bus::canonical_provider(&update.provider);
    let own_kind = caller
        .anc_provider
        .is_some_and(|kind| agent_bus::providers_match(kind, &provider));
    let same = |p: &agent_bus::ReconciledPeer| {
        update.peer_id.as_deref() == Some(p.record.peer_id.as_str())
    };
    caller.anc_pid.is_some()
        && own_kind
        && (update.provider_session_id.is_some()
            || !reconciled.iter().any(|p| {
                (same(p) && p.record.provider_session_id.is_some())
                    || (!same(p) && p.liveness == "live" && caller_is_peer_process(caller, p))
            }))
}

/// Refuses a registration that would change the record of a peer that is running and is not the
/// caller, or claim files as it: such a call may say that the peer is still there and no more.
/// `describes` is whether the call carries claims, presence or capabilities. Returns whether
/// the record belongs to such a peer. Without it, registering a live peer's id with one's
/// own pid makes the caller pass as that peer everywhere else.
///
/// A record nobody is running in may be replaced, the caller's own may be changed, and sending
/// the bindings a record already holds changes nobody's identity: that is how an agent whose
/// process cannot be matched refreshes itself. It may name a surface, which is left out: the hook
/// of a managed run records another one than the run is told to give. `unknown` counts as running:
/// only a record known to be idle or gone is free to take. The records are the ones the upsert
/// would match, given the `update` the upsert is given: its session id is a canonical one or absent.
fn refuse_peer_takeover(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
    update: &PeerUpsert,
    describes: bool,
) -> Result<bool, String> {
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let sid = given(&update.provider_session_id);
    let tid = given(&update.terminal_session_id);
    let provider = agent_bus::canonical_provider(&update.provider);
    let peer_id = given(&update.peer_id)
        .or_else(|| sid.as_ref().map(|s| format!("{provider}:{s}")))
        .or_else(|| tid.as_ref().map(|t| format!("{provider}:{t}")))
        .or_else(|| update.pid.map(|pid| format!("{provider}:pid-{pid}")));
    let proven_sid = proven_caller_session(caller, reconciled);
    let keeps = |new: &Option<String>, held: &Option<String>| {
        new.is_none() || new.as_deref() == held.as_deref()
    };
    // For what an empty string clears: clearing a value somebody set is a change too.
    let keeps_label = |new: &Option<String>, held: &Option<String>| match new.as_deref() {
        None => true,
        Some(value) => value.trim() == held.as_deref().unwrap_or_default(),
    };
    let mut matched_another = false;
    for peer in reconciled {
        let held = &peer.record;
        let matched = peer_id
            .as_ref()
            .is_some_and(|id| held.peer_id == *id || held.former_ids.contains(id))
            || holds_session_of(held, update)
            || (tid.is_some()
                && sid.is_none()
                && held.terminal_session_id == tid
                && agent_bus::providers_match(&held.provider, &provider));
        // A second record on a running peer's process would hide that peer from the listing, and
        // with it that its session is taken. Not between two of a host whose process holds several
        // sessions at once: both are there.
        let may_share =
            provider != "claude" && agent_bus::providers_match(&held.provider, &provider);
        let on_its_process =
            !may_share && update.pid.is_some() && peer.process().map(|(pid, _)| pid) == update.pid;
        let bound = held.provider_session_id.is_some() || held.pid.is_some();
        // Mailboxes, proofs and claims go by the session id alone, so an agent of another provider
        // does not get the id of one that runs. A hook that cannot tell its host records it as
        // "claude", whose own ids are UUIDs: that record may be the caller's, unless the processes
        // of both are known (one and the same passes below).
        let may_be_callers = agent_bus::canonical_provider(&held.provider) == "claude"
            && (caller.anc_pid.is_none() || peer.process().is_none());
        let holds_session =
            !matched && sid.is_some() && held.provider_session_id == sid && !may_be_callers;
        if !(matched || holds_session || on_its_process)
            || !bound
            || !(peer.is_running() || peer.liveness == "unknown")
        {
            continue;
        }
        // The app's own process, as in `refuse_spoofed_sender`: only for a caller not
        // proven to be some other session.
        if (proven_sid.is_none() && held.pid == Some(std::process::id()))
            || caller_is_peer_process(caller, peer)
            || (proven_sid.is_some() && held.provider_session_id == proven_sid)
        {
            continue;
        }
        if holds_session {
            return Err(format!(
                "peer_takeover_refused: session '{}' is that of '{}', a running peer the caller does not prove to be",
                sid.as_deref().unwrap_or_default(),
                held.peer_id
            ));
        }
        if !matched {
            return Err(format!(
                "peer_takeover_refused: process {} is that of '{}', a running peer the caller does not prove to be; leave pid out, and your own process is recorded",
                update.pid.unwrap_or_default(),
                held.peer_id
            ));
        }
        matched_another = true;
        // A session or terminal alone never renames the record it matches (see the upsert).
        let renames = given(&update.peer_id).is_some_and(|id| id != held.peer_id);
        let unchanged = !renames
            && agent_bus::providers_match(&held.provider, &provider)
            && keeps(&sid, &held.provider_session_id)
            && keeps(&tid, &held.terminal_session_id)
            && keeps(&given(&update.run_id), &held.run_id)
            && (update.pid.is_none() || update.pid == held.pid)
            && keeps_label(&update.role, &held.role)
            && keeps_label(&update.callsign, &held.callsign)
            && keeps_label(&update.job_id, &held.job_id)
            && keeps(&given(&update.branch), &held.branch)
            && (update.worktree_path.is_empty()
                || agent_bus::same_worktree_path(&update.worktree_path, &held.worktree_path))
            && update.auto_wake.is_none_or(|wake| wake == held.auto_wake);
        if describes || !unchanged {
            return Err(format!(
                "peer_takeover_refused: '{}' is a running peer and the caller does not prove to be it, so this call may only say that it is there. An agent proves itself by registering first, from its own process, with its provider and provider_session_id or peer_id; if this record was made without that, register under a peer_id of your own",
                held.peer_id
            ));
        }
    }
    Ok(matched_another)
}

/// Why the default peer listing leaves a peer out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HideReason {
    Exited,
    /// An Antigravity IDE conversation nobody is in right now.
    Dormant,
    /// A resumable session untouched for longer than [`agent_bus::PEER_PRUNE_AFTER_MS`].
    StaleResumable,
}

/// Why `peer` is hidden unless the caller asks for `include_exited`, or `None` when it is listed.
pub(crate) fn default_hide_reason(peer: &ReconciledPeer, now_ms: u64) -> Option<HideReason> {
    match peer.liveness.as_str() {
        "exited" => Some(HideReason::Exited),
        "dormant" => Some(HideReason::Dormant),
        "resumable"
            if now_ms.saturating_sub(peer.record.updated_at_ms)
                > agent_bus::PEER_PRUNE_AFTER_MS =>
        {
            Some(HideReason::StaleResumable)
        }
        _ => None,
    }
}

/// How many peers the default listing left out, by why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct HiddenPeerCounts {
    pub exited: usize,
    pub dormant: usize,
    pub stale_resumable: usize,
}

impl HiddenPeerCounts {
    pub fn total(&self) -> usize {
        self.exited + self.dormant + self.stale_resumable
    }
}

/// Applies the default listing to `peers`: drops every peer [`default_hide_reason`] hides and
/// counts what it dropped, so a caller can say what is not shown rather than drop it silently.
/// The one place the MCP listing and the app's inbox/peers commands decide what is listed.
pub(crate) fn retain_default_visible_peers(
    peers: &mut Vec<ReconciledPeer>,
    now_ms: u64,
) -> HiddenPeerCounts {
    let mut hidden = HiddenPeerCounts::default();
    peers.retain(|p| match default_hide_reason(p, now_ms) {
        None => true,
        Some(HideReason::Exited) => {
            hidden.exited += 1;
            false
        }
        Some(HideReason::Dormant) => {
            hidden.dormant += 1;
            false
        }
        Some(HideReason::StaleResumable) => {
            hidden.stale_resumable += 1;
            false
        }
    });
    hidden
}

/// How completely a peer listing was made, as the fields of an answer that carries it. The one
/// owner for `waylode_agent_peers` and the `peers` resource: a list without them reads as "these
/// are all the peers" when it is "these are the ones that could be seen".
///
/// A listing that could not ask git for the worktrees is a best effort, so it is not `ok`: a
/// peer in a worktree the fallback could not see is missing, not absent. A scan that could not
/// observe a kind leaves `ok` alone (it would be false on every platform where a kind cannot be
/// scanned) and is reported per peer as `liveness: "unknown"`, never `"exited"`. It is named in
/// `scan_error`, not `error`: a non-empty `error` marks the whole answer incomplete.
pub(super) fn peer_completeness(listing: &agent_bus::PeerListing) -> Value {
    let error = listing.worktrees_error.as_ref().map(|e| {
        format!(
            "the worktree listing failed ({e}); worktrees came from {}",
            listing.worktrees_source
        )
    });
    json!({
        "ok": listing.worktrees_ok,
        "worktrees_ok": listing.worktrees_ok,
        "worktrees_source": listing.worktrees_source,
        "scan_ok": listing.scan_ok,
        "scan_error": listing.scan_error,
        "error": error,
    })
}

/// The `peers` resource: every record, with [`peer_completeness`].
pub(super) fn peers_document(repo_path: &str) -> Result<Value, CommandError> {
    let listing = agent_bus::list_reconciled_peers_reporting(repo_path)?;
    let mut document = peer_completeness(&listing);
    document["repo_path"] = json!(repo_path);
    document["total"] = json!(listing.peers.len());
    document["peers"] = json!(listing.peers);
    Ok(document)
}

/// The registered peer whose mail the calling agent reads, and how that is known: its agent
/// process is the one the peer is registered under, else its environment names the peer's
/// session, which is a claim. It decides whose unread count is shown, never what may be done.
pub(super) fn caller_among(reconciled: &[ReconciledPeer]) -> Option<(&PeerRecord, &'static str)> {
    let caller = resolve_caller_identity();
    let by_process = reconciled
        .iter()
        .find(|p| p.liveness == "live" && caller_is_peer_process(&caller, p));
    if let Some(peer) = by_process {
        return Some((&peer.record, "process"));
    }
    let claimed = caller.env_session_id.as_deref()?;
    reconciled
        .iter()
        .find(|p| p.record.provider_session_id.as_deref() == Some(claimed))
        .map(|p| (&p.record, "session_id"))
}

/// Messages on the bus `reader` has not read, by the names its inbox answers to. A role counts
/// as an address but not as the reader itself: another holder's read is not this one's.
pub(super) fn unread_on_the_bus(
    repo_path: &str,
    reader: &PeerRecord,
) -> Result<usize, CommandError> {
    let mut own = vec![reader.peer_id.clone()];
    own.extend(reader.former_ids.iter().cloned());
    own.extend(reader.provider_session_id.clone());
    own.extend(reader.callsign.clone());
    own.extend(reader.terminal_session_id.clone());
    own.extend(reader.run_id.clone());
    let addressed: Vec<String> = own.iter().cloned().chain(reader.role.clone()).collect();
    agent_bus::read_messages_addressed_to(repo_path, &addressed, &own, 0, None, true, true)
        .map(|page| page.messages.len())
}

pub(crate) fn handle_agent_peers(a: super::AgentPeersArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let listing = agent_bus::list_reconciled_peers_reporting(&a.repo_path)
        .map_err(CommandError::into_message)?;
    let mut answer = peer_completeness(&listing);
    let mut peers = listing.peers;
    // Counted before any filter, so an empty answer can say what the filters hid.
    let known = peers.clone();
    let include_exited = a.include_exited.unwrap_or(false);
    if let Some(ref provider) = a.provider {
        peers.retain(|p| agent_bus::providers_match(&p.record.provider, provider));
    }
    // What the default listing leaves out is counted, never dropped silently: exited peers, IDE
    // conversations that are only dormant, and resumable ones untouched for over a day.
    let hidden = if include_exited {
        HiddenPeerCounts::default()
    } else {
        retain_default_visible_peers(&mut peers, agent_bus::now_epoch_ms())
    };
    let (dormant_hidden, stale_resumable_hidden) = (hidden.dormant, hidden.stale_resumable);
    let capability = a
        .skill
        .as_deref()
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty());
    if let Some(ref wanted) = capability {
        peers.retain(|p| p.record.skills.iter().any(|c| c == wanted));
    }
    let role = a.role.as_deref().map(str::trim).filter(|r| !r.is_empty());
    if let Some(wanted) = role {
        peers.retain(|p| {
            p.record
                .role
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(wanted))
        });
    }
    // The job as an id, so a task key finds the peers that named the task instead.
    let job = a.job_id.as_deref().and_then(agent_bus::job_id_for_task);
    if let Some(ref wanted) = job {
        peers.retain(|p| agent_bus::identity::is_on_job(&p.record, wanted));
    }
    // `split: "mine"`: only peers registered from the other panes of the caller's split group.
    // An unknown split empties the list and fails the answer, never reads as "no peers".
    let split = a.split.as_ref().map(|_| {
        let (tid, lookup) = caller_split(&a.repo_path, &known);
        let tid_ref = tid.as_deref().unwrap_or("");
        let (group_id, members) = match &lookup {
            SplitLookup::InSplit { group_id, members } => (Some(group_id.clone()), members.clone()),
            _ => (None, Vec::new()),
        };
        peers.retain(|p| {
            p.record
                .terminal_session_id
                .as_deref()
                .is_some_and(|t| t != tid_ref && members.iter().any(|m| m == t))
        });
        let joined = split_groups::join_members(&members, tid_ref, &known);
        let unreachable = joined
            .iter()
            .filter(|m| !m.is_self && m.peers.is_empty())
            .count();
        let reason = match &lookup {
            SplitLookup::Unknown(why) => Some(why.clone()),
            _ => None,
        };
        json!({
            "state": lookup.state(),
            "reason": reason,
            "terminal_session_id": tid,
            "group_id": group_id,
            "members": joined,
            "unreachable_panes": unreachable,
        })
    });
    let split_unknown = split
        .as_ref()
        .and_then(|s| s["reason"].as_str().map(str::to_string));
    let mut discovery = discovery_report(
        &a.repo_path,
        &known,
        peers.len(),
        a.provider.as_deref(),
        capability.as_deref(),
        include_exited,
    );
    discovery["dormant_hidden"] = json!(dormant_hidden);
    discovery["stale_resumable_hidden"] = json!(stale_resumable_hidden);
    if dormant_hidden + stale_resumable_hidden > 0 {
        if let Some(hints) = discovery["hints"].as_array_mut() {
            hints.push(json!(format!(
                "{dormant_hidden} dormant IDE conversation(s) and {stale_resumable_hidden} resumable session(s) idle for over a day are hidden; pass include_exited=true to list them."
            )));
        }
    }
    if peers.is_empty() && !known.is_empty() {
        if let Some(hints) = discovery["hints"].as_array_mut() {
            for (what, value) in [("role", role), ("job", job.as_deref())] {
                if let Some(value) = value {
                    hints.push(json!(format!(
                        "The listing is limited to {what} '{value}'; peers set their {what} through waylode_agent_register."
                    )));
                }
            }
        }
    }
    if let Some(why) = &split_unknown {
        answer["ok"] = json!(false);
        if answer["error"].is_null() {
            answer["error"] = json!(format!("split_unknown: {why}"));
        }
    }
    answer["repo_path"] = json!(a.repo_path);
    answer["total"] = json!(peers.len());
    answer["peers"] = json!(peers);
    answer["discovery"] = discovery;
    // Apart from `peers`, and never counted with them: nothing here can see whether an agent of
    // another host still runs, and work that needs this machine cannot go to one. A split is a
    // window of this machine, so nobody elsewhere is in it.
    answer["remote_peers"] = json!([]);
    if a.split.is_none() {
        match agent_bus::remote::remote_registry(&a.repo_path) {
            Ok((_, mut elsewhere)) => {
                elsewhere.retain(|p| {
                    a.provider
                        .as_ref()
                        .is_none_or(|wanted| agent_bus::providers_match(&p.provider, wanted))
                        && capability
                            .as_ref()
                            .is_none_or(|wanted| p.skills.iter().any(|s| s == wanted))
                        && role.is_none_or(|wanted| {
                            p.role
                                .as_deref()
                                .is_some_and(|r| r.eq_ignore_ascii_case(wanted))
                        })
                        && job
                            .as_ref()
                            .is_none_or(|wanted| p.job_id.as_ref() == Some(wanted))
                });
                answer["remote_peers"] = json!(elsewhere);
            }
            Err(e) => answer["remote_peers_error"] = json!(e.into_message()),
        }
    }
    if let Some(split) = split {
        answer["split"] = split;
    }
    Ok(answer)
}

/// Why a peer listing is what it is: how many peers each provider has and whether a hook (or a
/// registration) or only a process scan found them, whether the Antigravity plugin is staged, and
/// what to do about an empty answer. Cheap (one read of `peers.json` and of two plugin files)
/// and infallible: a part that cannot be read is reported as unknown, never as an error, so it
/// can never fail the listing it explains.
fn discovery_report(
    repo_path: &str,
    known: &[ReconciledPeer],
    returned: usize,
    provider_filter: Option<&str>,
    capability_filter: Option<&str>,
    include_exited: bool,
) -> Value {
    let stored: Option<BTreeSet<String>> = agent_bus::list_stored_peers(repo_path)
        .ok()
        .map(|records| records.into_iter().map(|p| p.peer_id).collect());
    let mut by_provider: std::collections::BTreeMap<String, (u64, u64, u64)> = Default::default();
    for peer in known {
        let counts = by_provider
            .entry(agent_bus::canonical_provider(&peer.record.provider))
            .or_default();
        match &stored {
            Some(ids) if ids.contains(&peer.record.peer_id) => counts.0 += 1,
            Some(_) => counts.1 += 1,
            None => counts.2 += 1,
        }
    }
    let providers: serde_json::Map<String, Value> = by_provider
        .iter()
        .map(|(provider, (hook, scan, unknown))| {
            let mut entry = json!({ "hook_registered": hook, "scan_only": scan });
            if *unknown > 0 {
                entry["unclassified"] = json!(unknown);
            }
            (provider.clone(), entry)
        })
        .collect();
    let scan_only: u64 = by_provider.values().map(|c| c.1).sum();
    let exited_hidden = if include_exited {
        0
    } else {
        known.iter().filter(|p| p.liveness == "exited").count()
    };
    let plugin = crate::workbench::agy_plugin::staged_plugin_status();
    let wants_agy = provider_filter.is_none_or(|p| agent_bus::providers_match(p, "agy"));
    let has_provider = |wanted: &str| {
        known
            .iter()
            .any(|p| agent_bus::providers_match(&p.record.provider, wanted))
    };

    let mut hints: Vec<String> = Vec::new();
    if known.is_empty() {
        hints.push(
            "No peers are registered or detected for this repository. A session appears here once its hooks fire (open it from Waylode, or enable Configure agents) or it calls waylode_agent_register."
                .into(),
        );
    }
    if let Some(provider) = provider_filter {
        if !has_provider(provider) && !known.is_empty() {
            hints.push(format!(
                "No {provider} peer is registered or detected here; the peers listed without the provider filter are other providers."
            ));
        }
    }
    if wants_agy && !plugin.staged && !has_provider("agy") {
        hints.push(
            "Antigravity plugin not staged: open Waylode once or enable Configure agents, so Antigravity sessions register through its hooks."
                .into(),
        );
    } else if provider_filter.is_some_and(|p| agent_bus::providers_match(p, "agy"))
        && returned == 0
        && !has_provider("agy")
    {
        hints.push(
            "The Antigravity plugin is staged but no Antigravity session has registered: start one in a worktree of this repository (a session already running needs a restart to load the plugin), or have it call waylode_agent_register with provider agy."
                .into(),
        );
    }
    if returned == 0 && exited_hidden > 0 {
        hints.push(format!(
            "{exited_hidden} exited peer(s) are hidden; pass include_exited=true to list them."
        ));
    }
    if let Some(capability) = capability_filter {
        if returned == 0 && !known.is_empty() {
            hints.push(format!(
                "No listed peer advertises skill '{capability}'; peers set skills through waylode_agent_register."
            ));
        }
    }
    if scan_only > 0 {
        hints.push(format!(
            "{scan_only} peer(s) were found only by a process scan, with no registration: they cannot be woken automatically and carry no role; ask them to call waylode_agent_register."
        ));
    }
    if stored.is_none() {
        hints.push(
            "The registered-peer records could not be read, so hook-registered and scan-only peers are not told apart."
                .into(),
        );
    }

    json!({
        "known_peers": known.len(),
        "returned": returned,
        "exited_hidden": exited_hidden,
        "providers": providers,
        "antigravity_plugin": {
            "staged": plugin.staged,
            "plugin_dir": plugin.plugin_dir,
            "marker_present": plugin.marker_present,
            "hooks_present": plugin.hooks_present,
        },
        "hints": hints,
    })
}

pub(crate) fn handle_agent_deregister(a: super::AgentDeregisterArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
    let caller = resolve_caller_identity();
    let reconciled = agent_bus::list_reconciled_peers(&a.repo_path).unwrap_or_default();
    // Asked before the record goes: afterwards nothing says who held the role.
    let owns_claims = require_claims_owner(&a.repo_path, &a.peer_id).is_ok();
    let removed_peer_ids = if let Some(sid) = proven_caller_session(&caller, &reconciled) {
        let own_sessions = own_claude_sessions(&caller, &reconciled);
        let writer = if own_sessions.is_empty() {
            PeerWriter::Session {
                provider_session_id: sid,
            }
        } else {
            PeerWriter::Process {
                provider_session_ids: own_sessions,
            }
        };
        agent_bus::deregister_peer_as(&a.repo_path, &a.peer_id, writer)
            .map_err(|e| e.into_command_error().into_message())?
    } else {
        require_caller_is(&a.repo_path, &a.peer_id)?;
        agent_bus::deregister_peer(&a.repo_path, &a.peer_id).map_err(CommandError::into_message)?
    };
    let removed = !removed_peer_ids.is_empty();
    let mut lane_released = false;
    if a.release_lane.unwrap_or(true) {
        if owns_claims && agent_bus::release_lane(&a.repo_path, &a.peer_id).unwrap_or(false) {
            lane_released = true;
        }
        for id in &removed_peer_ids {
            if id != &a.peer_id && agent_bus::release_lane(&a.repo_path, id).unwrap_or(false) {
                lane_released = true;
            }
        }
    }
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "peer_id": a.peer_id,
        "removed": removed,
        "removed_peer_ids": removed_peer_ids,
        "lane_released": lane_released,
    }))
}

/// Puts the envelope in the target session's mailbox and says what happened, so the send
/// result never claims a delivery the mailbox did not take.
fn deposit_into_mailbox(
    session: Option<&str>,
    msg_id: &str,
    preview: &str,
    provenance: EnvelopeProvenance,
) -> Value {
    let report = |deposited: bool,
                  reason: Option<&str>,
                  detail: Option<String>,
                  duplicate: bool,
                  overflow_notice: bool| {
        json!({
            "deposited": deposited,
            "reason": reason,
            "detail": detail,
            "duplicate": duplicate,
            "overflow_notice": overflow_notice,
        })
    };
    let Some(sid) = session.and_then(|s| provider_session_key(s, None)) else {
        return report(
            false,
            Some("no_session"),
            Some(
                "The target peer registered no provider session id that can name a mailbox (Claude session_id, Antigravity conversationId, or another provider's own), so there is none to deposit into."
                    .into(),
            ),
            false,
            false,
        );
    };
    let mb = match Mailbox::at_default() {
        Ok(mb) => mb,
        Err(e) => {
            return report(
                false,
                Some("unavailable"),
                Some(e.to_string()),
                false,
                false,
            )
        }
    };
    match mb.deposit_peer_or_overflow(&sid, msg_id, preview, provenance, SystemTime::now()) {
        Ok(PeerDeposit::Deposited(d)) => report(true, None, None, d.duplicate, false),
        Ok(PeerDeposit::Overflowed { notice }) => report(
            false,
            Some("full"),
            Some(match &notice {
                Ok(_) => "The session's mailbox is full of peer messages; the message is on the bus and an overflow notice points the recipient at waylode_agent_inbox.".to_string(),
                Err(e) => format!("The session's mailbox is full of peer messages and the overflow notice could not be left: {e}"),
            }),
            false,
            notice.is_ok(),
        ),
        Err(e @ MailboxError::Full(_)) => report(false, Some("full"), Some(e.to_string()), false, false),
        Err(e @ MailboxError::Invalid(_)) => {
            report(false, Some("refused"), Some(e.to_string()), false, false)
        }
        Err(e) => report(false, Some("unavailable"), Some(e.to_string()), false, false),
    }
}

/// (repo, peer, msg_id, bus seq of the row).
type DeliveryKey = (String, String, String, u64);

/// Upper bound on remembered deliveries; the oldest knowledge is dropped wholesale past it, which
/// only means a retry of a long-past send may wake its recipient once more.
const MAX_REMEMBERED_DELIVERIES: usize = 1024;

fn delivered_cache() -> &'static Mutex<std::collections::HashMap<DeliveryKey, String>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<DeliveryKey, String>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The outcome of an earlier successful desktop delivery of (repo, peer, msg_id), if this
/// process made one.
fn delivered_outcome(key: &DeliveryKey) -> Option<String> {
    delivered_cache().lock().ok()?.get(key).cloned()
}

fn remember_delivered(key: DeliveryKey, outcome: String) {
    if let Ok(mut cache) = delivered_cache().lock() {
        if cache.len() >= MAX_REMEMBERED_DELIVERIES {
            cache.clear();
        }
        cache.insert(key, outcome);
    }
}

/// Where a send goes: a registered peer, or the identity of an unregistered sender being
/// answered, which has no session and so no mailbox, or an agent of another host.
pub(super) struct SendTarget {
    pub(super) peer_id: String,
    branch: Option<String>,
    session_id: Option<String>,
    liveness: String,
    /// Set for an agent of another host: a message for it waits here until a packet takes it.
    pub(super) remote: Option<agent_bus::remote::RemoteTarget>,
    /// The message this one answers, which the packet names to the other host.
    in_reply_to: Option<String>,
}

impl From<ReconciledPeer> for SendTarget {
    fn from(peer: ReconciledPeer) -> Self {
        Self {
            peer_id: peer.record.peer_id,
            branch: peer.record.branch,
            session_id: peer.record.provider_session_id,
            liveness: peer.liveness,
            remote: None,
            in_reply_to: None,
        }
    }
}

impl From<agent_bus::remote::RemoteTarget> for SendTarget {
    fn from(remote: agent_bus::remote::RemoteTarget) -> Self {
        Self {
            peer_id: remote.peer_id.clone(),
            branch: None,
            session_id: None,
            liveness: remote.liveness.clone(),
            remote: Some(remote),
            in_reply_to: None,
        }
    }
}

pub(super) fn resolve_send_target(repo_path: &str, selector: &str) -> Result<SendTarget, String> {
    // `remote:` is no local peer's, so nothing here is asked about it.
    if selector
        .trim()
        .starts_with(agent_bus::remote::REMOTE_PREFIX)
    {
        return match agent_bus::remote::resolve_remote_target(repo_path, selector)
            .map_err(CommandError::into_message)?
        {
            Some(remote) => Ok(remote.into()),
            None => Err(format!("peer_not_found: no peer '{selector}'")),
        };
    }
    match agent_bus::resolve_target_peer(repo_path, selector) {
        Ok(peer) => Ok(peer.into()),
        // An exact id or callsign whose session has ended, or could not be judged, still names
        // one peer and its mailbox: a session that is resumed reads what waits there. The
        // liveness rides along, so the outcome never claims that somebody is reading.
        Err(PeerResolutionError::Unreachable { peer, .. }) => Ok((*peer).into()),
        // A sender that never registered cannot be found as a peer, but a reply to it must
        // still work: the message it sent is on the bus under that exact identity. Only an
        // exact match counts, and an ambiguous peer stays an error.
        Err(unknown @ PeerResolutionError::NotFound { .. }) => {
            match agent_bus::find_bus_sender(repo_path, selector)
                .map_err(CommandError::into_message)?
            {
                Some(identity) => Ok(SendTarget {
                    peer_id: identity,
                    branch: None,
                    session_id: None,
                    liveness: "unregistered".to_string(),
                    remote: None,
                    in_reply_to: None,
                }),
                // `<name>@<host>`, last: a name of this clone's own that holds an `@` is that.
                None => match agent_bus::remote::resolve_remote_target(repo_path, selector)
                    .map_err(CommandError::into_message)?
                {
                    Some(remote) => Ok(remote.into()),
                    None => Err(unknown.into_command_error().into_message()),
                },
            }
        }
        Err(e) => Err(e.into_command_error().into_message()),
    }
}

/// Refuses `selector` when it names an agent of another host, for `what`: work that points at
/// this machine's commits, files and claims, which the other clone does not have. A message can
/// cross, and can say which branch to fetch.
pub(super) fn refuse_other_host(repo_path: &str, selector: &str, what: &str) -> Result<(), String> {
    let selector = selector.trim();
    if !selector.starts_with(agent_bus::remote::REMOTE_PREFIX) && !selector.contains('@') {
        return Ok(());
    }
    match resolve_send_target(repo_path, selector) {
        Ok(SendTarget { remote: Some(_), .. }) => Err(format!(
            "other_host: {what} cannot go to '{selector}', which is on another host: it refers to commits, files and claims that exist only here. Push the branch and send a message with waylode_agent_send instead"
        )),
        _ => Ok(()),
    }
}

/// Where the row of a post that may name nobody goes, and why it could not be handed over.
/// Unlike a send, a post is kept when its recipient is unknown: an agent that registers later
/// finds it on the bus.
pub(crate) struct Recipient {
    /// What the row stores: the peer id when the name is one peer's, else the name as given.
    pub(crate) stored: Option<String>,
    given: Option<String>,
    target: Result<Option<SendTarget>, String>,
}

pub(crate) fn recipient_of(repo_path: &str, to_agent: Option<&str>) -> Recipient {
    let given = to_agent.map(str::trim).filter(|s| !s.is_empty());
    let target = match given {
        None => Ok(None),
        Some(name) if agent_bus::is_group_selector(name) || split_groups::is_split_selector(name) => {
            Err(format!(
                "group_selector: '{name}' names a group and this call reaches one peer; waylode_agent_send reaches each member"
            ))
        }
        Some(name) => resolve_send_target(repo_path, name).map(Some),
    };
    let stored = match &target {
        Ok(Some(target)) => Some(target.peer_id.clone()),
        _ => given.map(str::to_string),
    };
    Recipient {
        stored,
        given: given.map(str::to_string),
        target,
    }
}

/// Hands a stored row to `recipient` and says what became of it. The answer always has the same
/// keys, so a post that reached nobody does not look like one that did.
pub(crate) fn deliver_to_recipient(
    repo_path: &str,
    recipient: &Recipient,
    message: &AgentBusMessage,
) -> Value {
    let not_deposited = |reason: &str, detail: &str| {
        json!({
            "deposited": false,
            "reason": reason,
            "detail": detail,
            "duplicate": false,
            "overflow_notice": false,
        })
    };
    let bus_only = |mailbox: Value, unresolved: Value| {
        notify_in_process_waiters();
        json!({
            "to_peer": Value::Null,
            "to_given": recipient.given,
            "liveness": Value::Null,
            "delivery_outcome": "bus_only",
            "mailbox": mailbox,
            "unresolved_target": unresolved,
        })
    };
    match &recipient.target {
        Ok(None) => bus_only(
            not_deposited(
                "no_recipient",
                "The message names no recipient, so it is on the bus for whoever reads it there; waylode_agent_send with to_peer='all' reaches every live peer.",
            ),
            Value::Null,
        ),
        Err(why) => bus_only(
            not_deposited(
                "unresolved_target",
                "The recipient names no peer that can be reached, so the message is on the bus only.",
            ),
            json!({
                "target": recipient.given,
                "reason": why.split_once(':').map_or("unresolved", |(code, _)| code),
                "detail": why,
            }),
        ),
        Ok(Some(target)) => {
            let root_repo = root_repo_of(repo_path);
            let sent = deliver_existing_bus_message_to_target(
                repo_path,
                &root_repo,
                target,
                message,
                message.hop.unwrap_or(1),
                message.max_hops.unwrap_or(agent_bus::DEFAULT_MAX_HOPS),
            );
            json!({
                "to_peer": target.peer_id,
                "to_given": recipient.given,
                "liveness": target.liveness,
                "delivery_outcome": sent["delivery_outcome"],
                "mailbox": sent["mailbox"],
                "unresolved_target": Value::Null,
            })
        }
    }
}

/// [`deliver_to_recipient`] for a row that already names its recipient.
pub(crate) fn deliver_posted_message(repo_path: &str, message: &AgentBusMessage) -> Value {
    let recipient = recipient_of(repo_path, message.to_agent.as_deref());
    deliver_to_recipient(repo_path, &recipient, message)
}

/// What whoever answered should know about it, when there is something.
pub(crate) fn answer_note(answer: &agent_bus::AskAnswer) -> Option<String> {
    if let Some(why) = &answer.incomplete {
        return Some(format!(
            "Not every agent that asked was answered: {}. The rest still wait, and answering again reaches just those.",
            why.message()
        ));
    }
    (!answer.open_ask).then(|| {
        "The thread has no open ask: it was answered or withdrawn before, or the thread_key names another thread. The answer is posted on it.".to_string()
    })
}

/// Delivers every row of an answer. The first row's outcome is the answer's own; `deliveries`
/// has each one when several agents had asked.
pub(crate) fn deliver_answer(repo_path: &str, answer: &agent_bus::AskAnswer) -> Value {
    let mut each: Vec<Value> = answer
        .messages
        .iter()
        .map(|message| deliver_posted_message(repo_path, message))
        .collect();
    let mut out = each.first().cloned().unwrap_or_else(|| json!({}));
    if let Some(note) = answer_note(answer) {
        out["note"] = json!(note);
    }
    out["open_ask"] = json!(answer.open_ask);
    for (row, message) in each.iter_mut().zip(&answer.messages) {
        row["msg_id"] = json!(message.msg_id);
    }
    out["deliveries"] = json!(each);
    out
}

/// Takes the withdrawn asks back from every mailbox they still wait in. A recipient that has
/// already read one is told of the withdrawal; one that has not never sees either.
pub(crate) fn retract_withdrawn_asks(repo_path: &str, done: &agent_bus::AskWithdrawal) -> Value {
    let receipts = agent_bus::get_delivery_receipts(repo_path, None, None).unwrap_or_default();
    let stored = agent_bus::list_stored_peers(repo_path).unwrap_or_default();
    let mailbox = Mailbox::at_default().ok();
    let mut taken_back = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut told: Vec<Value> = Vec::new();
    for ask in &done.withdrawn {
        // The one that went where the ask did.
        let Some(notice) = done.messages.iter().find(|m| m.to_agent == ask.to_agent) else {
            continue;
        };
        let id = ask
            .msg_id
            .clone()
            .unwrap_or_else(|| format!("msg-{}", ask.seq));
        let mut recipients: BTreeSet<String> = receipts
            .iter()
            .filter(|r| r.msg_id == id)
            .map(|r| r.recipient_peer.clone())
            .collect();
        recipients.extend(ask.to_agent.clone());
        for peer in recipients {
            if agent_bus::remote::is_remote_peer_id(&peer) {
                match agent_bus::remote::withdraw_from_outbox(repo_path, &id) {
                    Ok(Some(true)) => taken_back += 1,
                    Ok(None) => {}
                    // Already carried over: the withdrawal goes the same way.
                    Ok(Some(false)) => told.push(deliver_to_recipient(
                        repo_path,
                        &recipient_of(repo_path, Some(&peer)),
                        notice,
                    )),
                    Err(e) => errors.push(format!("{peer}: {}", e.into_message())),
                }
                continue;
            }
            let receipt = receipts
                .iter()
                .find(|r| r.msg_id == id && r.recipient_peer == peer);
            // An agent keeps its record when its session changes (after `/clear`, say), and a copy
            // left for the earlier session stays in that one's mailbox.
            let mut sessions: BTreeSet<String> = receipt
                .map(|r| r.mailbox_sessions.iter().cloned().collect())
                .unwrap_or_default();
            sessions.extend(status_recipient_session(&peer, &stored));
            if let (Some(mb), false) = (&mailbox, sessions.is_empty()) {
                let mut taken = false;
                let mut claimed = false;
                let mut failed = false;
                for sid in &sessions {
                    match mb.withdraw_pending(sid, &id) {
                        Ok(true) => {
                            taken = true;
                            taken_back += 1;
                        }
                        Ok(false) => {
                            claimed |=
                                mb.status(sid, &id) == crate::agent_mailbox::Delivery::Claimed;
                        }
                        Err(e) => {
                            failed = true;
                            errors.push(format!("{peer}: {e}"));
                        }
                    }
                }
                // Read from a mailbox, or handed over by the app without one. The mailbox forgets
                // a read copy long before its receipt does.
                let shown = claimed
                    || receipt.is_some_and(|r| {
                        r.read_at_ms.is_some()
                            || (!taken
                                && !failed
                                && !r.mailbox_deposited
                                && !matches!(
                                    r.delivery_outcome.as_str(),
                                    "bus_only" | "paused_hop_limit"
                                ))
                    });
                if !shown {
                    continue;
                }
                told.push(deliver_to_recipient(
                    repo_path,
                    &recipient_of(repo_path, Some(&peer)),
                    notice,
                ));
            }
        }
    }
    notify_in_process_waiters();
    let outcome = if !told.is_empty() {
        told[0]["delivery_outcome"].clone()
    } else {
        json!("bus_only")
    };
    let mut out = json!({
        "withdrawn_msg_ids": done.withdrawn.iter().map(|ask| ask.msg_id.clone()).collect::<Vec<_>>(),
        "undelivered_copies_removed": taken_back,
        "deliveries": told,
        "delivery_outcome": outcome,
        "mailbox_error": (!errors.is_empty()).then(|| errors.join("; ")),
    });
    if let Some(why) = &done.incomplete {
        out["note"] = json!(format!(
            "Not every copy of the ask was taken back: {}. The rest are still open, and withdrawing again reaches just those.",
            why.message()
        ));
    }
    out
}

fn root_repo_of(repo_path: &str) -> String {
    crate::engine::git_cli::find_git_root(Path::new(repo_path))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo_path.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn deliver_existing_bus_message_to_target(
    repo_path: &str,
    root_repo: &str,
    target: &SendTarget,
    message: &AgentBusMessage,
    hop: u32,
    max_hops: u32,
) -> Value {
    let hop = message.hop.unwrap_or(hop);
    let max_hops = message.max_hops.unwrap_or(max_hops);
    let msg_id = message
        .msg_id
        .clone()
        .unwrap_or_else(|| format!("msg-{}", message.seq));

    if let Some(remote) = &target.remote {
        return queue_for_other_host(repo_path, target, remote, message, &msg_id, hop, max_hops);
    }

    let sender_provider = message
        .from_agent
        .split_once(':')
        .map(|(p, _)| p.to_string())
        .unwrap_or_else(|| "peer".to_string());

    let (preview, truncated_in_mailbox) =
        crate::agent_mailbox::preview_for_mailbox(&message.body, &msg_id);
    let provenance = EnvelopeProvenance::PeerAgent {
        msg_id: msg_id.clone(),
        from_peer: message.from_agent.clone(),
        provider: sender_provider,
        branch: message.branch.clone().unwrap_or_default(),
        thread_key: message.thread_key.clone().unwrap_or_default(),
        hop,
        max_hops,
        truncated_in_bus: truncated_in_mailbox,
        withdrawal: matches!(message.kind.as_str(), "withdraw" | "withdrawn"),
        labels: agent_bus::MessageLabels::on(message),
        repo_root: root_repo.to_string(),
        to_provider: agent_bus::mailbox_addressee(
            root_repo,
            &target.peer_id,
            target.session_id.as_deref(),
        ),
    };
    let at_limit = hop >= max_hops;
    // A message at the limit is the last turn of the thread. A reply to it is past the limit and
    // stays on the bus: deposited, it would be shown to a peer that is mid-turn, which would answer
    // it in turn, and two such peers would keep the thread going with no wake involved.
    let past_limit = hop > max_hops;
    let delivery_key = (
        root_repo.to_string(),
        target.peer_id.clone(),
        msg_id.clone(),
        message.seq,
    );
    let cached_outcome = if at_limit {
        None
    } else {
        delivered_outcome(&delivery_key)
    };
    let already_read = message.read_by.contains(&target.peer_id);
    // A message exactly at its limit is deposited like any other, so the recipient's peer-inbox
    // hook shows it at its next boundary. Only the auto-wake is withheld: no continuation or
    // wake follows a delivery at the limit (`hooks::deliver::wake_filter`), and no desktop
    // delivery is attempted below. Past the limit nothing is deposited at all.
    let mailbox = if past_limit {
        json!({
            "deposited": false,
            "reason": "hop_limit",
            "detail": "This message is past the thread's hop limit, so it is on the bus only: the thread is paused. A person, or a new thread, resumes it; the recipient can still read it with waylode_agent_inbox.",
            "duplicate": false,
            "overflow_notice": false,
        })
    } else if cached_outcome.is_some() || already_read {
        json!({
            "deposited": false,
            "reason": "already_delivered",
            "detail": "An earlier delivery of this exact message succeeded (or its recipient has read it), so a retry does not deposit it again.",
            "duplicate": true,
            "overflow_notice": false,
        })
    } else {
        deposit_into_mailbox(target.session_id.as_deref(), &msg_id, &preview, provenance)
    };
    let deposited = mailbox["deposited"].as_bool().unwrap_or(false);

    notify_in_process_waiters();

    let mut replayed = false;
    let mut already_delivered = false;
    let desktop_outcome = if let Some(prior) = cached_outcome {
        replayed = true;
        Some(prior)
    } else if already_read {
        already_delivered = true;
        None
    } else if !at_limit && target.liveness == "live" {
        let outcome = match reach_desktop_agent_deliver(
            root_repo,
            &target.peer_id,
            &msg_id,
            None,
            None,
            None,
            None,
            None,
        ) {
            Some(Ok(reply)) => {
                let independent = matches!(reply["channel"].as_str(), Some("managed" | "banner"));
                (independent || deposited).then(|| {
                    reply["delivery_outcome"]
                        .as_str()
                        .unwrap_or("queued_for_hook_boundary")
                        .to_string()
                })
            }
            _ => None,
        };
        if let Some(ref done) = outcome {
            remember_delivered(delivery_key.clone(), done.clone());
        }
        outcome
    } else {
        None
    };
    let delivery_outcome = if at_limit {
        "paused_hop_limit".to_string()
    } else if already_delivered {
        "already_delivered".to_string()
    } else if let Some(outcome) = desktop_outcome {
        outcome
    } else if !deposited {
        "bus_only".to_string()
    } else if target.liveness != "live" {
        deposit_outcome_for_liveness(&target.liveness).to_string()
    } else {
        let listening = target
            .session_id
            .as_deref()
            .and_then(|sid| {
                Mailbox::at_default()
                    .ok()
                    .map(|mb| mb.listening(sid, SystemTime::now()))
            })
            .unwrap_or(false);
        if listening {
            "woken_immediately".to_string()
        } else {
            "queued_for_hook_boundary".to_string()
        }
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let _ = agent_bus::record_delivery_receipt(
        repo_path,
        PeerDeliveryReceipt {
            msg_id: msg_id.clone(),
            recipient_peer: target.peer_id.clone(),
            delivery_outcome: delivery_outcome.clone(),
            mailbox_deposited: deposited,
            mailbox_sessions: target
                .session_id
                .as_deref()
                .filter(|_| deposited)
                .and_then(|sid| provider_session_key(sid, None))
                .into_iter()
                .collect(),
            delivered_at_ms: Some(now_ms),
            read_at_ms: None,
            read_by: None,
            updated_at_ms: now_ms,
        },
    );

    json!({
        "ok": true,
        "repo_path": repo_path,
        "msg_id": msg_id,
        "from_peer": message.from_agent,
        "to_peer": target.peer_id,
        "job_id": message.job_id,
        "liveness": target.liveness,
        "delivery_outcome": delivery_outcome,
        "replayed": replayed,
        "hop": hop,
        "max_hops": max_hops,
        "auto_wake_suppressed": at_limit,
        "truncated_in_mailbox": truncated_in_mailbox,
        "mailbox": mailbox,
        "message": message,
    })
}

/// The delivery of a message to an agent of another host: it waits in this clone's outbox, and the
/// answer has the keys every other delivery has. Nothing here says it was delivered, because
/// nothing here can know; `waylode_agent_status` says what the other host reported since.
fn queue_for_other_host(
    repo_path: &str,
    target: &SendTarget,
    remote: &agent_bus::remote::RemoteTarget,
    message: &AgentBusMessage,
    msg_id: &str,
    hop: u32,
    max_hops: u32,
) -> Value {
    let place = remote.host_label.as_deref().unwrap_or(&remote.host_id);
    let (outcome, reason, detail, duplicate) = if hop > max_hops {
        (
            "paused_hop_limit".to_string(),
            "hop_limit".to_string(),
            "This message is past the thread's hop limit, so it is on this bus only: the thread is paused. A person, or a new thread, resumes it.".to_string(),
            false,
        )
    } else {
        match agent_bus::remote::queue_for_export(
            repo_path,
            remote,
            message,
            target.in_reply_to.as_deref(),
        ) {
            Ok(held) => {
                let repeat = held.delivery_outcome != "queued_for_export";
                let detail = match held.delivery_outcome.as_str() {
                    "refused_by_host" => format!(
                        "Host '{place}' refused this message: {}. It is not sent again; send another with a new msg_id.",
                        held.reason.as_deref().unwrap_or("it gave no reason")
                    ),
                    "export_unanswered" => format!(
                        "Host '{place}' never answered for this message, and it is no longer offered; send another with a new msg_id."
                    ),
                    _ => format!(
                        "The agent is on host '{place}'. The message waits here until a person runs `wl a2a export --to {place}` and imports the packet there; waylode_agent_status says when it was exported, received and read. `wl` may not be on PATH: it is in Waylode.app/Contents/MacOS on macOS and in Waylode's install folder on Windows."
                    ),
                };
                (
                    held.delivery_outcome,
                    "other_host".to_string(),
                    detail,
                    repeat,
                )
            }
            Err(e) => {
                let why = e.into_message();
                (
                    "bus_only".to_string(),
                    why.split_once(':')
                        .map_or("failed", |(code, _)| code)
                        .to_string(),
                    why,
                    false,
                )
            }
        }
    };
    notify_in_process_waiters();
    json!({
        "ok": true,
        "repo_path": repo_path,
        "msg_id": msg_id,
        "from_peer": message.from_agent,
        "to_peer": target.peer_id,
        "job_id": message.job_id,
        "liveness": target.liveness,
        "remote_host": {
            "host_id": remote.host_id,
            "host_label": remote.host_label,
            "last_seen_ms": remote.last_seen_ms,
            "stale": remote.liveness == "remote_stale",
        },
        "delivery_outcome": outcome,
        "replayed": duplicate,
        "hop": hop,
        "max_hops": max_hops,
        "auto_wake_suppressed": true,
        "truncated_in_mailbox": false,
        "mailbox": {
            "deposited": false,
            "reason": reason,
            "detail": detail,
            "duplicate": duplicate,
            "overflow_notice": false,
        },
        "message": message,
    })
}

/// What every copy of one send has in common.
struct Outgoing<'a> {
    repo_path: &'a str,
    root_repo: &'a str,
    from_peer: &'a str,
    body: &'a str,
    kind: &'a str,
    thread_key: Option<&'a str>,
    in_reply_to: Option<&'a str>,
    hop: u32,
    max_hops: u32,
    labels: agent_bus::MessageLabels,
    change_brief: Option<ChangeBrief>,
    /// What marks the copies of a send to several peers as one ([`send_id_of`]).
    send_id: Option<String>,
}

impl Outgoing<'_> {
    /// Stores one row of the send: to `to_peer`, or to everyone when there is none.
    fn post(
        &self,
        to_peer: Option<&str>,
        branch: Option<&str>,
        msg_id: Option<&str>,
    ) -> Result<AgentBusMessage, String> {
        // An MCP caller is always an agent: it is never the person using GitPulse, whatever
        // `from_peer` says. The post refuses the names reserved for a person.
        agent_bus::post_message_with_brief(
            self.repo_path,
            agent_bus::MessageOrigin::Agent,
            self.from_peer,
            to_peer,
            self.thread_key,
            self.kind,
            self.body,
            branch,
            msg_id,
            self.in_reply_to,
            self.hop,
            self.max_hops,
            self.labels.clone(),
            self.change_brief.clone(),
            self.send_id.as_deref(),
        )
        .map_err(CommandError::into_message)
    }

    fn deliver(&self, mut target: SendTarget, msg_id: Option<&str>) -> Result<Value, String> {
        target.in_reply_to = self.in_reply_to.map(str::to_string);
        let message = self.post(Some(&target.peer_id), target.branch.as_deref(), msg_id)?;
        Ok(deliver_existing_bus_message_to_target(
            self.repo_path,
            self.root_repo,
            &target,
            &message,
            self.hop,
            self.max_hops,
        ))
    }
}

/// Whether one copy of a send reached its peer: its mailbox took it, now or on an earlier try,
/// or the app handed it over itself. A copy that is only on the bus is one nobody is told of, and
/// one for another host has reached its agent only once that host says it was read.
fn reached(delivery: &Value) -> bool {
    if delivery["remote_host"].is_object() {
        return delivery["delivery_outcome"] == "read_by_remote";
    }
    delivery["mailbox"]["deposited"] == true
        || delivery["mailbox"]["reason"] == "already_delivered"
        || !matches!(
            delivery["delivery_outcome"].as_str(),
            None | Some("bus_only" | "paused_hop_limit")
        )
}

/// The id the copies of one send to several peers share: a group and, after a dot, this call. A
/// repeat of the send (the same `msg_id`, thread and text) has the same group, so a copy that
/// could not be stored joins the others then. Only the copies of one call share a hop, so no
/// caller can repeat a `msg_id` to stay under the thread's limit.
fn send_id_of(from: &str, thread_key: Option<&str>, body: &str, msg_id: Option<&str>) -> String {
    static SENDS: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = SENDS.fetch_add(1, Ordering::Relaxed);
    let once = format!("{}-{nanos}-{n}", std::process::id());
    let send = match msg_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => json!({ "msg_id": id }),
        None => json!({ "once": once }),
    };
    let whole = json!([from, thread_key, body, send]).to_string();
    let mut group = crate::agent_mailbox::text_sha256_hex(&whole);
    group.truncate(32);
    let mut call = crate::agent_mailbox::text_sha256_hex(&once);
    call.truncate(16);
    format!("{group}.{call}")
}

fn fanout_msg_id(base: Option<&str>, target_peer: &str) -> Option<String> {
    let base = base.map(str::trim).filter(|s| !s.is_empty())?;
    let mut hasher = Sha256::new();
    hasher.update(target_peer.as_bytes());
    let digest = hasher.finalize();
    let suffix = format!(
        "-{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let max_prefix = 64usize.saturating_sub(suffix.len());
    let prefix: String = base.chars().take(max_prefix).collect();
    Some(format!("{prefix}{suffix}"))
}

/// What a deposit to a peer that is not live reports, whichever side (the MCP handler or the
/// desktop dispatcher) answers: a resumable conversation needs resuming, an IDE conversation
/// nobody is in right now reads the deposit on its next human turn, and anything else reads it
/// at its next hook boundary. A session that has ended has none, not even while its process goes
/// on with another: its mailbox is read when it is resumed, or by an agent that asks for it.
pub(crate) fn deposit_outcome_for_liveness(liveness: &str) -> &'static str {
    match liveness {
        "resumable" | "exited" => "requires_resume",
        "dormant" => "queued_for_next_turn",
        _ => "queued_for_hook_boundary",
    }
}

/// D3: a caller may not act as a peer that is bound to a session unless it can prove it is that
/// session: its agent ancestor process is the one the peer is registered under (see
/// [`proven_caller_session`]; the caller's environment is not evidence). A caller that proves
/// it is a different session is refused whatever the peer's liveness. One that proves nothing is
/// refused as a *live* bound peer, and keeps access to a peer that is exited, unbound or owned by
/// this very process (the desktop app acting for its own peers). It is the same check for a send,
/// a handoff offer, an update and a result.
fn refuse_spoofed_sender(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
    from_clean: &str,
) -> Result<(), String> {
    let from_uuid = from_clean
        .rsplit_once(':')
        .map(|(_, tail)| tail)
        .unwrap_or(from_clean);
    let from_uuid = crate::workbench::terminal_command::is_canonical_uuid(from_uuid)
        .then(|| from_uuid.to_ascii_lowercase());
    let proven_sid = proven_caller_session(caller, reconciled);

    // One peer's own name, against a role that several may hold. The peer registered under exactly
    // this id is who the caller would act as, whatever another one says it answers to.
    let exact = reconciled.iter().any(|p| p.record.peer_id == from_clean);
    let named = |p: &agent_bus::ReconciledPeer| {
        if exact {
            return p.record.peer_id == from_clean;
        }
        answers_to_name(&p.record, from_clean)
            || (from_uuid.is_some()
                && p.record
                    .provider_session_id
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    == from_uuid)
    };
    let own_name = reconciled.iter().any(named);
    let in_role =
        |p: &agent_bus::ReconciledPeer| !own_name && p.record.role.as_deref() == Some(from_clean);
    // A caller proven to hold the role acts in it; the others who hold it do not make that
    // false. A name stays one peer's, whoever holds it as a role.
    let caller_in_role = reconciled.iter().any(|p| {
        in_role(p)
            && (caller_is_running_peer(caller, p)
                || (proven_sid.is_some() && p.record.provider_session_id == proven_sid))
    });

    for claimed_sender in reconciled
        .iter()
        .filter(|p| named(p) || (in_role(p) && !caller_in_role))
    {
        let Some(ref bound_sid) = claimed_sender.record.provider_session_id else {
            continue;
        };
        // "unknown" is not live here: a healthy peer reads as unknown when the session scan
        // fails, and refusing it would lock an agent out of its own lane and inbox.
        let live = claimed_sender.is_running();
        if live && caller_is_peer_process(caller, claimed_sender) {
            continue;
        }
        if let Some(ref sid) = proven_sid {
            if sid.eq_ignore_ascii_case(bound_sid) {
                continue;
            }
            return Err(format!(
                "sender_spoof_refused: caller session '{sid}' cannot send as peer '{}' bound to session '{bound_sid}'",
                claimed_sender.record.peer_id
            ));
        }
        if live && claimed_sender.record.pid != Some(std::process::id()) {
            return Err(format!(
                "sender_spoof_refused: the caller presents no process identity matching peer '{}', a live session bound to '{bound_sid}' (an environment session or terminal id is not identity evidence)",
                claimed_sender.record.peer_id
            ));
        }
    }
    Ok(())
}

/// [`refuse_spoofed_sender`] for MCP coordination write handlers that do not go through
/// `waylode_agent_send` (handoff tools, claim transfers, lane/inbox writes, kickoffs, and
/// deregistration).
pub(super) fn require_caller_is(repo_path: &str, from_peer: &str) -> Result<(), String> {
    let caller = resolve_caller_identity();
    let reconciled =
        agent_bus::list_reconciled_peers(repo_path).map_err(CommandError::into_message)?;
    refuse_spoofed_sender(&caller, &reconciled, from_peer.trim())
}

/// Who a call acts as: the peer its name stands for, and what that peer calls itself.
///
/// A message or handoff keeps the peer id and not the word the caller used for itself. A role is
/// shared, so a row from "reviewer" would hide one reviewer's message from the other, and a
/// reply to it could go to either.
#[derive(Debug, Clone)]
pub(super) struct Actor {
    pub(super) peer_id: String,
    pub(super) labels: agent_bus::MessageLabels,
    /// The checkout the peer is registered in.
    pub(super) worktree_path: Option<String>,
}

/// The peer `name` stands for, once [`refuse_spoofed_sender`] has let the caller use it: the
/// holder of that id or callsign, or, for a role, the peer the caller is proven to be. A name
/// that stands for no peer it can be tied to stays as it was given.
fn actor_among(caller: &CallerIdentity, reconciled: &[ReconciledPeer], name: &str) -> Actor {
    let proven_sid = proven_caller_session(caller, reconciled);
    let is_caller = |p: &ReconciledPeer| {
        caller_is_running_peer(caller, p)
            || (proven_sid.is_some() && p.record.provider_session_id == proven_sid)
    };
    let peer = reconciled
        .iter()
        .find(|p| p.record.peer_id == name)
        .or_else(|| {
            // A process can hold several sessions, and an id one of them shares (a terminal)
            // is the caller's own first.
            let mut named = reconciled
                .iter()
                .filter(|p| answers_to_name(&p.record, name));
            let first = named.next()?;
            if is_caller(first) {
                Some(first)
            } else {
                named.find(|p| is_caller(p)).or(Some(first))
            }
        })
        .or_else(|| {
            reconciled
                .iter()
                .find(|p| p.record.role.as_deref() == Some(name) && is_caller(p))
        });
    match peer {
        Some(p) => Actor {
            peer_id: p.record.peer_id.clone(),
            labels: agent_bus::MessageLabels::of(&p.record),
            worktree_path: Some(p.record.worktree_path.clone()).filter(|w| !w.trim().is_empty()),
        },
        None => Actor {
            peer_id: name.to_string(),
            labels: agent_bus::MessageLabels::default(),
            worktree_path: None,
        },
    }
}

/// [`require_caller_is`], and who the call then acts as.
pub(super) fn require_actor(repo_path: &str, name: &str) -> Result<Actor, String> {
    let caller = resolve_caller_identity();
    let reconciled =
        agent_bus::list_reconciled_peers(repo_path).map_err(CommandError::into_message)?;
    let name = name.trim();
    refuse_spoofed_sender(&caller, &reconciled, name)?;
    agent_bus::require_agent_sender(name).map_err(CommandError::into_message)?;
    Ok(actor_among(&caller, &reconciled, name))
}

/// [`require_caller_is`] for a call that makes, moves or drops claims.
///
/// A role is a name any peer may give itself, so holding one lets a peer speak in it and
/// nothing more: claims made under a role belong to the session that made them. While another
/// running peer holds the role too, only that session may touch them; a claim from before
/// sessions were recorded, or one not made yet, is then nobody's, and each uses its own
/// peer id. Returns the caller's session when `agent_id` is a role or callsign it holds, to
/// record with a new claim: a handoff names its offerer by peer id, and the session is what
/// ties claims made under another name to that peer.
pub(super) fn require_claims_owner(
    repo_path: &str,
    agent_id: &str,
) -> Result<Option<String>, String> {
    let caller = resolve_caller_identity();
    let reconciled =
        agent_bus::list_reconciled_peers(repo_path).map_err(CommandError::into_message)?;
    let name = agent_id.trim();
    refuse_spoofed_sender(&caller, &reconciled, name)?;
    let own = caller_sessions(&caller, &reconciled);
    let is_mine = |session: &Option<String>| session.as_ref().is_some_and(|s| own.contains(s));
    // As in `refuse_spoofed_sender`: the app's own peers are the caller's while nothing
    // shows it to be another session.
    let foreign = |p: &agent_bus::ReconciledPeer| {
        p.is_running()
            && p.record.provider_session_id.is_some()
            && !is_mine(&p.record.provider_session_id)
            && !caller_is_peer_process(&caller, p)
            && !(own.is_empty() && p.record.pid == Some(std::process::id()))
    };
    let in_role = |p: &agent_bus::ReconciledPeer| p.record.role.as_deref() == Some(name);
    let owner = agent_bus::list_lanes(repo_path)
        .map_err(CommandError::into_message)?
        .into_iter()
        .find(|lane| lane.agent_id == name)
        .and_then(|lane| lane.session_id);
    let own_claim = is_mine(&owner);
    let owned_by_another = owner.is_some()
        && reconciled
            .iter()
            .any(|p| foreign(p) && p.record.provider_session_id == owner);
    let shared = reconciled.iter().any(|p| in_role(p) && foreign(p));
    if !own_claim && (owned_by_another || shared) {
        return Err(format!(
            "role_claims_refused: another running peer holds '{name}' too, and a shared role does not share its claims; claim, release and transfer under your own peer_id"
        ));
    }
    Ok(reconciled
        .iter()
        .find(|p| {
            (in_role(p) || answers_to_callsign(&p.record, name))
                && is_mine(&p.record.provider_session_id)
        })
        .and_then(|p| p.record.provider_session_id.clone()))
}

/// Refuses to give `agent_id` new claims in place of ones a running peer other than the caller
/// holds. A kickoff writes the claims of the agent it names, and a claim replaces the one
/// before it, so this is [`require_claims_owner`] for a name the caller does not speak as.
/// The claims of a session that has ended are nobody's, except where `/clear` or `/resume` ended
/// it: its agent goes on in the same process.
pub(super) fn refuse_replacing_claims(repo_path: &str, agent_id: &str) -> Result<(), String> {
    let name = agent_id.trim();
    let Some(held) = agent_bus::list_lanes(repo_path)
        .map_err(CommandError::into_message)?
        .into_iter()
        .find(|lane| lane.agent_id == name)
        .filter(|lane| !lane.claimed_files.is_empty() || !lane.claimed_symbols.is_empty())
    else {
        return Ok(());
    };
    let caller = resolve_caller_identity();
    let reconciled =
        agent_bus::list_reconciled_peers(repo_path).map_err(CommandError::into_message)?;
    let own = caller_sessions(&caller, &reconciled);
    let is_mine = |session: &Option<String>| session.as_ref().is_some_and(|s| own.contains(s));
    if is_mine(&held.session_id) {
        return Ok(());
    }
    let holds = |p: &agent_bus::ReconciledPeer| match &held.session_id {
        Some(session) => p.record.provider_session_id.as_ref() == Some(session),
        None => {
            p.record.peer_id == name
                || p.record.role.as_deref() == Some(name)
                || answers_to_callsign(&p.record, name)
        }
    };
    let holder = reconciled.iter().find(|p| {
        (p.is_running() || p.liveness == "unknown")
            && !caller_is_peer_process(&caller, p)
            && !is_mine(&p.record.provider_session_id)
            && holds(p)
    });
    let release = || {
        format!("if it has ended, release them with waylode_worktree_release and agent_id \"{name}\", then kick off again")
    };
    let Some(peer) = holder else {
        // A process that never registered, or no longer is, is known by the claim alone.
        let registered = reconciled.iter().any(|p| p.record.pid == held.owner_pid);
        if let Some(pid) = held.owner_pid.filter(|pid| {
            !registered && caller.anc_pid != Some(*pid) && claim_process_may_run(&held, *pid)
        }) {
            return Err(format!(
                "claims_held: '{name}' already holds claims, and the process that made them, {pid}, may be running; a kickoff would replace them: {}",
                release()
            ));
        }
        return Ok(());
    };
    let (state, way_out) = if peer.liveness == "live" && !peer.is_leftover() {
        (
            "is running",
            "send it a message or a handoff, or kick off another agent".to_string(),
        )
    } else if peer.is_running() {
        return Err(claims_of_a_cleared_session(name, peer, &reconciled));
    } else {
        ("may be running", release())
    };
    Err(format!(
        "claims_held: '{name}' already holds claims, and the peer that made them, '{}', {state}; a kickoff would replace them: {way_out}",
        peer.record.peer_id
    ))
}

/// What a kickoff is told when `peer`, which made the claims under `name`, had its session ended by
/// `/clear` or `/resume`: a hook recorded that, or its process is seen to run another one. A message
/// to it would wait in a mailbox no hook reads: the agent is asked under the session it has now,
/// when that is one listed peer.
fn claims_of_a_cleared_session(
    name: &str,
    peer: &ReconciledPeer,
    reconciled: &[ReconciledPeer],
) -> String {
    let held_as = &peer.record.peer_id;
    let pid = peer.process().map(|(pid, _)| pid);
    let mut goes_on = reconciled
        .iter()
        .filter(|p| {
            p.liveness == "live"
                && !p.is_leftover()
                && p.record.provider_session_id.is_some()
                && p.process().map(|(pid, _)| pid) == pid
        })
        .map(|p| p.record.peer_id.as_str());
    // The name alone is enough where the session the agent has now is known.
    let (goes_on_as, who, with) = match (goes_on.next(), goes_on.next()) {
        (Some(now), None) => (format!("as '{now}'"), format!("ask '{now}'"), ""),
        _ => (
            "under no peer that can be named".to_string(),
            "have the agent, or the person at it, choose".to_string(),
            " and its current provider_session_id",
        ),
    };
    // Signing off drops the claims made under the same id, and a role's or callsign's stay.
    let free = if name == held_as {
        format!("free the name and its claims with waylode_agent_deregister and peer_id \"{name}\"")
    } else {
        format!("release them with waylode_worktree_release and agent_id \"{name}\"")
    };
    format!(
        "claims_held: '{name}' already holds claims, and a kickoff would replace them. The session of the peer that made them, '{held_as}', was cleared or left for another, and its process {} goes on {goes_on_as}: {who} to register with peer_id \"{held_as}\"{with} again and go on with them, or to {free}, or kick off another agent. Mail to '{held_as}' is not shown to it before it registers",
        pid.unwrap_or_default(),
    )
}

/// Whether the process a claim records may still be running.
fn claim_process_may_run(claim: &agent_bus::AgentLaneClaim, pid: u32) -> bool {
    use crate::workbench::process_birth::{recorded_liveness, running_since, stamp, Liveness};
    match claim.owner_proc_start_ns {
        Some(start) => !matches!(
            recorded_liveness(
                pid,
                start,
                claim.owner_proc_identity.as_deref(),
                &running_since
            ),
            Liveness::Gone
        ),
        None => stamp(pid).is_some(),
    }
}

/// Whether a kickoff already launched `agent_id` with the claims it holds: the kickoff's
/// message to it names the branch they are on. Its session may be starting without being
/// registered yet, so those claims are that launch's until a session registered under the name
/// since that message has ended. Claims it holds otherwise were handed to it, or left by a
/// session that [`refuse_replacing_claims`] found gone, and are for the next launch.
pub(super) fn claims_are_launched(repo_path: &str, agent_id: &str) -> Result<bool, String> {
    let name = agent_id.trim();
    let Some(held) = agent_bus::list_lanes(repo_path)
        .map_err(CommandError::into_message)?
        .into_iter()
        .find(|lane| lane.agent_id == name)
    else {
        return Ok(false);
    };
    let last_run = agent_bus::list_reconciled_peers(repo_path)
        .map_err(CommandError::into_message)?
        .iter()
        .filter(|p| {
            matches!(p.liveness.as_str(), "exited" | "resumable")
                && !p.is_running()
                && answers_to_name(&p.record, name)
        })
        .map(|p| p.record.updated_at_ms)
        .max();
    let page = agent_bus::read_thread_messages(repo_path, None, None, 0)
        .map_err(CommandError::into_message)?;
    let stored = agent_bus::list_stored_peers(repo_path).map_err(CommandError::into_message)?;
    Ok(page.messages.iter().any(|message| {
        message
            .to_agent
            .as_deref()
            .is_some_and(|to| is_addressee(&stored, to, name))
            && message.kind == "ask"
            && last_run.is_none_or(|ran| ran < message.created_at_ms)
            && message.branch.as_deref() == Some(held.branch.as_str())
            && message
                .thread_key
                .as_deref()
                .is_some_and(|key| key.starts_with(crate::engine::handoff::THREAD_PREFIX))
    }))
}

/// The claims a kickoff starts its agent with.
#[derive(Default)]
pub(super) struct KickoffClaims {
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    /// The claims the agent holds for another branch, or was handed and lost when it ended: they
    /// are not carried over.
    pub left: Option<LeftClaims>,
}

pub(super) struct LeftClaims {
    pub branch: String,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
}

/// What `agent_id` holds for a kickoff on `branch` that names no claims: it keeps what was
/// handed to the agent, or claimed for that branch, instead of replacing it with nothing. The
/// claims of an earlier task on another branch are not this one's.
pub(super) fn claims_for_kickoff(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
) -> Result<KickoffClaims, String> {
    let of_agent = |lanes: Vec<agent_bus::AgentLaneClaim>| {
        lanes
            .into_iter()
            .find(|lane| lane.agent_id == agent_id.trim())
    };
    let live = agent_bus::list_live_lanes(repo_path).map_err(CommandError::into_message)?;
    let Some(lane) = of_agent(live) else {
        // What was handed to an agent while it ran ended with it. Whoever handed it over still
        // takes it to be held.
        let left = of_agent(agent_bus::list_lanes(repo_path).map_err(CommandError::into_message)?)
            .filter(|lane| {
                !lane.handed_over_files.is_empty() || !lane.handed_over_symbols.is_empty()
            })
            .map(|lane| LeftClaims {
                branch: lane.branch,
                files: lane.handed_over_files,
                symbols: lane.handed_over_symbols,
            });
        return Ok(KickoffClaims {
            left,
            ..KickoffClaims::default()
        });
    };
    if lane.branch == branch.trim() {
        return Ok(KickoffClaims {
            files: lane.claimed_files,
            symbols: lane.claimed_symbols,
            left: None,
        });
    }
    let without = |mut claimed: Vec<String>, handed: &[String]| {
        claimed.retain(|c| !handed.contains(c));
        claimed
    };
    let left = LeftClaims {
        branch: lane.branch,
        files: without(lane.claimed_files, &lane.handed_over_files),
        symbols: without(lane.claimed_symbols, &lane.handed_over_symbols),
    };
    Ok(KickoffClaims {
        files: lane.handed_over_files,
        symbols: lane.handed_over_symbols,
        left: (!left.files.is_empty() || !left.symbols.is_empty()).then_some(left),
    })
}

/// Whether a kickoff stored for `to` was for `name`: that name, or the peer it stood for.
fn is_addressee(stored: &[PeerRecord], to: &str, name: &str) -> bool {
    to == name
        || stored
            .iter()
            .any(|p| p.peer_id == to && answers_to_name(p, name))
}

/// Whether the caller already made this very kickoff: the same agent, thread, task and branch,
/// with the same claims still held. Doing it again changes nothing, so nothing stands in its way.
/// `from_agents` are the caller's names, since earlier builds stored the one it gave.
pub(super) fn is_repeated_kickoff(
    repo_path: &str,
    thread_key: &str,
    task_id: &str,
    from_agents: [&str; 2],
    to_agent: &str,
    branch: &str,
    claims: (&[String], &[String]),
) -> Result<bool, String> {
    let sorted = |list: &[String]| {
        let mut list = list.to_vec();
        list.sort();
        list
    };
    let same_claims = agent_bus::list_lanes(repo_path)
        .map_err(CommandError::into_message)?
        .iter()
        .any(|lane| {
            lane.agent_id == to_agent.trim()
                && lane.branch == branch
                && sorted(&lane.claimed_files) == sorted(claims.0)
                && sorted(&lane.claimed_symbols) == sorted(claims.1)
        });
    if !same_claims {
        return Ok(false);
    }
    let page = agent_bus::read_thread_messages(repo_path, Some(thread_key), None, 0)
        .map_err(CommandError::into_message)?;
    let stored = agent_bus::list_stored_peers(repo_path).map_err(CommandError::into_message)?;
    // Two task keys could share a thread before their ids were told apart.
    let same_task = |body: &str| {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|body| body["task_id"].as_str().map(|id| id == task_id))
            .unwrap_or(true)
    };
    Ok(page.messages.iter().any(|message| {
        from_agents
            .iter()
            .any(|from| message.from_agent == from.trim())
            && message
                .to_agent
                .as_deref()
                .is_some_and(|to| is_addressee(&stored, to, to_agent.trim()))
            && message.kind == "ask"
            && message.branch.as_deref() == Some(branch)
            && same_task(&message.body)
    }))
}

/// Refuses `force_busy` on a terminal that another live agent session is running in:
/// `target`, or any terminal of the repository when `None`. Without force the desktop
/// already leaves a busy session alone, one that an agent is at work in included
/// (`terminal::orchestrate::close_repo_session`).
pub(crate) fn refuse_forced_close(repo_path: &str, target: Option<&str>) -> Result<(), String> {
    let caller = resolve_caller_identity();
    let listing = agent_bus::list_reconciled_peers_reporting(repo_path)
        .map_err(CommandError::into_message)?;
    let asked = |terminal: &str| target.is_none_or(|wanted| wanted == terminal);
    let held = listing.peers.iter().find(|p| {
        (p.record.provider_session_id.is_some() || p.seen.is_some())
            && matches!(p.liveness.as_str(), "live" | "unknown")
            && p.terminal().is_some_and(asked)
            && !caller_is_peer_process(&caller, p)
    });
    let held = held
        .and_then(|p| Some((p.record.peer_id.as_str(), p.terminal()?)))
        .or_else(|| {
            listing
                .second_processes
                .iter()
                .filter(|second| caller.anc_pid != Some(second.pid))
                .filter_map(|second| {
                    Some((
                        second.peer_id.as_str(),
                        second.terminal_session_id.as_deref()?,
                    ))
                })
                .find(|(_, terminal)| asked(terminal))
        });
    match held {
        Some((peer_id, terminal)) => Err(format!(
            "force_close_refused: agent '{peer_id}' is running in terminal session {terminal}; ask it to finish, or close it without force_busy once it is idle"
        )),
        None => Ok(()),
    }
}

/// What a send to several peers comes to. `delivered` counts the copies that reached a peer
/// ([`reached`]), `missed` the rest, of which `errors` were not stored at all: a copy that is on
/// the bus only is no delivery, so it never makes the whole read as one.
fn fanout_outcome(
    delivered: usize,
    missed: usize,
    errors: usize,
    all: &'static str,
) -> &'static str {
    match (delivered, missed) {
        (0, 0) => "delivery_failed",
        (_, 0) => all,
        (0, missed) if missed == errors => "delivery_failed",
        (0, _) => "bus_only",
        _ => "partial_delivery",
    }
}

pub(crate) fn handle_agent_send(a: super::AgentSendArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;

    let caller = resolve_caller_identity();
    let reconciled =
        agent_bus::list_reconciled_peers(&a.repo_path).map_err(CommandError::into_message)?;
    let from_clean = a.from_peer.trim();
    refuse_spoofed_sender(&caller, &reconciled, from_clean)?;
    agent_bus::require_agent_sender(from_clean).map_err(CommandError::into_message)?;
    let actor = actor_among(&caller, &reconciled, from_clean);

    let to_peer_opt = a
        .to_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let to_peers_opt = a.to_peers.as_ref();
    if to_peer_opt.is_none() && to_peers_opt.is_none() {
        return Err(
            "missing_target: provide either to_peer (peer selector or 'all') or to_peers"
                .to_string(),
        );
    }
    if to_peer_opt.is_some() && to_peers_opt.is_some() {
        return Err("ambiguous_target: pass either to_peer or to_peers, not both".to_string());
    }

    let handoff = if let Some(hid) = a
        .handoff_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let found = agent_bus::get_work_handoff(&a.repo_path, hid)
            .map_err(CommandError::into_message)?
            .ok_or_else(|| {
                let kicked_off = crate::engine::handoff::find_handoff_message(&a.repo_path, hid)
                    .is_ok_and(|ask| ask.is_some());
                if kicked_off {
                    format!(
                        "handoff_not_found: '{hid}' is a kickoff, which keeps no handoff record; pass thread_key '{}' instead",
                        crate::engine::handoff::thread_key(hid)
                    )
                } else {
                    format!("handoff_not_found: no work handoff named '{hid}'")
                }
            })?;
        Some((hid, found))
    } else {
        None
    };
    let handoff_thread_key = handoff
        .as_ref()
        .map(|(hid, found)| match found.thread_key.trim() {
            "" => format!("handoff-{hid}"),
            _ => found.thread_key.clone(),
        });

    // The message being answered is read first: it supplies the thread and the hop, and a
    // reply to a message that is not on the bus is refused instead of sent unthreaded.
    let answered = match a
        .in_reply_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            if !crate::agent_mailbox::valid_request_id(id) {
                return Err("in_reply_to must be 1 to 64 ASCII letters, digits, '-' or '_'".into());
            }
            let found = agent_bus::get_message_by_id(&a.repo_path, id)
                .map_err(CommandError::into_message)?;
            Some(found.ok_or_else(|| {
                format!(
                    "in_reply_to '{id}' names no message on the bus; it may have been evicted, so send without in_reply_to or name a retained msg_id"
                )
            })?)
        }
        None => None,
    };
    let thread_key: Option<String> = a
        .thread_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| answered.as_ref().and_then(|m| m.thread_key.clone()))
        .or(handoff_thread_key);

    let hop = agent_bus::MessageOrigin::Agent.effective_hop(a.hop.unwrap_or(1).max(1));
    let max_hops = a.max_hops.unwrap_or(agent_bus::DEFAULT_MAX_HOPS);
    let kind = a.kind.as_deref().unwrap_or("note");

    let root_repo = root_repo_of(&a.repo_path);

    // The job the message is about: the one named, else that of the message or handoff it is
    // about, else the one its sender is on.
    let mut labels = actor.labels.clone();
    labels.job_id = a
        .job_id
        .clone()
        .filter(|j| !j.trim().is_empty())
        .or_else(|| answered.as_ref().and_then(|m| m.job_id.clone()))
        .or_else(|| handoff.as_ref().and_then(|(_, h)| h.job()))
        .or(labels.job_id);
    let change_brief = if a.include_change_brief.unwrap_or(false) {
        Some(ChangeBrief::read(
            &a.repo_path,
            actor.worktree_path.as_deref(),
            &a.body,
        )?)
    } else {
        None
    };
    let mut send = Outgoing {
        repo_path: &a.repo_path,
        root_repo: &root_repo,
        from_peer: &actor.peer_id,
        body: &a.body,
        kind,
        thread_key: thread_key.as_deref(),
        in_reply_to: a.in_reply_to.as_deref(),
        hop,
        max_hops,
        labels,
        change_brief,
        send_id: None,
    };

    // `provider:`, `role:` and `job:` are prefixes only (peer ids such as `remote:<handle>`
    // contain colons), and fan out to every live peer in the group like `all` does to every
    // live peer.
    let class = to_peer_opt.and_then(agent_bus::selector_class_of);
    // `split:mine` fans out to the other panes of the caller's split group. It is matched before
    // the single-peer path, where it could otherwise name a role or branch of that spelling.
    let split_class = to_peer_opt.is_some_and(split_groups::is_split_selector);

    // Single peer path (exact legacy behavior & response shape).
    if let Some(selector) = to_peer_opt {
        if !selector.eq_ignore_ascii_case("all") && class.is_none() && !split_class {
            let target = resolve_send_target(&a.repo_path, selector)?;
            return send.deliver(target, a.msg_id.as_deref());
        }
    }

    // Canonical broadcast (`to_peer: "all"`) OR multi-peer fan-out (`to_peers`).
    let is_broadcast = to_peer_opt.is_some_and(|s| s.eq_ignore_ascii_case("all"));
    if !is_broadcast {
        send.send_id = Some(send_id_of(
            send.from_peer,
            send.thread_key,
            send.body,
            a.msg_id.as_deref(),
        ));
    }
    let mut deliveries: Vec<Value> = Vec::new();
    let mut delivered_count = 0usize;
    let mut failed_count = 0usize;
    // Copies that could not even be stored. The rest are on the bus, delivered or not.
    let mut error_count = 0usize;
    let mut first_success: Option<Value> = None;

    // The other panes of the caller's split that run no reachable agent, named in the answer.
    let mut split_unreachable: Option<Vec<String>> = None;
    if is_broadcast || class.is_some() || split_class {
        let chosen: Vec<ReconciledPeer> = match to_peer_opt
            .filter(|_| class.is_some() || split_class)
        {
            Some(_) if split_class => {
                let (tid, lookup) = caller_split(&a.repo_path, &reconciled);
                let tid = tid.unwrap_or_default();
                let chosen = split_groups::resolve_split_targets(
                    &lookup,
                    &tid,
                    &actor.peer_id,
                    &reconciled,
                )?;
                if let SplitLookup::InSplit { members, .. } = &lookup {
                    split_unreachable = Some(
                        split_groups::join_members(members, &tid, &reconciled)
                            .into_iter()
                            .filter(|m| !m.is_self && m.peers.is_empty())
                            .map(|m| m.terminal_session_id)
                            .collect(),
                    );
                }
                chosen
            }
            Some(selector) if matches!(class, Some(SelectorClass::Provider(_))) => {
                crate::engine::research_runtime::resolve_a2a_provider_class(
                    &a.repo_path,
                    &reconciled,
                    selector,
                    &actor.peer_id,
                    &a.body,
                )
                .map_err(|e| e.into_command_error().into_message())?
            }
            Some(selector) => agent_bus::resolve_peer_class(&reconciled, selector, &actor.peer_id)
                .map_err(|e| e.into_command_error().into_message())?,
            None => agent_bus::live_peers_except(&reconciled, &actor.peer_id),
        };
        let targets: Vec<SendTarget> = chosen.into_iter().map(SendTarget::from).collect();

        if is_broadcast {
            // Post ONE canonical `to_agent: None` broadcast row onto the bus so late joiners,
            // inbox readers, and bus history do not see N duplicate rows, then fan out mailbox
            // envelopes + desktop wakes + receipts to each live peer.
            let message = send.post(None, None, a.msg_id.as_deref())?;
            notify_in_process_waiters();
            let canonical_msg_id = message
                .msg_id
                .clone()
                .unwrap_or_else(|| format!("msg-{}", message.seq));

            if targets.is_empty() {
                return Ok(json!({
                    "ok": true,
                    "repo_path": a.repo_path,
                    "msg_id": canonical_msg_id,
                    "to_peer": "all",
                    "liveness": "broadcast",
                    "delivery_outcome": "bus_only",
                    "replayed": false,
                    "hop": message.hop.unwrap_or(hop),
                    "max_hops": message.max_hops.unwrap_or(max_hops),
                    "truncated_in_mailbox": false,
                    "mailbox": {
                        "deposited": false,
                        "reason": "no_live_peers",
                        "detail": "No other live peers were registered; broadcast recorded on the bus only.",
                        "duplicate": false,
                        "overflow_notice": false,
                    },
                    "message": message,
                    "broadcast": true,
                    "delivered_count": 0,
                    "failed_count": 0,
                    "deliveries": [],
                }));
            }

            for target in &targets {
                let res = deliver_existing_bus_message_to_target(
                    &a.repo_path,
                    &root_repo,
                    target,
                    &message,
                    hop,
                    max_hops,
                );
                if reached(&res) {
                    delivered_count += 1;
                    if first_success.is_none() {
                        first_success = Some(res.clone());
                    }
                } else {
                    failed_count += 1;
                }
                deliveries.push(res);
            }

            let summary_truncated = deliveries
                .iter()
                .any(|d| d["truncated_in_mailbox"].as_bool().unwrap_or(false));
            let summary_auto_wake_suppressed = deliveries
                .iter()
                .any(|d| d["auto_wake_suppressed"].as_bool().unwrap_or(false));
            let summary_mailbox = first_success
                .as_ref()
                .or(deliveries.first())
                .map(|v| v["mailbox"].clone())
                .unwrap_or_else(|| json!({"deposited": false}));
            return Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "msg_id": canonical_msg_id,
                "to_peer": "all",
                "liveness": "broadcast",
                "delivery_outcome": fanout_outcome(delivered_count, failed_count, 0, "broadcast_delivered"),
                "replayed": false,
                "hop": message.hop.unwrap_or(hop),
                "max_hops": message.max_hops.unwrap_or(max_hops),
                "auto_wake_suppressed": summary_auto_wake_suppressed,
                "truncated_in_mailbox": summary_truncated,
                "mailbox": summary_mailbox,
                "message": message,
                "broadcast": true,
                "delivered_count": delivered_count,
                "failed_count": failed_count,
                "deliveries": deliveries,
            }));
        }

        if targets.is_empty() {
            // Still record a broadcast row on the bus so late joiners or inbox readers see it.
            let message = send.post(None, None, a.msg_id.as_deref())?;
            notify_in_process_waiters();
            let msg_id = message
                .msg_id
                .clone()
                .unwrap_or_else(|| format!("msg-{}", message.seq));
            return Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "msg_id": msg_id,
                "to_peer": "all",
                "liveness": "broadcast",
                "delivery_outcome": "bus_only",
                "replayed": false,
                "hop": message.hop.unwrap_or(hop),
                "max_hops": message.max_hops.unwrap_or(max_hops),
                "truncated_in_mailbox": false,
                "mailbox": {
                    "deposited": false,
                    "reason": "no_live_peers",
                    "detail": "No other live peers were registered; broadcast recorded on the bus only.",
                    "duplicate": false,
                    "overflow_notice": false,
                },
                "message": message,
                "broadcast": true,
                "delivered_count": 0,
                "failed_count": 0,
                "deliveries": [],
            }));
        }

        for target in targets {
            let peer_name = target.peer_id.clone();
            let sub_msg_id = fanout_msg_id(a.msg_id.as_deref(), &target.peer_id);
            match send.deliver(target, sub_msg_id.as_deref()) {
                Ok(res) => {
                    if reached(&res) {
                        delivered_count += 1;
                        if first_success.is_none() {
                            first_success = Some(res.clone());
                        }
                    } else {
                        failed_count += 1;
                    }
                    deliveries.push(res);
                }
                Err(err) => {
                    failed_count += 1;
                    error_count += 1;
                    deliveries.push(json!({
                        "ok": false,
                        "to_peer": peer_name,
                        "error": err,
                    }));
                }
            }
        }
    } else {
        let raw_list = to_peers_opt.unwrap();
        let mut unique_selectors: Vec<String> = Vec::new();
        let mut seen = BTreeSet::new();
        for item in raw_list {
            let trimmed = item.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique_selectors.push(trimmed.to_string());
            }
        }
        if unique_selectors.is_empty() {
            return Err("to_peers must contain at least one non-empty peer selector".to_string());
        }
        for selector in unique_selectors {
            let res = resolve_send_target(&a.repo_path, &selector).and_then(|target| {
                let sub_msg_id = fanout_msg_id(a.msg_id.as_deref(), &target.peer_id);
                send.deliver(target, sub_msg_id.as_deref())
            });
            match res {
                Ok(val) => {
                    if reached(&val) {
                        delivered_count += 1;
                        if first_success.is_none() {
                            first_success = Some(val.clone());
                        }
                    } else {
                        failed_count += 1;
                    }
                    deliveries.push(val);
                }
                Err(err) => {
                    failed_count += 1;
                    error_count += 1;
                    deliveries.push(json!({
                        "ok": false,
                        "to_peer": selector,
                        "error": err,
                    }));
                }
            }
        }
    }

    let summary_target = if is_broadcast {
        "all".to_string()
    } else if split_class {
        split_groups::SPLIT_SELECTOR.to_string()
    } else if let Some(class) = &class {
        match class {
            SelectorClass::Provider(provider) => format!("provider:{provider}"),
            SelectorClass::Role(role) => format!("role:{role}"),
            SelectorClass::Job(job) => format!("job:{job}"),
        }
    } else {
        format!("peers:{}", deliveries.len() - error_count)
    };
    // A send that reached nobody still has rows on the bus: the first of those speaks for it.
    let first_success = first_success.or_else(|| {
        deliveries
            .iter()
            .find(|d| d["message"].is_object())
            .cloned()
    });
    let summary_msg_id = first_success
        .as_ref()
        .and_then(|v| v["msg_id"].as_str())
        .map(str::to_string)
        .or_else(|| a.msg_id.clone())
        .unwrap_or_else(|| "fanout".to_string());
    let summary_hop = first_success
        .as_ref()
        .and_then(|v| v["hop"].as_u64())
        .map(|h| h as u32)
        .unwrap_or(hop);
    let summary_max_hops = first_success
        .as_ref()
        .and_then(|v| v["max_hops"].as_u64())
        .map(|h| h as u32)
        .unwrap_or(max_hops);
    let summary_auto_wake_suppressed = deliveries
        .iter()
        .any(|d| d["auto_wake_suppressed"].as_bool().unwrap_or(false));
    let summary_truncated = deliveries
        .iter()
        .any(|d| d["truncated_in_mailbox"].as_bool().unwrap_or(false));
    let summary_message = first_success
        .as_ref()
        .map(|v| v["message"].clone())
        .unwrap_or_else(|| json!({}));
    let summary_mailbox = first_success
        .as_ref()
        .map(|v| v["mailbox"].clone())
        .unwrap_or_else(|| {
            json!({
                "deposited": false,
                "reason": "failed",
                "detail": "No target peer accepted delivery.",
                "duplicate": false,
                "overflow_notice": false,
            })
        });
    // Copies in the outbox, for hosts that have not answered. They reached nobody yet, and are
    // not lost either. One its host refused, or never answered for, is sent no more.
    let queued_count = deliveries
        .iter()
        .filter(|d| d["remote_host"].is_object() && d["mailbox"]["reason"] == "other_host")
        .filter(|d| !reached(d))
        .filter(|d| {
            !matches!(
                d["delivery_outcome"].as_str(),
                Some("refused_by_host" | "export_unanswered")
            )
        })
        .count();
    let failed_count = failed_count.saturating_sub(queued_count);
    let summary_outcome = match (delivered_count, queued_count, failed_count) {
        (0, 1.., 0) => "queued_for_export",
        (_, 1.., _) => "partial_delivery",
        _ => fanout_outcome(
            delivered_count,
            failed_count,
            error_count,
            "fanout_delivered",
        ),
    };

    Ok(json!({
        "ok": error_count == 0 && !deliveries.is_empty(),
        "repo_path": a.repo_path,
        "msg_id": summary_msg_id,
        "to_peer": summary_target,
        "liveness": "fanout",
        "delivery_outcome": summary_outcome,
        "replayed": false,
        "hop": summary_hop,
        "max_hops": summary_max_hops,
        "auto_wake_suppressed": summary_auto_wake_suppressed,
        "truncated_in_mailbox": summary_truncated,
        "mailbox": summary_mailbox,
        "message": summary_message,
        "broadcast": false,
        "delivered_count": delivered_count,
        "queued_for_export_count": queued_count,
        "failed_count": failed_count,
        "deliveries": deliveries,
        "split_unreachable_panes": split_unreachable,
    }))
}

struct DedupedInboxResult {
    messages: Vec<AgentBusMessage>,
    /// Ids of the messages this clone holds no row of its own for and whose sender is another
    /// machine's: shown as untrusted, whatever name they carry.
    foreign_ids: BTreeSet<String>,
    latest_seq: u64,
    /// Where to resume by sequence number: the last bus seq this page returned when the page was
    /// cut (`has_more`), else `latest_seq`. Paging by `latest_seq` would skip the cut rows.
    next_since_seq: u64,
    /// Where to resume among envelopes the bus does not hold (a person's message, an evicted
    /// peer row, an evicted steward row, which keeps a stale bus_seq that is no cursor): the
    /// newest creation time this page returned, never past an envelope the page cut.
    mailbox_cursor_ms: u64,
    dropped_before_seq: u64,
    pinned_below_dropped_before_seq: Vec<u64>,
    has_more: bool,
    acked_count: usize,
    /// Why acknowledging failed, when it did. The messages were already collected, so a failed
    /// acknowledgement is reported beside them instead of discarding them.
    ack_error: Option<String>,
}

/// Who an inbox read is for, resolved from one peer listing: every spelling of the reader, its
/// canonical peer id and mailbox session, and every spelling of a `from_peer` filter. A wait
/// resolves it once, then polls only the bus file and the mailbox.
struct InboxReader {
    /// Every name mail for the reader may carry, its role included.
    aliases: BTreeSet<String>,
    /// The names that are the reader's alone. They tell which messages it wrote or read itself;
    /// a role would answer that for everyone who holds it.
    own: BTreeSet<String>,
    canonical_reader: String,
    session_id: Option<String>,
    /// Who runs the reader, where that is known.
    provider: Option<String>,
    from_aliases: Option<BTreeSet<String>>,
    /// Whether the caller may claim and acknowledge this reader's messages: the same identity
    /// evidence that guards a send, applied to the peer being read. `Err` carries the refusal.
    caller_may_acknowledge: Result<(), String>,
}

/// Claiming a mailbox entry or acknowledging a bus row is an action *as the reader*, so it is
/// held to the identity [`refuse_spoofed_sender`] holds a send to. A caller with no identity
/// evidence at all (a CLI call, the desktop app) is not refused, as for a send, unless the reader
/// is a live session bound to a provider session; one that is provably another session or
/// process is refused. The session check also covers a reader named only by
/// a session id that no registered peer carries, which the peer binding cannot see.
fn caller_may_acknowledge_reader(
    caller: &CallerIdentity,
    reconciled: &[agent_bus::ReconciledPeer],
    canonical_reader: &str,
    reader_session_id: Option<&str>,
) -> Result<(), String> {
    let refuse = |detail: String| {
        Err(format!(
            "reader_spoof_refused: the caller is not peer '{canonical_reader}' and may only peek at its inbox ({detail})"
        ))
    };
    let proven_sid = proven_caller_session(caller, reconciled);
    if let (Some(caller_sid), Some(reader_sid)) = (proven_sid.as_deref(), reader_session_id) {
        let own = own_claude_sessions(caller, reconciled);
        if !caller_sid.eq_ignore_ascii_case(reader_sid)
            && !own.iter().any(|sid| sid.eq_ignore_ascii_case(reader_sid))
        {
            return refuse(format!(
                "caller session '{caller_sid}' is not session '{reader_sid}'"
            ));
        }
    }
    refuse_spoofed_sender(caller, reconciled, canonical_reader).or_else(refuse)?;
    // A caller with no identity evidence at all is not provably another session, but it is not
    // provably the reader either. Where the reader is somebody's live, bound session, that
    // anonymity must not let it consume the session's messages: it may only peek. A reader with
    // no bound session or one that is not live (a person draining a dead session from a shell)
    // and a reader owned by this very process keep acknowledging.
    if proven_sid.is_some() {
        return Ok(());
    }
    let live_bound_reader = reconciled.iter().find(|p| {
        p.is_running()
            && p.record.provider_session_id.is_some()
            && p.record.pid != Some(std::process::id())
            && (p.record.peer_id == canonical_reader
                || p.record.role.as_deref() == Some(canonical_reader)
                || reader_session_id.is_some_and(|sid| {
                    p.record
                        .provider_session_id
                        .as_deref()
                        .is_some_and(|bound| bound.eq_ignore_ascii_case(sid))
                }))
    });
    match live_bound_reader {
        Some(reader) => refuse(format!(
            "the caller presents no session or process identity, and '{}' is a live session",
            reader.record.peer_id
        )),
        None => Ok(()),
    }
}

/// How far a message may be trusted, in the words its XML form uses: the one rule for every read.
/// `person` and `host_governor` rest on hop 0. On the bus only the app's own posts have it, and of
/// the envelopes the bus holds no row for, only a verified person's and the steward's keep it
/// ([`collect_deduped_peer_inbox`]).
fn trust_of(message: &AgentBusMessage, foreign_ids: &BTreeSet<String>) -> &'static str {
    let foreign = message
        .msg_id
        .as_ref()
        .is_some_and(|id| foreign_ids.contains(id));
    if foreign
        || message.remote.is_some()
        || message
            .from_agent
            .starts_with(agent_bus::remote::REMOTE_PREFIX)
    {
        "untrusted_teammate_agent"
    } else if message.hop != Some(0) {
        "unverified_peer_agent"
    } else if message.from_agent == agent_bus::STEWARD_SENDER {
        "host_governor"
    } else {
        "person"
    }
}

/// Messages as an answer shows them, each with a `trust` the body cannot imitate.
fn rows_with_trust(messages: &[AgentBusMessage], foreign_ids: &BTreeSet<String>) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            let mut row = json!(m);
            row["trust"] = json!(trust_of(m, foreign_ids));
            row
        })
        .collect()
}

/// Rows read from this clone's bus alone, where an imported one says so itself.
pub(super) fn bus_rows(messages: &[AgentBusMessage]) -> Vec<Value> {
    rows_with_trust(messages, &BTreeSet::new())
}

/// Inbox threads with their messages shown as [`bus_rows`] shows them.
pub(super) fn thread_rows(threads: &[agent_bus::AgentInboxThread]) -> Vec<Value> {
    threads
        .iter()
        .map(|thread| {
            let mut row = json!(thread);
            row["messages"] = json!(bus_rows(&thread.messages));
            row["latest_msg"]["trust"] = json!(trust_of(&thread.latest_msg, &BTreeSet::new()));
            row
        })
        .collect()
}

impl DedupedInboxResult {
    fn rows(&self) -> Vec<Value> {
        rows_with_trust(&self.messages, &self.foreign_ids)
    }
}

fn resolve_inbox_reader(
    repo_path: &str,
    for_peer: &str,
    explicit_session_id: Option<&str>,
    from_peer_filter: Option<&str>,
) -> Result<InboxReader, String> {
    let clean_peer = for_peer.trim();
    if clean_peer.is_empty() {
        return Err("for_peer must not be empty".into());
    }

    let mut aliases = BTreeSet::new();
    let mut shared_role: Option<String> = None;
    let mut matched_session: Option<String> = None;
    aliases.insert(clean_peer.to_string());
    let mut canonical_reader = clean_peer.to_string();
    let mut resolved_session_id = explicit_session_id.and_then(|s| provider_session_key(s, None));

    let observed = crate::insights::live_sessions::observe();
    let reconciled = agent_bus::list_reconciled_peers_beside(
        repo_path,
        &observed,
        &agent_bus::list_worktrees_for_peers,
    )
    .map_err(|e| format!("peer_list_failed: {}", e.into_message()))?
    .peers;
    // An id that is no UUID can also be the session of another provider's peer, which is not this
    // reader, nor is what waits for it in the mailbox under that id.
    // A name can be several peers' (a terminal, a run or a session they share), and the given
    // session says which. It says nothing where two agents have both the name and the session:
    // then every peer with the session is matched below, and refused as ambiguous.
    let named: Vec<&PeerRecord> = reconciled
        .iter()
        .map(|p| &p.record)
        .filter(|record| answers_to_name(record, clean_peer))
        .collect();
    let holders: Vec<&PeerRecord> = named
        .iter()
        .filter(|record| {
            resolved_session_id.is_some() && record.provider_session_id == resolved_session_id
        })
        .copied()
        .collect();
    let by_id = named.iter().find(|record| record.peer_id == clean_peer);
    let is_undecided = by_id.is_none()
        && holders.iter().any(|record| {
            !agent_bus::providers_match(&record.provider, &holders[0].provider)
                && agent_bus::run_apart(record, holders[0])
        });
    let reader_provider = if is_undecided {
        None
    } else {
        by_id
            .or(holders.first())
            .or(named.first())
            .map(|record| record.provider.clone())
            .or_else(|| {
                let (provider, rest) = clean_peer.split_once(':')?;
                let sid = resolved_session_id.as_deref()?;
                rest.eq_ignore_ascii_case(sid)
                    .then(|| agent_bus::canonical_provider(provider))
            })
    };
    let has_session = |p: &PeerRecord, sid: &Option<String>| match (sid, &reader_provider) {
        (Some(sid), Some(provider)) => agent_bus::may_be_same_session(
            &p.provider,
            p.provider_session_id.as_deref(),
            provider,
            sid,
        ),
        (sid, _) => sid.is_some() && p.provider_session_id == *sid,
    };
    if reconciled.iter().any(|p| {
        resolved_session_id.is_some() && p.record.provider_session_id == resolved_session_id
    }) && !reconciled
        .iter()
        .any(|p| has_session(&p.record, &resolved_session_id))
    {
        resolved_session_id = None;
    }
    {
        // A peer's own name is that peer's, whoever else has it as a role.
        let own_name = reconciled
            .iter()
            .any(|p| answers_to_name(&p.record, clean_peer));
        let mut matching: Vec<_> = reconciled
            .iter()
            .filter(|p| {
                answers_to_name(&p.record, clean_peer)
                    || (!own_name && p.record.role.as_deref() == Some(clean_peer))
                    || has_session(&p.record, &resolved_session_id)
            })
            .collect();
        // A named session id is the disambiguator the refusal below asks for, so it narrows
        // several matches down to the peer that owns that session.
        if matching.iter().any(|p| p.record.peer_id == clean_peer) {
            matching.retain(|p| {
                p.record.peer_id == clean_peer || has_session(&p.record, &resolved_session_id)
            });
        }
        if matching.len() > 1 && resolved_session_id.is_some() {
            matching.retain(|p| has_session(&p.record, &resolved_session_id));
        }
        if matching.len() > 1 {
            let ids: Vec<&str> = matching.iter().map(|p| p.record.peer_id.as_str()).collect();
            return Err(format!(
                "ambiguous_peer: for_peer '{clean_peer}' matched {} peers [{}]; name one by peer_id or provider_session_id",
                matching.len(),
                ids.join(", ")
            ));
        }
        if matching.len() == 1 {
            let m = &matching[0].record;
            canonical_reader = m.peer_id.clone();
            matched_session.clone_from(&m.provider_session_id);
            aliases.insert(m.peer_id.clone());
            aliases.extend(m.former_ids.iter().cloned());
            if let Some(ref sid) = m.provider_session_id {
                if resolved_session_id.is_none() {
                    resolved_session_id = Some(sid.clone());
                }
            }
            // Asks may be addressed to the name an agent was launched as.
            aliases.extend(m.callsign.clone());
            if let Some(ref role) = m.role {
                aliases.insert(role.clone());
                // Earlier builds stored the role as the sender. While nobody else holds it, such
                // a row is this reader's own.
                shared_role = reconciled
                    .iter()
                    .any(|p| {
                        p.record.peer_id != m.peer_id && p.record.role.as_deref() == Some(role)
                    })
                    .then(|| role.clone());
            }
            if let Some(ref tid) = m.terminal_session_id {
                aliases.insert(tid.clone());
            }
            if let Some(ref rid) = m.run_id {
                aliases.insert(rid.clone());
            }
        }
    }
    // The bare id would name another provider's peer that has it as well.
    for sid in matched_session.iter().chain(&resolved_session_id) {
        let shared = reconciled.iter().any(|p| {
            p.record.provider_session_id.as_ref() == Some(sid)
                && !has_session(&p.record, &Some(sid.clone()))
        });
        if !shared {
            aliases.insert(sid.clone());
        }
    }
    let mut own = aliases.clone();
    if let Some(ref role) = shared_role {
        own.remove(role);
    }

    let from_aliases = from_peer_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fp_raw| {
            let mut from_aliases = BTreeSet::new();
            from_aliases.insert(fp_raw.to_string());
            if let Ok(Some(elsewhere)) = agent_bus::remote::resolve_remote_target(repo_path, fp_raw)
            {
                from_aliases.insert(elsewhere.peer_id);
            }
            for p in &reconciled {
                if answers_to_name(&p.record, fp_raw) || p.record.role.as_deref() == Some(fp_raw) {
                    from_aliases.insert(p.record.peer_id.clone());
                    from_aliases.extend(p.record.former_ids.iter().cloned());
                    if let Some(ref r) = p.record.role {
                        from_aliases.insert(r.clone());
                    }
                    if let Some(ref s) = p.record.provider_session_id {
                        from_aliases.insert(s.clone());
                    }
                }
            }
            from_aliases
        });

    let caller = resolve_caller_identity();
    // A mailbox goes by the session alone, and this repository's peers do not name one that runs
    // in another.
    let runs_elsewhere = resolved_session_id
        .as_deref()
        .filter(|sid| {
            !caller_sessions(&caller, &reconciled)
                .iter()
                .any(|own| own == sid)
        })
        .and_then(|sid| session_runs_elsewhere(&caller, &observed, sid));
    let caller_may_acknowledge = match runs_elsewhere {
        Some(pid) => Err(format!(
            "reader_spoof_refused: the session of '{canonical_reader}' runs in process {pid}, which is not the caller's; the caller may only peek at its inbox"
        )),
        None => caller_may_acknowledge_reader(
            &caller,
            &reconciled,
            &canonical_reader,
            resolved_session_id.as_deref(),
        ),
    };
    let provider = reconciled
        .iter()
        .find(|p| p.record.peer_id == canonical_reader)
        .map(|p| p.record.provider.clone())
        .or(reader_provider);
    Ok(InboxReader {
        provider,
        aliases,
        own,
        canonical_reader,
        session_id: resolved_session_id,
        from_aliases,
        caller_may_acknowledge,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_deduped_peer_inbox(
    repo_path: &str,
    reader: &InboxReader,
    since_seq: u64,
    since_mailbox_ms: Option<u64>,
    thread_key: Option<&str>,
    include_broadcasts: bool,
    kinds_filter: Option<&[String]>,
    reply_to_filter: Option<&str>,
    job_filter: Option<&str>,
    ack: bool,
    limit: usize,
) -> Result<DedupedInboxResult, String> {
    let InboxReader {
        aliases,
        own,
        canonical_reader,
        session_id: resolved_session_id,
        provider: reader_provider,
        from_aliases,
        caller_may_acknowledge,
    } = reader;
    // Fail closed: whatever a caller passes, a reader the caller is not never reaches the
    // claiming and acknowledging paths below.
    let ack = ack && caller_may_acknowledge.is_ok();
    let alias_vec: Vec<String> = aliases.iter().cloned().collect();
    let own_vec: Vec<String> = own.iter().cloned().collect();
    let bus_page = agent_bus::read_messages_addressed_to(
        repo_path,
        &alias_vec,
        &own_vec,
        since_seq,
        thread_key,
        include_broadcasts,
        true,
    )
    .map_err(CommandError::into_message)?;

    // Seqs of returned rows that really are on the bus. A row rebuilt from a mailbox envelope
    // (its bus row evicted) keeps its old seq, which can sit below `dropped_before_seq` without
    // being a retained row, so only bus-backed rows may appear in the pinned list.
    let mut on_bus: BTreeSet<u64> = bus_page.messages.iter().map(|m| m.seq).collect();
    let mut seen_ids = BTreeSet::new();
    let mut combined = Vec::new();
    for msg in bus_page.messages {
        let eff_id = msg
            .msg_id
            .clone()
            .unwrap_or_else(|| format!("msg-{}", msg.seq));
        if seen_ids.insert(eff_id.clone()) {
            let mut normalized = msg;
            if normalized.msg_id.is_none() {
                normalized.msg_id = Some(eff_id);
            }
            combined.push(normalized);
        }
    }

    // Merge direct mailbox envelopes (e.g. UI Send-to-Agent, steward directives, or
    // pointer envelopes) and deduplicate by `msg_id` (`request_id`). Peek first and
    // claim only returned envelopes below so `thread_key` filters, `since_seq` bounds,
    // cross-repository scopes, and `limit` caps never consume unreturned mailbox messages.
    let t_filter = thread_key.map(str::trim).filter(|s| !s.is_empty());
    let caller_common = crate::harness::steward::canonical_common_dir(repo_path);
    let mut mailbox_req_by_msg_id = std::collections::HashMap::<String, String>::new();
    // Creation time of each returned-or-cut row that has no bus seq to page by.
    let mut mailbox_only_ms = std::collections::HashMap::<String, u64>::new();
    let mut ack_errors: Vec<String> = Vec::new();
    let mut foreign_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(ref sid) = resolved_session_id {
        let mb = Mailbox::at_default().map_err(|e| format!("mailbox_unavailable: {e}"))?;
        let now = SystemTime::now();
        let now_ms = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        let envelopes = mb
            .peek_pending(sid, crate::agent_mailbox::MAX_PENDING, now)
            .map_err(|e| format!("mailbox_read_failed: {e}"))?;
        for env in envelopes {
            // Another provider's agent can have a mailbox of the same name.
            if reader_provider
                .as_deref()
                .is_some_and(|provider| !env.provenance.is_for(provider))
            {
                continue;
            }
            let env_repo_root = match &env.provenance {
                EnvelopeProvenance::PeerAgent { repo_root, .. }
                | EnvelopeProvenance::TeammatePeerAgent { repo_root, .. }
                | EnvelopeProvenance::SystemSteward { repo_root, .. }
                    if !repo_root.trim().is_empty() =>
                {
                    Some(repo_root.trim())
                }
                _ => None,
            };
            if let (Some(ref want_common), Some(recorded_root)) = (&caller_common, env_repo_root) {
                let matches_repo = crate::harness::steward::canonical_common_dir(recorded_root)
                    .as_ref()
                    == Some(want_common);
                if !matches_repo {
                    continue;
                }
            }

            // A teammate's envelope counts as a row of this bus only when this clone imported it.
            // Any other's id was chosen elsewhere: it gets a name no bus row can have, so it
            // neither hides, shows nor acknowledges the local message that happens to share it.
            let imported = match &env.provenance {
                EnvelopeProvenance::TeammatePeerAgent {
                    msg_id, from_peer, ..
                } => agent_bus::remote::imported_origin(repo_path, msg_id, from_peer),
                _ => None,
            };
            let env_id = match &env.provenance {
                EnvelopeProvenance::TeammatePeerAgent { msg_id, .. } if imported.is_none() => {
                    let id = format!("teammate:{msg_id}");
                    foreign_ids.insert(id.clone());
                    id
                }
                EnvelopeProvenance::PeerAgent { msg_id, .. }
                | EnvelopeProvenance::TeammatePeerAgent { msg_id, .. }
                | EnvelopeProvenance::SystemSteward { msg_id, .. } => msg_id.clone(),
                EnvelopeProvenance::HumanConfirmed => env.claim.request_id.clone(),
            };
            let env_created_ms = if env.created_at_ms > 0 {
                env.created_at_ms
            } else {
                now_ms
            };
            if !seen_ids.contains(&env_id) {
                let sender_labels = match &env.provenance {
                    EnvelopeProvenance::PeerAgent { labels, .. }
                    | EnvelopeProvenance::TeammatePeerAgent { labels, .. } => labels.clone(),
                    _ => agent_bus::MessageLabels::default(),
                };
                let takes_back = matches!(
                    env.provenance,
                    EnvelopeProvenance::PeerAgent {
                        withdrawal: true,
                        ..
                    }
                );
                let (synthesized, from_bus, has_bus_seq) = match env.provenance {
                    EnvelopeProvenance::PeerAgent {
                        ref msg_id,
                        ref from_peer,
                        ref branch,
                        ref thread_key,
                        hop,
                        max_hops,
                        ..
                    }
                    | EnvelopeProvenance::TeammatePeerAgent {
                        ref msg_id,
                        ref from_peer,
                        ref branch,
                        ref thread_key,
                        hop,
                        max_hops,
                        ..
                    } => {
                        let on_this_bus = if foreign_ids.contains(&env_id) {
                            None
                        } else {
                            agent_bus::get_message_by_id(repo_path, msg_id)
                                .map_err(CommandError::into_message)?
                        };
                        match on_this_bus {
                            Some(bus_msg) => (bus_msg, true, true),
                            None => (
                                AgentBusMessage {
                                    seq: bus_page.latest_seq,
                                    from_agent: from_peer.clone(),
                                    to_agent: Some(canonical_reader.clone()),
                                    kind: imported.as_ref().map_or_else(
                                        || if takes_back { "withdraw" } else { "note" }.to_string(),
                                        |origin| agent_bus::remote::local_kind(&origin.kind),
                                    ),
                                    body: env.claim.text,
                                    branch: (!branch.is_empty()).then(|| branch.clone()),
                                    created_at_ms: env_created_ms,
                                    thread_key: (!thread_key.is_empty())
                                        .then(|| thread_key.clone()),
                                    msg_id: Some(env_id.clone()),
                                    read_by: Vec::new(),
                                    // Hop 0 on a peer's envelope is only what it says of itself:
                                    // a person's message that could not be verified has it.
                                    hop: Some(hop.max(1)),
                                    max_hops: Some(max_hops),
                                    job_id: sender_labels.job_id,
                                    from_role: sender_labels.from_role,
                                    from_callsign: sender_labels.from_callsign,
                                    change_brief: None,
                                    remote: imported,
                                    closes: None,
                                    send_id: None,
                                },
                                false,
                                false,
                            ),
                        }
                    }
                    EnvelopeProvenance::SystemSteward {
                        ref msg_id,
                        bus_seq,
                        ..
                    } => {
                        match agent_bus::get_message_by_id(repo_path, msg_id)
                            .map_err(CommandError::into_message)?
                        {
                            Some(bus_msg) => (bus_msg, true, true),
                            None => (
                                AgentBusMessage {
                                    seq: if bus_seq > 0 {
                                        bus_seq
                                    } else {
                                        bus_page.latest_seq
                                    },
                                    from_agent: agent_bus::STEWARD_SENDER.to_string(),
                                    to_agent: None,
                                    kind: agent_bus::STEWARD_MESSAGE_KIND.to_string(),
                                    body: env.claim.text,
                                    branch: None,
                                    created_at_ms: env_created_ms,
                                    thread_key: Some(agent_bus::STEWARD_THREAD_KEY.to_string()),
                                    msg_id: Some(env_id.clone()),
                                    read_by: Vec::new(),
                                    hop: Some(0),
                                    max_hops: Some(1),
                                    job_id: None,
                                    from_role: None,
                                    from_callsign: None,
                                    change_brief: None,
                                    remote: None,
                                    closes: None,
                                    send_id: None,
                                },
                                false,
                                bus_seq > 0,
                            ),
                        }
                    }
                    EnvelopeProvenance::HumanConfirmed => (
                        AgentBusMessage {
                            seq: bus_page.latest_seq,
                            from_agent: "developer".to_string(),
                            to_agent: Some(canonical_reader.clone()),
                            kind: "human".to_string(),
                            body: env.claim.text,
                            branch: None,
                            created_at_ms: env_created_ms,
                            thread_key: None,
                            msg_id: Some(env_id.clone()),
                            read_by: Vec::new(),
                            hop: Some(0),
                            max_hops: Some(agent_bus::DEFAULT_MAX_HOPS),
                            job_id: None,
                            from_role: None,
                            from_callsign: None,
                            change_brief: None,
                            remote: None,
                            closes: None,
                            send_id: None,
                        },
                        false,
                        false,
                    ),
                };
                // A legacy bus row has no msg_id; give it the effective id the bus rows above carry,
                // so the ack and claim below can name it.
                let mut synthesized = synthesized;
                if synthesized.msg_id.is_none() {
                    synthesized.msg_id = Some(env_id.clone());
                }
                if from_bus && synthesized.read_by.iter().any(|r| own.contains(r)) {
                    if ack {
                        if let Err(e) = mb.mark_claimed_by_id(sid, &env.claim.request_id, now) {
                            ack_errors.push(format!("mailbox claim {}: {e}", env.claim.request_id));
                        }
                    }
                    continue;
                }
                // A row that is not on the bus pages by creation time: a person's or an evicted peer
                // envelope always, and an evicted steward envelope (it keeps a bus_seq, but the
                // seq is no cursor for a row the bus no longer holds) once the caller passes
                // since_mailbox_ms. Without that argument it still honors since_seq.
                let by_ms = !from_bus && (!has_bus_seq || since_mailbox_ms.is_some());
                if !by_ms && synthesized.seq <= since_seq {
                    continue;
                }
                if by_ms && since_mailbox_ms.is_some_and(|cursor| env_created_ms <= cursor) {
                    continue;
                }
                if !from_bus {
                    mailbox_only_ms.insert(env_id.clone(), env_created_ms);
                }
                if let Some(tk) = t_filter {
                    if synthesized.thread_key.as_deref() != Some(tk) {
                        continue;
                    }
                }
                if from_bus {
                    on_bus.insert(synthesized.seq);
                }
                mailbox_req_by_msg_id.insert(env_id.clone(), env.claim.request_id);
                seen_ids.insert(env_id);
                combined.push(synthesized);
            } else {
                mailbox_req_by_msg_id.insert(env_id, env.claim.request_id);
            }
        }
    }

    let since_mailbox_floor = since_mailbox_ms.unwrap_or(0);
    // Rows the bus holds come first in seq order, then the envelopes it does not hold. A
    // mailbox envelope whose bus row was outside the bus read is appended after rows with a
    // higher seq, so without the sort a cut could leave it behind them and pull
    // `next_since_seq` below rows already returned.
    let is_bus_row = |m: &AgentBusMessage| {
        !m.msg_id
            .as_ref()
            .is_some_and(|id| mailbox_only_ms.contains_key(id))
    };
    combined.sort_by_key(|m| if is_bus_row(m) { (0, m.seq) } else { (1, 0) });

    if let Some(kinds) = kinds_filter {
        let wanted: Vec<&str> = kinds
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .collect();
        if !wanted.is_empty() {
            // A message from another host is stored as `remote_<kind>`; waiting for a reply also
            // finds one that was sent as a reply there.
            combined.retain(|m| {
                let sent_as = m.remote.as_ref().map(|origin| origin.kind.as_str());
                wanted.iter().any(|k| {
                    m.kind.eq_ignore_ascii_case(k)
                        || sent_as.is_some_and(|kind| kind.eq_ignore_ascii_case(k))
                })
            });
        }
    }
    if let Some(job) = job_filter.and_then(agent_bus::job_id_for_task) {
        // A withdrawal that names no job may take back asks of several, this one among them, and
        // whoever read one of those has to learn that it is off. One that cannot be told is shown.
        let takes_back_one = |m: &AgentBusMessage| {
            let sent_as = m.remote.as_ref().map_or(&m.kind, |origin| &origin.kind);
            m.job_id.is_none()
                && matches!(sent_as.as_str(), "withdraw" | "withdrawn")
                && match &m.closes {
                    Some(asks) if m.remote.is_none() => {
                        agent_bus::may_be_about_job(repo_path, asks, &job)
                    }
                    _ => true,
                }
        };
        combined.retain(|m| m.job_id.as_deref() == Some(job.as_str()) || takes_back_one(m));
    }
    if let Some(from_aliases) = from_aliases {
        combined.retain(|m| {
            from_aliases
                .iter()
                .any(|al| m.from_agent.eq_ignore_ascii_case(al))
        });
    }
    if let Some(rt) = reply_to_filter.map(str::trim).filter(|s| !s.is_empty()) {
        let parent = agent_bus::get_message_by_id(repo_path, rt).ok().flatten();
        combined.retain(|m| {
            // Another host's answer has a thread of its own and names what it answers.
            if let Some(ref origin) = m.remote {
                return origin.in_reply_to.as_deref() == Some(rt);
            }
            if let Some(ref p) = parent {
                if let Some(ref tk) = p.thread_key {
                    return m.thread_key.as_deref() == Some(tk.as_str()) && m.seq > p.seq;
                }
                return m.seq > p.seq
                    && (m.thread_key.as_deref() == Some(rt)
                        || m.body.contains(rt)
                        || (m.kind == "reply"
                            && p.to_agent.as_deref().is_none_or(|to| to == m.from_agent)));
            }
            m.thread_key.as_deref() == Some(rt) || m.body.contains(rt)
        });
    }

    let has_more = combined.len() > limit;
    let cut: Vec<AgentBusMessage> = if has_more {
        combined.split_off(limit)
    } else {
        Vec::new()
    };
    let (next_since_seq, mailbox_cursor_ms) = if has_more {
        // Resume just before the first cut row of each kind, never behind where the caller was.
        let returned_seq = combined
            .iter()
            .filter(|m| is_bus_row(m))
            .map(|m| m.seq)
            .max()
            .unwrap_or(since_seq);
        let seq = cut
            .iter()
            .filter(|m| is_bus_row(m))
            .map(|m| m.seq.saturating_sub(1))
            .fold(returned_seq, u64::min)
            .max(since_seq);
        let ms_of = |m: &AgentBusMessage| m.msg_id.as_ref().and_then(|id| mailbox_only_ms.get(id));
        let returned_ms = combined
            .iter()
            .filter_map(ms_of)
            .copied()
            .max()
            .unwrap_or(since_mailbox_floor);
        let ms = cut
            .iter()
            .filter_map(ms_of)
            .map(|t| t.saturating_sub(1))
            .fold(returned_ms, u64::min)
            .max(since_mailbox_floor);
        (seq, ms)
    } else {
        let returned_ms = combined
            .iter()
            .filter_map(|m| m.msg_id.as_ref().and_then(|id| mailbox_only_ms.get(id)))
            .copied()
            .max()
            .unwrap_or(since_mailbox_floor);
        (
            bus_page.latest_seq.max(since_seq),
            returned_ms.max(since_mailbox_floor),
        )
    };

    // Listed from what is actually returned, so the list never names a row the page lacks.
    let pinned_below_dropped_before_seq: Vec<u64> = combined
        .iter()
        .map(|m| m.seq)
        .filter(|seq| *seq < bus_page.dropped_before_seq && on_bus.contains(seq))
        .collect();

    let mut acked_count = 0usize;
    if ack && !combined.is_empty() {
        let returned_ids: Vec<String> = combined.iter().filter_map(|m| m.msg_id.clone()).collect();
        let own_ids: Vec<String> = returned_ids
            .iter()
            .filter(|id| !foreign_ids.contains(*id))
            .cloned()
            .collect();
        let bus_acked = match agent_bus::ack_messages(repo_path, canonical_reader, &own_ids) {
            Ok(n) => n,
            Err(e) => {
                ack_errors.push(format!("bus ack: {}", e.into_message()));
                0
            }
        };
        let mut mb_only_acked = 0usize;
        if let Some(ref sid) = resolved_session_id {
            match Mailbox::at_default() {
                Ok(mb) => {
                    let now = SystemTime::now();
                    let mut claim = |id: &str| match mb.mark_claimed_by_id(sid, id, now) {
                        Ok(claimed) => claimed,
                        Err(e) => {
                            ack_errors.push(format!("mailbox claim {id}: {e}"));
                            false
                        }
                    };
                    for mid in &returned_ids {
                        // A foreign message's name here is no mailbox id; its request id is.
                        let mut claimed = !foreign_ids.contains(mid) && claim(mid);
                        if let Some(req_id) = mailbox_req_by_msg_id.get(mid) {
                            if req_id != mid {
                                claimed |= claim(req_id);
                            }
                        }
                        if claimed {
                            mb_only_acked += 1;
                        }
                    }
                }
                Err(e) => ack_errors.push(format!("mailbox unavailable: {e}")),
            }
        }
        acked_count = bus_acked.max(mb_only_acked);
    }

    Ok(DedupedInboxResult {
        messages: combined,
        foreign_ids,
        latest_seq: bus_page.latest_seq,
        next_since_seq,
        mailbox_cursor_ms,
        dropped_before_seq: bus_page.dropped_before_seq,
        pinned_below_dropped_before_seq,
        has_more,
        acked_count,
        ack_error: (!ack_errors.is_empty()).then(|| ack_errors.join("; ")),
    })
}

/// Bus kind of the notice a sender gets when a message it sent expired unread.
const DELIVERY_EXPIRED_KIND: &str = agent_bus::DELIVERY_NOTICE_KIND;
/// Most expiry notices posted by one call.
const MAX_EXPIRY_NOTICES_PER_CALL: usize = 16;
/// How often a wait or inbox read sweeps every mailbox for expired messages (the sweep reads one
/// directory per session, so it is not run on every poll).
const EXPIRY_SWEEP_EVERY_MS: u64 = 30_000;

/// The bus msg_id of the notice that `msg_id` expired unread in the mailbox of `session`:
/// derived, so posting the same notice again is the exact retry the bus answers with the stored
/// row instead of a second row. A broadcast expires once per recipient, so the session is part
/// of it.
fn expiry_notice_msg_id(msg_id: &str, session: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{msg_id}\n{}", session.to_ascii_lowercase()).as_bytes());
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("exp-{hex}")
}

/// The id a notice had before it named its recipient: one per message, and two long ids with a
/// common beginning shared it. Still read, so a notice an older build posted is not lost.
fn older_expiry_notice_msg_id(msg_id: &str) -> String {
    let prefix = "exp-";
    let room = 64usize.saturating_sub(prefix.len());
    format!("{prefix}{}", msg_id.chars().take(room).collect::<String>())
}

/// Tells the senders of peer messages that expired unread in a mailbox (see
/// `Mailbox::expired_peer_notices`): posts a `delivery_expired` row addressed to each sender, on
/// the original thread, and forgets the record once it is on the bus. Idempotent (the row's
/// msg_id is derived from the message's, and a record is forgotten only after its post), bounded
/// to [`MAX_EXPIRY_NOTICES_PER_CALL`] a call, and best effort: a record that cannot be posted
/// now stays for the next call. Only records that belong to `repo_path`'s bus are posted.
/// Also sweeps the mailbox for expired messages, at most every [`EXPIRY_SWEEP_EVERY_MS`].
///
/// Reached from the MCP inbox and wait calls and from the `peer-inbox` hook, so a sender that
/// only ever talks through hooks learns too. The sweep is throttled through a stamp in the mailbox
/// root, not in memory: a hook is a new process on every call.
pub(crate) fn settle_expired_delivery_notices(repo_path: &str) {
    if let Ok(mb) = Mailbox::at_default() {
        settle_expired_delivery_notices_in(&mb, repo_path);
    }
}

/// [`settle_expired_delivery_notices`] on a given mailbox, which the hook already holds.
pub(crate) fn settle_expired_delivery_notices_in(mb: &Mailbox, repo_path: &str) {
    let now = SystemTime::now();
    mb.sweep_expired_throttled(now, Duration::from_millis(EXPIRY_SWEEP_EVERY_MS));
    post_expired_delivery_notices(mb, repo_path, now);
}

/// The session whose mailbox should hold the notice for `from_peer`: that of the stored peer with
/// that id or callsign, else the uuid of a `<provider>:<session>` id, else the one stored peer in
/// that role. `None` when the sender names no session (or several), so the notice stays on the
/// bus only.
fn notice_recipient_session(repo_path: &str, from_peer: &str) -> Option<String> {
    let id = from_peer.trim();
    let stored = agent_bus::list_stored_peers(repo_path).unwrap_or_default();
    if let Some(sender) = stored.iter().find(|p| answers_to_name(p, id)) {
        return sender.provider_session_id.clone();
    }
    if let Some((_, tail)) = id.split_once(':') {
        if crate::workbench::terminal_command::is_canonical_uuid(tail) {
            return Some(tail.to_ascii_lowercase());
        }
    }
    let mut sessions = stored
        .into_iter()
        .filter(|p| p.role.as_deref() == Some(id))
        .filter_map(|p| p.provider_session_id);
    let first = sessions.next()?;
    sessions.next().is_none().then_some(first)
}

fn post_expired_delivery_notices(mb: &Mailbox, repo_path: &str, now: SystemTime) {
    let notices = mb.expired_peer_notices(now);
    if notices.is_empty() {
        return;
    }
    let Ok(this_bus) = agent_bus::lanes_messages_path(repo_path, false) else {
        return;
    };
    let mut posted = 0usize;
    for notice in notices {
        if posted >= MAX_EXPIRY_NOTICES_PER_CALL {
            break;
        }
        // A delivery notice that itself expired unread is not worth a notice about a notice.
        if notice.from_peer == agent_bus::DELIVERY_NOTICE_SENDER {
            mb.settle_expired_peer_notice(&notice);
            continue;
        }
        let repo_root = notice.repo_root.trim();
        if repo_root.is_empty()
            || crate::repository_trust::require(Path::new(repo_root)).is_err()
            || agent_bus::lanes_messages_path(repo_root, false)
                .ok()
                .as_ref()
                != Some(&this_bus)
        {
            continue;
        }
        let body = format!(
            "Delivery expired: your message {} to session {} (hop {} of {}) was not read within {} minutes and was removed from that session's mailbox. It is still on the bus, so the recipient can read it with waylode_agent_inbox; resend it, or ask another peer, if it is still needed.",
            notice.msg_id,
            notice.session,
            notice.hop,
            notice.max_hops,
            crate::agent_mailbox::PENDING_TTL.as_secs() / 60,
        );
        let thread = Some(notice.thread_key.as_str()).filter(|t| !t.trim().is_empty());
        let notice_id = expiry_notice_msg_id(&notice.msg_id, &notice.session);
        // The job comes from a file: one the bus would refuse must not keep the notice from it.
        let job_id = notice
            .job_id
            .clone()
            .filter(|job| agent_bus::identity::is_valid_job_id(job));
        match agent_bus::post_delivery_notice(
            repo_path,
            &notice.from_peer,
            thread,
            job_id.as_deref(),
            &body,
            &notice_id,
        ) {
            Ok(_) => {
                // Left on the sender's mailbox too, so its next boundary shows it. It is dated at
                // its own limit, which no wake or continuation ever follows, and it carries the
                // reserved notice sender, so nothing a peer wrote is in it.
                let kept = notice_recipient_session(repo_path, &notice.from_peer)
                    .map(|session| {
                        let limit = notice.max_hops.max(1);
                        mb.deposit_with_provenance(
                            &session,
                            &notice_id,
                            &body,
                            EnvelopeProvenance::PeerAgent {
                                msg_id: notice_id.clone(),
                                from_peer: agent_bus::DELIVERY_NOTICE_SENDER.to_string(),
                                provider: "waylode".to_string(),
                                branch: String::new(),
                                thread_key: notice.thread_key.clone(),
                                hop: limit,
                                max_hops: limit,
                                truncated_in_bus: false,
                                withdrawal: false,
                                labels: agent_bus::MessageLabels {
                                    job_id,
                                    ..Default::default()
                                },
                                repo_root: repo_root.to_string(),
                                to_provider: agent_bus::mailbox_addressee(
                                    repo_path,
                                    &notice.from_peer,
                                    Some(&session),
                                ),
                            },
                            now,
                        )
                    })
                    .is_some_and(|deposit| {
                        matches!(
                            deposit,
                            Err(MailboxError::Io(_) | MailboxError::Insecure(_))
                        )
                    });
                // A mailbox that could not be written is tried again by the next call; any other
                // refusal (full, invalid) will not change, and the bus row says it all.
                if !kept {
                    mb.settle_expired_peer_notice(&notice);
                    posted += 1;
                }
            }
            Err(error) => {
                // Another row has the id, and always will: kept, the record would be tried on
                // every call and take a slot from the ones that can be posted.
                let why = if error.message().contains(agent_bus::ANOTHER_PAYLOAD) {
                    mb.settle_expired_peer_notice(&notice);
                    "another message has its id"
                } else {
                    "the bus did not take it, and it is tried again"
                };
                log::debug!(target: "mailbox", "could not post the expiry notice {notice_id}: {why}");
            }
        }
    }
    if posted > 0 {
        notify_in_process_waiters();
    }
}

/// The acknowledgement a read may perform. A caller that is provably not the reader peeks: an
/// unspecified `ack` degrades to a peek, and an explicit `ack: true` is refused rather than
/// silently ignored, so the caller never believes it consumed what it only looked at.
fn effective_ack(
    reader: &InboxReader,
    requested: Option<bool>,
    default_ack: bool,
) -> Result<bool, String> {
    match (&reader.caller_may_acknowledge, requested) {
        (Ok(()), requested) => Ok(requested.unwrap_or(default_ack)),
        (Err(refusal), Some(true)) => Err(refusal.clone()),
        (Err(_), _) => Ok(false),
    }
}

pub(crate) fn handle_agent_inbox(a: super::AgentInboxArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    settle_expired_delivery_notices(&a.repo_path);
    // Reading is a peek unless the caller asks to acknowledge: any caller may name any peer in
    // for_peer, so a default acknowledgement would let one agent consume another's messages.
    // Asking for one is allowed only to the reader itself; see `effective_ack`.
    let limit = a.limit.map(|l| l as usize).unwrap_or(50);
    let reader = resolve_inbox_reader(
        &a.repo_path,
        &a.for_peer,
        a.provider_session_id.as_deref(),
        None,
    )?;
    let ack = effective_ack(&reader, a.ack, false)?;
    let res = collect_deduped_peer_inbox(
        &a.repo_path,
        &reader,
        a.since_seq.unwrap_or(0),
        a.since_mailbox_ms,
        a.thread_key.as_deref(),
        a.include_broadcasts.unwrap_or(false),
        None,
        None,
        a.job_id.as_deref(),
        ack,
        limit,
    )?;
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "for_peer": a.for_peer,
        "acked": ack,
        "acked_count": res.acked_count,
        "ack_error": res.ack_error,
        "latest_seq": res.latest_seq,
        "next_since_seq": res.next_since_seq,
        "mailbox_cursor_ms": res.mailbox_cursor_ms,
        "dropped_before_seq": res.dropped_before_seq,
        "pinned_below_dropped_before_seq": res.pinned_below_dropped_before_seq,
        "has_more": res.has_more,
        "messages": res.rows(),
    }))
}

pub(crate) fn handle_agent_peek(a: super::AgentPeekArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let limit = a.limit.map(|l| l as usize).unwrap_or(50);
    let reader = resolve_inbox_reader(
        &a.repo_path,
        &a.for_peer,
        a.provider_session_id.as_deref(),
        None,
    )?;
    let res = collect_deduped_peer_inbox(
        &a.repo_path,
        &reader,
        a.since_seq.unwrap_or(0),
        a.since_mailbox_ms,
        a.thread_key.as_deref(),
        a.include_broadcasts.unwrap_or(false),
        None,
        None,
        a.job_id.as_deref(),
        false,
        limit,
    )?;
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "for_peer": a.for_peer,
        "acked": false,
        "acked_count": 0,
        "ack_error": Value::Null,
        "latest_seq": res.latest_seq,
        "next_since_seq": res.next_since_seq,
        "mailbox_cursor_ms": res.mailbox_cursor_ms,
        "dropped_before_seq": res.dropped_before_seq,
        "pinned_below_dropped_before_seq": res.pinned_below_dropped_before_seq,
        "has_more": res.has_more,
        "messages": res.rows(),
    }))
}

/// Most messages one `waylode_agent_status` call reports.
const STATUS_MAX_MESSAGES: usize = 64;

/// Whether the peer `for_peer` names is `to`: its id, or a callsign, role, session, terminal or
/// earlier id that the stored record for `to` carries.
fn status_peer_matches(for_peer: &str, to: &str, stored: &[PeerRecord]) -> bool {
    if to.eq_ignore_ascii_case(for_peer) {
        return true;
    }
    stored.iter().any(|p| {
        (p.peer_id == to || p.former_ids.iter().any(|id| id == to))
            && (p.role.as_deref() == Some(for_peer) || answers_to_name(p, for_peer))
    })
}

/// The mailbox session behind a recipient peer id: its stored session id, else the session id the
/// peer id itself spells (`<provider>:<uuid>`; any other tail may be a role or a pid).
fn status_recipient_session(to: &str, stored: &[PeerRecord]) -> Option<String> {
    stored
        .iter()
        .find(|p| p.peer_id == to || p.former_ids.iter().any(|id| id == to))
        .and_then(|p| p.provider_session_id.as_deref())
        .and_then(|sid| provider_session_key(sid, None))
        .or_else(|| {
            to.split_once(':')
                .map(|(_, rest)| rest)
                .filter(|s| crate::workbench::terminal_command::is_canonical_uuid(s))
                .map(str::to_ascii_lowercase)
        })
}

/// The receipt of a message to an agent of another host, from what that host's packets said.
/// `held` is `None` for a message that never waited for a packet: it was past its hop limit, or
/// the outbox was full.
fn remote_recipient_status(
    to: &str,
    held: Option<&agent_bus::remote::OutboxView>,
    unreadable: Option<&str>,
) -> Value {
    let outcome = held.map(|h| h.delivery_outcome.as_str());
    json!({
        "peer_id": to,
        "session_id": Value::Null,
        "read": held.is_some_and(|h| h.read_at_ms.is_some()),
        "read_at_ms": held.and_then(|h| h.read_at_ms),
        "receipt": held.is_some_and(|h| h.answered_at_ms.is_some()),
        "delivery_outcome": outcome.or_else(|| unreadable.is_none().then_some("bus_only")),
        "mailbox_deposited": false,
        "delivered_at_ms": held
            .filter(|h| h.delivery_outcome != "refused_by_host")
            .and_then(|h| h.answered_at_ms),
        "mailbox": "remote_host",
        "exported_at_ms": held.and_then(|h| h.exported_at_ms),
        "export_count": held.map_or(0, |h| h.export_count),
        "reason": held.and_then(|h| h.reason.as_deref()).or(unreadable),
        "delivery_expired": Value::Null,
    })
}

/// Read-only receipts for what was sent: per bus message and recipient, the bus row, who has read
/// it, where the recipient session's mailbox holds it (`pending`, `claimed`, `absent`, or
/// `expired` when a `delivery_expired` notice says this recipient's copy was deleted unread and it
/// has not read the bus row since) and that notice.
pub(crate) fn handle_agent_status(a: super::AgentStatusArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let msg_id = a.msg_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let thread_key = a
        .thread_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if msg_id.is_none() && thread_key.is_none() {
        return Err("missing_selector: pass msg_id or thread_key".to_string());
    }
    let for_peer = a
        .for_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut rows: Vec<AgentBusMessage> = match msg_id {
        Some(id) => agent_bus::get_message_by_id(&a.repo_path, id)
            .map_err(CommandError::into_message)?
            .into_iter()
            .filter(|m| thread_key.is_none_or(|tk| m.thread_key.as_deref() == Some(tk)))
            .collect(),
        None => {
            agent_bus::read_thread_messages(&a.repo_path, thread_key, None, 0)
                .map_err(CommandError::into_message)?
                .messages
        }
    };
    rows.sort_by_key(|m| m.seq);
    let is_notice = |m: &AgentBusMessage| m.kind == DELIVERY_EXPIRED_KIND;
    // Every notice on the bus, read once: a broadcast has one per recipient.
    let notices: std::collections::HashMap<String, AgentBusMessage> =
        agent_bus::read_thread_messages(&a.repo_path, None, None, 0)
            .map(|page| page.messages)
            .unwrap_or_default()
            .into_iter()
            .filter(&is_notice)
            .filter_map(|m| m.msg_id.clone().map(|id| (id, m)))
            .collect();
    let stored = agent_bus::list_stored_peers(&a.repo_path).unwrap_or_default();
    // What other hosts reported about the messages sent to their agents.
    let (outbox, outbox_error) = match agent_bus::remote::outbox_states(&a.repo_path) {
        Ok(held) => (held, None),
        Err(e) => (Vec::new(), Some(e.into_message())),
    };
    rows.retain(|m| !is_notice(m));
    // A receipt from another host can come long after the row left the bus.
    if let Some(held) = msg_id
        .filter(|_| rows.is_empty() && thread_key.is_none())
        .and_then(|id| outbox.iter().find(|held| held.msg_id == id))
        .filter(|held| for_peer.is_none_or(|peer| peer == held.to_peer))
    {
        return Ok(json!({
            "ok": true,
            "repo_path": a.repo_path,
            "msg_id": msg_id,
            "thread_key": thread_key,
            "for_peer": for_peer,
            "total": 1,
            "shown": 1,
            "truncated": false,
            "messages": [{
                "seq": Value::Null,
                "msg_id": held.msg_id,
                "kind": held.kind,
                "from": held.from_peer,
                "to": held.to_peer,
                "broadcast": false,
                "thread_key": Value::Null,
                "hop": Value::Null,
                "max_hops": Value::Null,
                "auto_wake_suppressed": true,
                "created_at_ms": held.queued_at_ms,
                "read_by": [],
                "recipients": [remote_recipient_status(&held.to_peer, Some(held), None)],
                "delivery_expired": Value::Null,
            }],
        }));
    }
    if let Some(peer) = for_peer {
        rows.retain(|m| {
            m.to_agent
                .as_deref()
                .is_none_or(|to| status_peer_matches(peer, to, &stored))
        });
    }
    let total = rows.len();
    rows.truncate(STATUS_MAX_MESSAGES);

    // Delivery and read state live in the receipts the senders and readers wrote; the bus
    // row's own `read_by` answers only for a message no receipt covers (one posted straight to
    // the bus, or older than the receipts). An unreadable receipts file reads as none.
    let receipts = agent_bus::get_delivery_receipts(&a.repo_path, None, None).unwrap_or_default();
    let mailbox = Mailbox::at_default().ok();
    let mut messages = Vec::with_capacity(rows.len());
    for m in &rows {
        let id = m.msg_id.clone().unwrap_or_else(|| format!("msg-{}", m.seq));
        let older_notice = notices.get(&older_expiry_notice_msg_id(&id));
        // An older notice names its recipient's session in its text only.
        let notice_for = |session: &str| {
            notices
                .get(&expiry_notice_msg_id(&id, session))
                .or_else(|| older_notice.filter(|n| n.body.contains(session)))
        };
        let mut first_notice: Option<&AgentBusMessage> = None;
        // A broadcast row names no recipient; the receipts name the peers it was delivered to.
        let broadcast_targets: Vec<String> = if m.to_agent.is_none() {
            receipts
                .iter()
                .filter(|r| r.msg_id == id)
                .map(|r| r.recipient_peer.clone())
                .collect()
        } else {
            Vec::new()
        };
        let recipients: Vec<Value> = m
            .to_agent
            .iter()
            .chain(broadcast_targets.iter())
            .map(|to| {
                if agent_bus::remote::is_remote_peer_id(to) {
                    let held = outbox.iter().find(|held| held.msg_id == id);
                    return remote_recipient_status(to, held, outbox_error.as_deref());
                }
                let session = status_recipient_session(to, &stored);
                let receipt = receipts.iter().find(|r| {
                    r.msg_id == id
                        && (r.recipient_peer == *to
                            || status_peer_matches(&r.recipient_peer, to, &stored))
                });
                let read_at_ms = receipt.and_then(|r| r.read_at_ms);
                let read = read_at_ms.is_some() || m.read_by.iter().any(|r| r == to);
                let notice = session.as_deref().and_then(&notice_for);
                first_notice = first_notice.or(notice);
                let state = match (&mailbox, &session) {
                    (None, _) => "unavailable",
                    (_, None) => "no_session",
                    (Some(mb), Some(sid)) => match mb.status(sid, &id) {
                        crate::agent_mailbox::Delivery::Pending => "pending",
                        crate::agent_mailbox::Delivery::Claimed => "claimed",
                        crate::agent_mailbox::Delivery::Absent if notice.is_some() && !read => {
                            "expired"
                        }
                        crate::agent_mailbox::Delivery::Absent => "absent",
                    },
                };
                json!({
                    "peer_id": to,
                    "session_id": session,
                    "read": read,
                    "read_at_ms": read_at_ms,
                    "receipt": receipt.is_some(),
                    "delivery_outcome": receipt.map(|r| r.delivery_outcome.clone()),
                    "mailbox_deposited": receipt.map(|r| r.mailbox_deposited),
                    "delivered_at_ms": receipt.and_then(|r| r.delivered_at_ms),
                    "mailbox": state,
                    "delivery_expired": notice,
                })
            })
            .collect();
        let mut row = json!({
            "seq": m.seq,
            "msg_id": id,
            "kind": m.kind,
            "from": m.from_agent,
            "to": m.to_agent,
            "broadcast": m.to_agent.is_none(),
            "thread_key": m.thread_key,
            "hop": m.hop,
            "max_hops": m.max_hops,
            "auto_wake_suppressed": matches!((m.hop, m.max_hops), (Some(h), Some(max)) if h >= max),
            "created_at_ms": m.created_at_ms,
            "read_by": m.read_by,
            "recipients": recipients,
            "delivery_expired": first_notice.or(older_notice),
        });
        // Reading a message takes it out of the inbox, and a hook shows one line of its brief.
        // Left out of a thread listing, which is about delivery.
        if let Some(brief) = m.change_brief.as_ref().filter(|_| msg_id.is_some()) {
            row["change_brief"] = json!(brief);
        }
        messages.push(row);
    }
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "msg_id": msg_id,
        "thread_key": thread_key,
        "for_peer": for_peer,
        "total": total,
        "shown": messages.len(),
        "truncated": total > messages.len(),
        "messages": messages,
    }))
}

pub(crate) fn handle_agent_wait(a: super::AgentWaitArgs) -> Result<Value, String> {
    handle_agent_wait_with_counter(a, &ACTIVE_WAIT_CALLS, effective_call_budget_ms())
}

fn dir_stat_stamp(dir: Option<&Path>) -> Option<(usize, SystemTime)> {
    let dir = dir?;
    let meta = std::fs::metadata(dir).ok()?;
    let mtime = meta.modified().ok()?;
    let count = std::fs::read_dir(dir).ok().map_or(0, |rd| rd.count());
    Some((count, mtime))
}

pub(crate) fn handle_agent_wait_with_counter(
    a: super::AgentWaitArgs,
    counter: &AtomicUsize,
    call_budget_ms: u64,
) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let _slot = WaitCallSlot::acquire(counter)?;
    let effective_timeout_ms = clamp_wait_timeout_ms(a.timeout_ms, call_budget_ms);
    let limit = a.limit.map(|l| l as usize).unwrap_or(20);
    let since_seq = a.since_seq.unwrap_or(0);
    let since_mailbox_ms = a.since_mailbox_ms;
    let include_broadcasts = a.include_broadcasts.unwrap_or(false);
    let started = Instant::now();
    settle_expired_delivery_notices(&a.repo_path);

    // The reader is resolved once: every poll below reads only the bus file and the mailbox, so
    // an idle wait does not rescan processes and list worktrees on every wake.
    let reader = resolve_inbox_reader(
        &a.repo_path,
        &a.for_peer,
        a.provider_session_id.as_deref(),
        a.from_peer.as_deref(),
    )?;
    // Waiting acknowledges by default, which only the reader itself may do; for anyone else the
    // wait is a peek (see `effective_ack`).
    let ack = effective_ack(&reader, a.ack, true)?;
    let poll = || {
        collect_deduped_peer_inbox(
            &a.repo_path,
            &reader,
            since_seq,
            since_mailbox_ms,
            a.thread_key.as_deref(),
            include_broadcasts,
            a.kinds.as_deref(),
            a.reply_to.as_deref(),
            a.job_id.as_deref(),
            ack,
            limit,
        )
    };
    let mut latest_res = poll()?;
    if !latest_res.messages.is_empty() || effective_timeout_ms == 0 {
        let waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        return Ok(wait_response(
            &a,
            ack,
            latest_res.messages.is_empty(),
            waited_ms,
            effective_timeout_ms,
            latest_res,
        ));
    }

    let messages_path =
        agent_bus::lanes_messages_path(&a.repo_path, true).map_err(CommandError::into_message)?;
    let mailbox_session_dir = reader.session_id.as_deref().and_then(|sid| {
        Mailbox::at_default()
            .ok()
            .and_then(|mb| mb.session_path(sid).ok())
    });

    let (fs_tx, fs_rx) = mpsc::sync_channel::<()>(8);
    let waker_tx = fs_tx.clone();
    let mut watcher = RecommendedWatcher::new(
        move |res: Result<notify::Event, notify::Error>| {
            if res.is_ok() {
                let _ = waker_tx.try_send(());
            }
        },
        Config::default(),
    )
    .ok();

    if let Some(ref mut w) = watcher {
        if let Some(lanes_dir) = messages_path.parent() {
            let watch_target = lanes_dir
                .canonicalize()
                .unwrap_or_else(|_| lanes_dir.to_path_buf());
            let _ = w.watch(&watch_target, RecursiveMode::NonRecursive);
        }
        if let Some(ref session_dir) = mailbox_session_dir {
            if let Ok(canon) = session_dir.canonicalize() {
                let _ = w.watch(&canon, RecursiveMode::NonRecursive);
            } else if let Some(parent) = session_dir.parent() {
                if let Ok(canon_parent) = parent.canonicalize() {
                    let _ = w.watch(&canon_parent, RecursiveMode::NonRecursive);
                }
            }
        }
    }

    // Re-check immediately after arming the watcher so a write between the
    // initial check and `w.watch(...)` cannot be missed.
    let after_arm = poll()?;
    if !after_arm.messages.is_empty() {
        let waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        return Ok(wait_response(
            &a,
            ack,
            false,
            waited_ms,
            effective_timeout_ms,
            after_arm,
        ));
    }
    latest_res = after_arm;

    let deadline = started + Duration::from_millis(effective_timeout_ms);
    let mut last_bus_stat = std::fs::metadata(&messages_path)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (m.len(), t)));
    let mut last_mb_stat = dir_stat_stamp(mailbox_session_dir.as_deref());
    // A message that expires unread changes nothing this waiter watches (the file is deleted in
    // the recipient's mailbox), so the notice that tells this sender is only found by looking:
    // look at least this often, whatever signalled.
    const EXPIRY_RECHECK_EVERY: Duration = Duration::from_millis(500);
    let mut last_expiry_check = Instant::now();
    let (bus_lock, bus_cvar) = in_process_bus_waker();
    let mut seen_gen = bus_lock.lock().map(|g| *g).unwrap_or(0);

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline.saturating_duration_since(now);
        // Block cleanly on in-process condvar (`notify_in_process_waiters()`) and drain
        // any OS FS notifications without spinning or re-parsing JSON while idle.
        let step = rem.min(Duration::from_millis(150));
        let mut fs_notified = false;
        while fs_rx.try_recv().is_ok() {
            fs_notified = true;
        }
        if !fs_notified {
            if let Ok(guard) = bus_lock.lock() {
                if *guard == seen_gen {
                    let _ = bus_cvar.wait_timeout(guard, step);
                }
            } else {
                let _ = fs_rx.recv_timeout(step);
            }
            while fs_rx.try_recv().is_ok() {
                fs_notified = true;
            }
        }

        let current_gen = bus_lock.lock().map(|g| *g).unwrap_or(seen_gen);
        let current_bus_stat = std::fs::metadata(&messages_path)
            .ok()
            .and_then(|m| m.modified().ok().map(|t| (m.len(), t)));
        let current_mb_stat = dir_stat_stamp(mailbox_session_dir.as_deref());
        let expiry_check_due = last_expiry_check.elapsed() >= EXPIRY_RECHECK_EVERY;
        if expiry_check_due {
            last_expiry_check = Instant::now();
        }
        let changed = current_gen != seen_gen
            || current_bus_stat != last_bus_stat
            || current_mb_stat != last_mb_stat
            || fs_notified
            || expiry_check_due;
        seen_gen = current_gen;
        last_bus_stat = current_bus_stat;
        last_mb_stat = current_mb_stat;

        if !changed {
            continue;
        }

        settle_expired_delivery_notices(&a.repo_path);
        let polled = poll()?;
        if !polled.messages.is_empty() {
            let waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            return Ok(wait_response(
                &a,
                ack,
                false,
                waited_ms,
                effective_timeout_ms,
                polled,
            ));
        }
        latest_res = polled;
    }

    let waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(effective_timeout_ms);
    Ok(wait_response(
        &a,
        ack,
        true,
        waited_ms,
        effective_timeout_ms,
        latest_res,
    ))
}

/// Every return of a wait carries the same envelope as an inbox read, so a waiter can tell a
/// capped page (`has_more`) or an evicted range (`dropped_before_seq`) from a complete one.
fn wait_response(
    a: &super::AgentWaitArgs,
    ack: bool,
    timed_out: bool,
    waited_ms: u64,
    effective_timeout_ms: u64,
    res: DedupedInboxResult,
) -> Value {
    json!({
        "ok": true,
        "repo_path": a.repo_path,
        "for_peer": a.for_peer,
        "timed_out": timed_out,
        "waited_ms": waited_ms,
        "effective_timeout_ms": effective_timeout_ms,
        "acked": ack,
        "acked_count": res.acked_count,
        "ack_error": res.ack_error,
        "latest_seq": res.latest_seq,
        "next_since_seq": res.next_since_seq,
        "mailbox_cursor_ms": res.mailbox_cursor_ms,
        "dropped_before_seq": res.dropped_before_seq,
        "pinned_below_dropped_before_seq": res.pinned_below_dropped_before_seq,
        "has_more": res.has_more,
        "messages": res.rows(),
    })
}

pub(crate) fn handle_claim_transfer(a: super::ClaimTransferArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    if let Some(ref wt_path) = a.worktree_path {
        crate::engine::worktree::resolve_worktree_family(&a.repo_path, wt_path)
            .map_err(CommandError::into_message)?;
    }
    crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
    require_claims_owner(&a.repo_path, &a.from_peer)?;

    let res = agent_bus::transfer_claims_atomic(
        &a.repo_path,
        &a.from_peer,
        &a.to_peer,
        &a.files.unwrap_or_default(),
        &a.symbols.unwrap_or_default(),
        a.worktree_path.as_deref(),
        // The caller answers for its own claims only, not for where the other one works.
        false,
    )
    .map_err(CommandError::into_message)?;
    notify_in_process_waiters();

    Ok(json!({
        "ok": res.ok,
        "repo_path": a.repo_path,
        "from_peer": res.from_peer,
        "to_peer": res.to_peer,
        "transferred_files": res.transferred_files,
        "transferred_symbols": res.transferred_symbols,
        "from_worktree": res.from_worktree,
        "to_worktree": res.to_worktree,
        "dirty_files_warning": res.dirty_files_warning,
        "file_claims_updated": res.file_claims_updated,
        "from_lane_remaining": res.from_lane_remaining,
        "to_lane": res.to_lane,
    }))
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
    use crate::test_support::refusal_code;

    fn live_peer(
        peer_id: &str,
        session: Option<&str>,
        pid: Option<u32>,
        liveness: &str,
    ) -> agent_bus::ReconciledPeer {
        let mut record: agent_bus::PeerRecord = serde_json::from_value(json!({
            "peer_id": peer_id,
            "provider": "claude",
            "surface": "terminal",
            "worktree_path": "/tmp/x",
            "turn_state": "idle",
            "updated_at_ms": 1,
        }))
        .expect("a minimal peer record");
        record.provider_session_id = session.map(str::to_string);
        record.role = Some("owner-role".into());
        record.pid = pid;
        agent_bus::ReconciledPeer {
            record,
            liveness: liveness.into(),
            liveness_reason: None,
            seen: None,
        }
    }

    fn anonymous_caller() -> CallerIdentity {
        CallerIdentity {
            env_session_id: None,
            env_terminal_id: None,
            anc_pid: None,
            anc_start_ns: None,
            anc_provider: None,
        }
    }

    const READER_SID: &str = "99999999-9999-4999-8999-999999999901";
    const OTHER_PID: u32 = 1;

    #[test]
    fn an_anonymous_caller_may_not_consume_a_live_bound_sessions_inbox() {
        let peers = [live_peer(
            "claude:owner",
            Some(READER_SID),
            Some(OTHER_PID),
            "live",
        )];
        let caller = anonymous_caller();
        for (reader, session) in [
            ("claude:owner", None),
            ("owner-role", None),
            ("somebody", Some(READER_SID)),
            ("somebody", Some(READER_SID.to_ascii_uppercase().as_str())),
        ] {
            let err = caller_may_acknowledge_reader(&caller, &peers, reader, session)
                .expect_err("no identity evidence against a live bound reader");
            assert!(err.contains("reader_spoof_refused"), "{err}");
        }
    }

    #[test]
    fn an_anonymous_caller_still_drains_a_dead_unbound_or_own_process_reader() {
        let caller = anonymous_caller();
        for peer in [
            live_peer("claude:owner", Some(READER_SID), Some(OTHER_PID), "exited"),
            live_peer("claude:owner", Some(READER_SID), Some(OTHER_PID), "dormant"),
            live_peer("claude:owner", None, Some(OTHER_PID), "live"),
            live_peer(
                "claude:owner",
                Some(READER_SID),
                Some(std::process::id()),
                "live",
            ),
        ] {
            let liveness = peer.liveness.clone();
            caller_may_acknowledge_reader(&caller, &[peer], "claude:owner", None)
                .unwrap_or_else(|e| panic!("{liveness} reader refused: {e}"));
        }
        // A reader nobody registered has no live bound session to protect.
        caller_may_acknowledge_reader(&caller, &[], "nobody", None).expect("unregistered reader");
    }

    #[test]
    fn a_caller_with_identity_evidence_is_judged_by_it_not_by_the_anonymity_rule() {
        let peers = [live_peer(
            "claude:owner",
            Some(READER_SID),
            Some(OTHER_PID),
            "live",
        )];
        let mut ancestor = anonymous_caller();
        ancestor.anc_pid = Some(OTHER_PID);
        caller_may_acknowledge_reader(&ancestor, &peers, "claude:owner", None)
            .expect("the owning process acknowledges");
        // An environment claim is not evidence: the other session's id earns nothing.
        let mut other = anonymous_caller();
        other.env_session_id = Some("99999999-9999-4999-8999-999999999902".into());
        assert!(
            caller_may_acknowledge_reader(&other, &peers, "claude:owner", Some(READER_SID))
                .is_err()
        );
    }

    const FORGED_PID: u32 = 4_000_000_001;

    /// A live peer bound to `READER_SID` and to the Waylode terminal `term-victim-1`, owned by
    /// another process (`OTHER_PID`, start stamp 7).
    fn victim_peers() -> [agent_bus::ReconciledPeer; 1] {
        let mut peer = live_peer("claude:owner", Some(READER_SID), Some(OTHER_PID), "live");
        peer.record.terminal_session_id = Some("term-victim-1".into());
        peer.record.proc_start_ns = Some(7);
        [peer]
    }

    /// The session id of every live peer is listed to any caller by `waylode_agent_peers`, and the
    /// caller's own environment is the caller's to write, so a canonical session id in
    /// `WAYLODE_SESSION_ID` is a claim, not evidence. A process with no agent ancestor that
    /// presents the victim's id must be judged as an anonymous caller, never as the victim.
    #[test]
    fn a_forged_environment_session_id_is_not_identity_evidence() {
        let peers = victim_peers();
        let mut forger = anonymous_caller();
        forger.env_session_id = Some(READER_SID.to_string());

        assert_eq!(proven_caller_session(&forger, &peers), None);
        let sent = refuse_spoofed_sender(&forger, &peers, "claude:owner")
            .expect_err("a forged session id must not send as the victim");
        assert!(sent.contains("sender_spoof_refused"), "{sent}");
        for (reader, session) in [("claude:owner", None), ("somebody", Some(READER_SID))] {
            let acked = caller_may_acknowledge_reader(&forger, &peers, reader, session)
                .expect_err("a forged session id must not consume the victim's inbox");
            assert!(acked.contains("reader_spoof_refused"), "{acked}");
        }
    }

    /// Terminal ids are listed to every caller too, so `WAYLODE_TERMINAL_SESSION` proves nothing
    /// either, whether or not a live peer is registered under it.
    #[test]
    fn a_forged_environment_terminal_id_is_not_identity_evidence() {
        let peers = victim_peers();
        let mut forger = anonymous_caller();
        forger.env_terminal_id = Some("term-victim-1".to_string());

        assert_eq!(proven_caller_session(&forger, &peers), None);
        assert!(refuse_spoofed_sender(&forger, &peers, "claude:owner").is_err());
        assert!(caller_may_acknowledge_reader(&forger, &peers, "claude:owner", None).is_err());
    }

    /// An environment claim cannot add to a corroborating ancestor or contradict one: the ancestor
    /// process is what is judged.
    #[test]
    fn the_ancestor_process_decides_and_an_environment_claim_does_not_override_it() {
        let peers = victim_peers();
        let mut owner = anonymous_caller();
        owner.anc_pid = Some(OTHER_PID);
        owner.anc_start_ns = Some(7);
        assert_eq!(
            proven_caller_session(&owner, &peers).as_deref(),
            Some(READER_SID)
        );
        refuse_spoofed_sender(&owner, &peers, "claude:owner").expect("the owning process sends");
        caller_may_acknowledge_reader(&owner, &peers, "claude:owner", Some(READER_SID))
            .expect("the owning process acknowledges");

        // The same pid started at another time is a reused pid, not the owner.
        let mut reused = anonymous_caller();
        reused.anc_pid = Some(OTHER_PID);
        reused.anc_start_ns = Some(8);
        assert_eq!(proven_caller_session(&reused, &peers), None);
        assert!(refuse_spoofed_sender(&reused, &peers, "claude:owner").is_err());

        // Some other agent's process, whatever its environment says, is not the owner.
        let mut other = anonymous_caller();
        other.anc_pid = Some(FORGED_PID);
        other.env_session_id = Some(READER_SID.to_string());
        other.env_terminal_id = Some("term-victim-1".to_string());
        assert_eq!(proven_caller_session(&other, &peers), None);
        assert!(refuse_spoofed_sender(&other, &peers, "claude:owner").is_err());
        assert!(caller_may_acknowledge_reader(&other, &peers, "claude:owner", None).is_err());
    }

    /// A caller with no evidence at all (a person's shell, a script) cannot act as a live peer
    /// bound to a session; a dead or unbound peer, and one this very process owns, stay open to it.
    #[test]
    fn an_anonymous_caller_cannot_send_as_a_live_bound_peer() {
        let caller = anonymous_caller();
        let err = refuse_spoofed_sender(&caller, &victim_peers(), "claude:owner")
            .expect_err("anonymous send as a live bound peer");
        assert!(err.contains("sender_spoof_refused"), "{err}");
        for peer in [
            live_peer("claude:owner", Some(READER_SID), Some(OTHER_PID), "exited"),
            live_peer("claude:owner", None, Some(OTHER_PID), "live"),
            live_peer(
                "claude:owner",
                Some(READER_SID),
                Some(std::process::id()),
                "live",
            ),
        ] {
            refuse_spoofed_sender(&caller, &[peer], "claude:owner").expect("still open");
        }
        refuse_spoofed_sender(&caller, &[], "claude:nobody").expect("an unregistered sender");
    }

    #[test]
    fn the_refusal_of_an_anonymous_caller_is_a_peek_for_an_unspecified_ack_and_an_error_for_true() {
        let peers = [live_peer(
            "claude:owner",
            Some(READER_SID),
            Some(OTHER_PID),
            "live",
        )];
        let reader = InboxReader {
            aliases: BTreeSet::new(),
            own: BTreeSet::new(),
            canonical_reader: "claude:owner".into(),
            session_id: None,
            provider: None,
            from_aliases: None,
            caller_may_acknowledge: caller_may_acknowledge_reader(
                &anonymous_caller(),
                &peers,
                "claude:owner",
                None,
            ),
        };
        assert_eq!(effective_ack(&reader, None, false), Ok(false));
        assert_eq!(effective_ack(&reader, None, true), Ok(false));
        assert!(effective_ack(&reader, Some(true), true)
            .is_err_and(|e| e.contains("reader_spoof_refused")));
    }

    #[test]
    fn every_agent_kind_registers_under_its_provider_and_grok_is_one() {
        use crate::sysload::procscan::AgentKind;
        assert_eq!(provider_for_agent_kind(AgentKind::Grok), "grok");
        assert_eq!(provider_for_agent_kind(AgentKind::Claude), "claude");
        assert_eq!(provider_for_agent_kind(AgentKind::Antigravity), "agy");
    }

    #[test]
    fn fanout_msg_id_is_deterministic_per_target_peer_and_bounded() {
        let a = fanout_msg_id(Some("msg-retry-base"), "claude:reviewer").unwrap();
        let b = fanout_msg_id(Some("msg-retry-base"), "claude:reviewer").unwrap();
        let c = fanout_msg_id(Some("msg-retry-base"), "agy:implementer").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.len() <= 64);
    }

    #[test]
    fn canonical_broadcast_writes_one_bus_row_and_records_receipts() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();

        let self_pid = std::process::id();
        let self_start_ns = crate::workbench::process_birth::started_unix_nanos(self_pid);
        let p1 = crate::engine::agent_bus::PeerRichUpsert {
            base: PeerUpsert {
                peer_id: Some("claude:alpha".into()),
                provider: "claude".into(),
                surface: "terminal".into(),
                provider_session_id: Some("11111111-1111-4111-8111-111111111111".into()),
                terminal_session_id: None,
                run_id: None,
                worktree_path: repo_str.clone(),
                branch: Some("main".into()),
                role: Some("alpha".into()),
                turn_state: Some("running".into()),
                auto_wake: Some(false),
                pid: Some(self_pid),
                proc_identity: None,
                proc_start_ns: self_start_ns,
                transcript_path: None,
                ..Default::default()
            },
            model: Some("claude-sonnet-4-6".into()),
            availability: Some("available".into()),
            ..Default::default()
        };
        let p2 = crate::engine::agent_bus::PeerRichUpsert {
            base: PeerUpsert {
                peer_id: Some("agy:beta".into()),
                provider: "agy".into(),
                surface: "ide".into(),
                provider_session_id: Some("22222222-2222-4222-8222-222222222222".into()),
                terminal_session_id: None,
                run_id: None,
                worktree_path: repo_str.clone(),
                branch: Some("main".into()),
                role: Some("beta".into()),
                turn_state: Some("running".into()),
                auto_wake: Some(false),
                pid: Some(self_pid),
                proc_identity: None,
                proc_start_ns: self_start_ns,
                transcript_path: None,
                ..Default::default()
            },
            ..Default::default()
        };
        agent_bus::upsert_peer_with_meta(&repo_str, p1).unwrap();
        agent_bus::upsert_peer_with_meta(&repo_str, p2).unwrap();

        let resp = handle_agent_send(super::super::AgentSendArgs {
            repo_path: repo_str.clone(),
            from_peer: "claude:alpha".into(),
            to_peer: Some("all".into()),
            to_peers: None,
            body: "sync everyone".into(),
            kind: Some("note".into()),
            thread_key: Some("thr-bcast".into()),
            msg_id: Some("bcast-1".into()),
            in_reply_to: None,
            hop: None,
            max_hops: None,
            handoff_id: None,
            job_id: None,
            include_change_brief: None,
        })
        .unwrap();
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["broadcast"], true);
        assert_eq!(resp["delivered_count"], 1);
        assert_eq!(resp["message"]["to_agent"], Value::Null);

        let receipts = agent_bus::get_delivery_receipts(&repo_str, Some("bcast-1"), None).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].recipient_peer, "agy:beta");
    }

    fn register_test_peer(
        repo_str: &str,
        peer_id: &str,
        session_id: Option<&str>,
        pid: u32,
        proc_start_ns: Option<u64>,
    ) {
        register_test_peer_in(repo_str, repo_str, peer_id, session_id, pid, proc_start_ns);
    }

    /// `worktree` as the record is to hold it, in whatever spelling.
    fn register_test_peer_in(
        repo_str: &str,
        worktree: &str,
        peer_id: &str,
        session_id: Option<&str>,
        pid: u32,
        proc_start_ns: Option<u64>,
    ) {
        agent_bus::upsert_peer_with_meta(
            repo_str,
            crate::engine::agent_bus::PeerRichUpsert {
                base: PeerUpsert {
                    peer_id: Some(peer_id.into()),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    provider_session_id: session_id.map(str::to_string),
                    terminal_session_id: None,
                    run_id: None,
                    worktree_path: worktree.into(),
                    branch: Some("main".into()),
                    role: None,
                    turn_state: Some("running".into()),
                    auto_wake: Some(false),
                    pid: Some(pid),
                    proc_identity: None,
                    proc_start_ns,
                    transcript_path: None,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("register test peer");
    }

    #[test]
    fn spoofed_caller_is_refused_by_all_nine_mcp_write_handlers_without_mutating_state() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();

        let victim = StandInProcess::spawn();
        let victim_pid = victim.pid();
        let victim_start_ns = crate::workbench::process_birth::started_unix_nanos(victim_pid);
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some("11111111-1111-4111-8111-111111111111"),
            victim_pid,
            victim_start_ns,
        );
        agent_bus::register_or_update_lane_with_conflicts(
            &repo_str,
            "claude:victim",
            "main",
            None,
            &[],
            &["src/owned.rs".to_string(), "src/keep.rs".to_string()],
            &[],
        )
        .expect("seed victim lane claim");

        // Baseline: waylode_agent_send refuses spoofed caller.
        let baseline_err = handle_agent_send(super::super::AgentSendArgs {
            repo_path: repo_str.clone(),
            from_peer: "claude:victim".into(),
            to_peer: Some("all".into()),
            to_peers: None,
            body: "baseline".into(),
            kind: None,
            thread_key: None,
            msg_id: None,
            in_reply_to: None,
            hop: None,
            max_hops: None,
            handoff_id: None,
            job_id: None,
            include_change_brief: None,
        })
        .expect_err("baseline agent_send must refuse spoofed caller");
        assert!(
            baseline_err.contains("sender_spoof_refused"),
            "{baseline_err}"
        );

        // 1. handle_claim_transfer
        let err = handle_claim_transfer(super::super::ClaimTransferArgs {
            repo_path: repo_str.clone(),
            from_peer: "claude:victim".into(),
            to_peer: "claude:other".into(),
            files: Some(vec!["src/owned.rs".into()]),
            symbols: None,
            worktree_path: None,
        })
        .expect_err("handle_claim_transfer must refuse spoofed caller");
        assert!(err.contains("sender_spoof_refused"), "{err}");

        // 2. handle_agent_deregister
        let err = handle_agent_deregister(super::super::AgentDeregisterArgs {
            repo_path: repo_str.clone(),
            peer_id: "claude:victim".into(),
            release_lane: Some(true),
        })
        .expect_err("handle_agent_deregister must refuse spoofed caller");
        assert!(err.contains("sender_spoof_refused"), "{err}");

        // 3-9. Sibling mcp/mod.rs write arms
        let mod_calls: [(&str, Value); 7] = [
            (
                "waylode_worktree_claim",
                json!({
                    "repo_path": repo_str,
                    "agent_id": "claude:victim",
                    "branch": "main",
                    "claimed_files": ["src/hijacked.rs"],
                }),
            ),
            (
                "waylode_worktree_release",
                json!({
                    "repo_path": repo_str,
                    "agent_id": "claude:victim",
                }),
            ),
            (
                "waylode_worktree_send_message",
                json!({
                    "repo_path": repo_str,
                    "from_agent": "claude:victim",
                    "body": "inert lane note",
                }),
            ),
            (
                "waylode_inbox_post",
                json!({
                    "repo_path": repo_str,
                    "from_agent": "claude:victim",
                    "thread_key": "inert-thread",
                    "kind": "ask",
                    "body": "inert test",
                }),
            ),
            (
                "waylode_inbox_withdraw",
                json!({
                    "repo_path": repo_str,
                    "from_agent": "claude:victim",
                    "thread_key": "inert-thread",
                    "reason": "inert withdraw",
                }),
            ),
            (
                "waylode_inbox_answer",
                json!({
                    "repo_path": repo_str,
                    "from_agent": "claude:victim",
                    "thread_key": "inert-thread",
                    "body": "inert answer",
                }),
            ),
            (
                "waylode_kickoff_agent",
                json!({
                    "repo_path": repo_str,
                    "from_agent": "claude:victim",
                    "to_agent": "claude:other",
                    "task_id": "task-spoof-1",
                    "isolate_worktree": false,
                }),
            ),
        ];

        for (tool, args) in mod_calls {
            let err = super::super::handle_tool_call(tool, &args)
                .expect_err(&format!("{tool} must refuse spoofed caller"));
            assert!(
                err.contains("sender_spoof_refused"),
                "{tool} returned unexpected error: {err}"
            );
        }

        // Verify no state was mutated: peer still registered, original claims intact, no messages posted.
        let peers = agent_bus::list_reconciled_peers(&repo_str).unwrap();
        assert!(
            peers.iter().any(|p| p.record.peer_id == "claude:victim"),
            "victim peer must remain registered"
        );
        let lanes = agent_bus::list_lanes(&repo_str).unwrap();
        let victim_lane = lanes
            .iter()
            .find(|l| l.agent_id == "claude:victim")
            .expect("victim lane must remain intact");
        assert_eq!(
            victim_lane.claimed_files,
            vec!["src/keep.rs".to_string(), "src/owned.rs".to_string()]
        );
        let msgs = agent_bus::read_thread_messages(&repo_str, None, None, 0).unwrap();
        assert!(
            msgs.messages.is_empty(),
            "no messages should be written on spoofed calls"
        );
    }

    #[test]
    fn owning_caller_succeeds_across_all_nine_mcp_write_handlers() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();

        let owner = StandInProcess::spawn();
        let owner_pid = owner.pid();
        let owner_start_ns = crate::workbench::process_birth::started_unix_nanos(owner_pid);
        register_test_peer(
            &repo_str,
            "claude:owner",
            Some("22222222-2222-4222-8222-222222222222"),
            owner_pid,
            owner_start_ns,
        );

        let _ancestor = TestAncestor::bind(owner_pid);

        // 1. waylode_worktree_claim
        let res = super::super::handle_tool_call(
            "waylode_worktree_claim",
            &json!({
                "repo_path": repo_str,
                "agent_id": "claude:owner",
                "branch": "main",
                "claimed_files": ["src/owned.rs", "src/keep.rs"],
            }),
        )
        .expect("owning caller may claim lane");
        assert_eq!(res["ok"], true);

        // 2. handle_claim_transfer
        let res = handle_claim_transfer(super::super::ClaimTransferArgs {
            repo_path: repo_str.clone(),
            from_peer: "claude:owner".into(),
            to_peer: "claude:other".into(),
            files: Some(vec!["src/owned.rs".into()]),
            symbols: None,
            worktree_path: None,
        })
        .expect("owning caller may transfer claims");
        assert_eq!(res["ok"], true);

        // 3. waylode_worktree_send_message
        let res = super::super::handle_tool_call(
            "waylode_worktree_send_message",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "body": "owner lane note",
            }),
        )
        .expect("owning caller may send lane message");
        assert_eq!(res["ok"], true);

        // 4. waylode_inbox_post (ask 1 for answer, ask 2 for withdraw)
        let res = super::super::handle_tool_call(
            "waylode_inbox_post",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "thread_key": "owner-thread-answer",
                "kind": "ask",
                "body": "owner question",
            }),
        )
        .expect("owning caller may post ask");
        assert_eq!(res["ok"], true);

        let res = super::super::handle_tool_call(
            "waylode_inbox_post",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "thread_key": "owner-thread-withdraw",
                "kind": "ask",
                "body": "owner question to withdraw",
            }),
        )
        .expect("owning caller may post second ask");
        assert_eq!(res["ok"], true);

        // 5. waylode_inbox_answer
        let res = super::super::handle_tool_call(
            "waylode_inbox_answer",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "thread_key": "owner-thread-answer",
                "body": "owner answer",
            }),
        )
        .expect("owning caller may answer ask");
        assert_eq!(res["ok"], true);

        // 6. waylode_inbox_withdraw
        let res = super::super::handle_tool_call(
            "waylode_inbox_withdraw",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "thread_key": "owner-thread-withdraw",
                "reason": "no longer needed",
            }),
        )
        .expect("owning caller may withdraw ask");
        assert_eq!(res["ok"], true);

        // 7. waylode_kickoff_agent
        let kickoff = |task: &str, files: Option<Value>| {
            let mut args = json!({
                "repo_path": repo_str,
                "from_agent": "claude:owner",
                "to_agent": "claude:other",
                "task_id": task,
                "isolate_worktree": false,
            });
            if let Some(files) = files {
                args["claimed_files"] = files;
            }
            super::super::handle_tool_call("waylode_kickoff_agent", &args)
                .expect("owning caller may kick off agent")
        };
        // Step 2 handed the target a file, and no session of it runs: the claim is for this
        // launch, which keeps it although it names no files.
        let first = kickoff("task-owner-1", None);
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(
            first["claim"]["claimed_files"],
            json!(["src/owned.rs"]),
            "{first}"
        );
        // The same kickoff again changes nothing.
        let again = kickoff("task-owner-1", None);
        assert_eq!(again["ok"], true, "{again}");
        // Now the claim is that launch's, whose session may be starting. Another kickoff of the
        // same agent is held by it, as its lane and as its run, because it would replace it.
        let held = kickoff("task-owner-2", None);
        assert_eq!(held["ok"], false, "{held}");
        assert_eq!(held["refused"], true, "{held}");
        assert_eq!(held["code"], "preflight_conflict", "{held}");
        let hits = &held["preflight"]["claim_hits"];
        let holders: Vec<_> = hits
            .as_array()
            .into_iter()
            .flatten()
            .map(|hit| hit["holder"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(holders.len(), 2, "{held}");
        assert!(holders.contains(&"run:claude:other"), "{held}");
        assert_eq!(
            hits[0]["overlapping_files"],
            json!(["src/owned.rs"]),
            "{held}"
        );
        assert_eq!(held["task_updated"], false, "{held}");
        // With files nobody holds, it goes through.
        let res = kickoff("task-owner-2", Some(json!(["src/kickoff.rs"])));
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["claim"]["agent_id"], "claude:other", "{res}");

        // 8. waylode_worktree_release
        let res = super::super::handle_tool_call(
            "waylode_worktree_release",
            &json!({
                "repo_path": repo_str,
                "agent_id": "claude:owner",
            }),
        )
        .expect("owning caller may release lane");
        assert_eq!(res["ok"], true);
        assert_eq!(res["released"], true);

        // 9. handle_agent_deregister
        let res = handle_agent_deregister(super::super::AgentDeregisterArgs {
            repo_path: repo_str.clone(),
            peer_id: "claude:owner".into(),
            release_lane: Some(true),
        })
        .expect("owning caller may deregister itself");
        assert_eq!(res["ok"], true);
        assert_eq!(res["removed"], true);
    }

    #[test]
    fn in_process_and_unbound_peers_remain_callable_by_mcp_write_handlers() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();

        // Desktop app in-process peer (pid == std::process::id(), session-bound, no TestAncestor).
        let self_pid = std::process::id();
        let self_start_ns = crate::workbench::process_birth::started_unix_nanos(self_pid);
        register_test_peer(
            &repo_str,
            "claude:desktop",
            Some("33333333-3333-4333-8333-333333333333"),
            self_pid,
            self_start_ns,
        );
        let res = super::super::handle_tool_call(
            "waylode_worktree_claim",
            &json!({
                "repo_path": repo_str,
                "agent_id": "claude:desktop",
                "branch": "main",
                "claimed_files": ["src/app.rs"],
            }),
        )
        .expect("in-process peer may claim lane");
        assert_eq!(res["ok"], true);
        let res = handle_agent_deregister(super::super::AgentDeregisterArgs {
            repo_path: repo_str.clone(),
            peer_id: "claude:desktop".into(),
            release_lane: Some(true),
        })
        .expect("in-process peer may deregister");
        assert_eq!(res["removed"], true);

        // Unbound peer (provider_session_id == None, live foreign pid).
        let other = StandInProcess::spawn();
        let other_pid = other.pid();
        let other_start_ns = crate::workbench::process_birth::started_unix_nanos(other_pid);
        register_test_peer(&repo_str, "claude:unbound", None, other_pid, other_start_ns);
        let res = super::super::handle_tool_call(
            "waylode_worktree_send_message",
            &json!({
                "repo_path": repo_str,
                "from_agent": "claude:unbound",
                "body": "unbound note",
            }),
        )
        .expect("unbound peer remains callable");
        assert_eq!(res["ok"], true);
        let res = handle_agent_deregister(super::super::AgentDeregisterArgs {
            repo_path: repo_str,
            peer_id: "claude:unbound".into(),
            release_lane: Some(true),
        })
        .expect("unbound peer may deregister");
        assert_eq!(res["removed"], true);
    }

    #[test]
    fn a_role_two_live_peers_hold_is_open_to_both_and_to_nobody_else() {
        const SECOND_SID: &str = "99999999-9999-4999-8999-999999999902";
        let holder = |id: &str, sid: &str, pid: u32| {
            let mut peer = live_peer(id, Some(sid), Some(pid), "live");
            peer.record.role = Some("reviewer".into());
            peer
        };
        let as_process = |pid: u32| CallerIdentity {
            anc_pid: Some(pid),
            ..anonymous_caller()
        };
        let mut peers = vec![
            holder("claude:one", READER_SID, 101),
            holder("claude:two", SECOND_SID, 102),
            live_peer(
                "claude:three",
                Some("99999999-9999-4999-8999-999999999903"),
                Some(103),
                "live",
            ),
        ];
        for pid in [101, 102] {
            refuse_spoofed_sender(&as_process(pid), &peers, "reviewer")
                .expect("a proven holder of the role acts in it");
        }
        for caller in [as_process(103), as_process(104), anonymous_caller()] {
            let err = refuse_spoofed_sender(&caller, &peers, "reviewer")
                .expect_err("only a holder of the role acts in it");
            assert!(err.contains("sender_spoof_refused"), "{err}");
        }
        // Sharing a role does not open the other holder's own names.
        for name in ["claude:two", SECOND_SID] {
            assert!(
                refuse_spoofed_sender(&as_process(101), &peers, name).is_err(),
                "{name}"
            );
        }
        // A peer called what the role is called keeps its name.
        peers.push(live_peer(
            "reviewer",
            Some("99999999-9999-4999-8999-999999999904"),
            Some(105),
            "live",
        ));
        assert!(refuse_spoofed_sender(&as_process(101), &peers, "reviewer").is_err());
    }

    #[test]
    fn a_running_peer_is_not_taken_over_by_registering_its_name() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let stamp = crate::workbench::process_birth::started_unix_nanos;
        let victim_sid = "55555555-5555-4555-8555-555555555501";
        let register = |extra: Value| {
            let mut args = json!({ "repo_path": repo_str, "provider": "claude" });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        let record = |peer_id: &str| {
            agent_bus::list_stored_peers(&repo_str)
                .unwrap()
                .into_iter()
                .find(|p| p.peer_id == peer_id)
        };

        let victim = StandInProcess::spawn();
        let intruder = StandInProcess::spawn();
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some(victim_sid),
            victim.pid(),
            stamp(victim.pid()),
        );
        let before = record("claude:victim").unwrap();

        // Whether the intruder's own process is found or not, and whichever key names the
        // victim, the record stays the victim's.
        let anonymous = [
            json!({ "peer_id": "claude:victim", "pid": intruder.pid() }),
            json!({ "peer_id": "claude:mine", "provider_session_id": victim_sid, "pid": intruder.pid() }),
            json!({ "peer_id": "claude:victim", "terminal_session_id": "term-1-1" }),
            json!({ "peer_id": "claude:victim", "run_id": "run-1" }),
            json!({ "peer_id": "claude:victim", "provider_session_id": victim_sid, "claimed_files": ["src/a.rs"] }),
        ];
        for bound in [false, true] {
            let _ancestor = bound.then(|| TestAncestor::bind(intruder.pid()));
            for attempt in &anonymous {
                let err = register(attempt.clone()).expect_err("a live peer must keep its record");
                assert!(err.contains("peer_takeover_refused"), "{attempt}: {err}");
                assert_eq!(record("claude:victim").as_ref(), Some(&before), "{attempt}");
            }
            let err = require_caller_is(&repo_str, "claude:victim")
                .expect_err("the intruder is still not the victim");
            assert!(err.contains("sender_spoof_refused"), "{err}");
        }

        // A peer the app itself runs is no exception for a caller known to be another.
        let hosted_sid = "55555555-5555-4555-8555-555555555504";
        let known_sid = "55555555-5555-4555-8555-555555555505";
        let app = std::process::id();
        register_test_peer(
            &repo_str,
            "claude:hosted",
            Some(hosted_sid),
            app,
            stamp(app),
        );
        let known = StandInProcess::spawn();
        register_test_peer(
            &repo_str,
            "claude:known",
            Some(known_sid),
            known.pid(),
            stamp(known.pid()),
        );
        {
            let _ancestor = TestAncestor::bind(known.pid());
            let err = register(json!({ "peer_id": "claude:hosted", "pid": known.pid() }))
                .expect_err("another proven session must not take the app's peer");
            assert!(err.contains("peer_takeover_refused"), "{err}");
        }

        // The same bindings again change nobody's identity.
        register(json!({ "peer_id": "claude:victim", "provider_session_id": victim_sid }))
            .expect("a refresh with the bindings already held");
        // A first registration, then the same proven caller again, with a new terminal.
        let first = json!({ "peer_id": "claude:new", "pid": intruder.pid(),
            "provider_session_id": "55555555-5555-4555-8555-555555555502" });
        register(first.clone()).expect("a first registration");
        {
            let _ancestor = TestAncestor::bind(intruder.pid());
            let mut again = first;
            again["terminal_session_id"] = json!("term-2-2");
            register(again).expect("the same proven caller may change its own record");
        }
        assert_eq!(
            record("claude:new").unwrap().terminal_session_id.as_deref(),
            Some("term-2-2")
        );
        // A peer whose process ended gives its name up.
        drop(victim);
        let mut heir = json!({ "peer_id": "claude:victim", "pid": intruder.pid(),
            "provider_session_id": "55555555-5555-4555-8555-555555555503" });
        let err = register(heir.clone()).expect_err("that process is a running peer's");
        assert!(err.contains("leave pid out"));
        let next = StandInProcess::spawn();
        heir["pid"] = json!(next.pid());
        register(heir).expect("a dead peer may be replaced");
        assert_eq!(record("claude:victim").unwrap().pid, Some(next.pid()));
    }

    /// The hooks, the app and this server each spell a checkout their own way,
    /// most of all on Windows. The folder decides, and another one is a change.
    #[test]
    fn a_refresh_is_known_by_its_folder_not_by_how_the_folder_is_written() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let elsewhere = tempfile::tempdir().unwrap();
        let peer = StandInProcess::spawn();
        let start = crate::workbench::process_birth::started_unix_nanos(peer.pid());
        let sid = "55555555-5555-4555-8555-555555555701";
        let hold = |worktree: &str| {
            register_test_peer_in(
                &repo_str,
                worktree,
                "claude:held",
                Some(sid),
                peer.pid(),
                start,
            );
        };
        let register = |extra: Value| {
            let mut args = json!({ "repo_path": repo_str, "provider": "claude" });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        let stored = || agent_bus::list_stored_peers(&repo_str).unwrap();
        let same_ids = json!({ "peer_id": "claude:held", "provider_session_id": sid });

        let canonical = repo.path().canonicalize().unwrap();
        for written in [
            repo_str.clone(),
            format!("{repo_str}/."),
            canonical.to_string_lossy().into_owned(),
        ] {
            hold(&written);
            register(same_ids.clone()).unwrap_or_else(|_| panic!("the same ids from {written}"));
            // Recorded as `git worktree list` gives it, for whoever reads it next.
            assert_eq!(
                stored()[0].worktree_path,
                crate::engine::process::canonicalize_plain(&canonical)
                    .unwrap()
                    .to_string_lossy(),
            );
        }

        for other in [
            elsewhere.path().to_string_lossy().into_owned(),
            format!("{repo_str}/gone"),
        ] {
            hold(&other);
            let before = stored();
            let err = register(same_ids.clone()).expect_err("another folder is a change");
            assert!(err.contains("peer_takeover_refused"), "{other}");
            assert_eq!(stored(), before, "{other}");
        }
    }

    /// The calls Claude Code, Codex and Cursor make: their ids and no process id.
    #[test]
    fn an_agent_that_registered_with_only_its_ids_can_update_itself() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let register = |args: Value| {
            let mut args = args;
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        let stored = |peer: &str| {
            agent_bus::list_stored_peers(&repo_str)
                .unwrap()
                .into_iter()
                .find(|p| p.peer_id == peer)
                .unwrap()
        };
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555556{n:02}");
        let shapes = [
            (
                "claude",
                json!({ "provider": "claude", "peer_id": "claude:one",
                "provider_session_id": sid(1), "branch": "main", "wake_mode": "boundary" }),
            ),
            (
                "codex",
                json!({ "provider": "codex", "peer_id": "codex:two", "role": "builder" }),
            ),
            (
                "cursor",
                json!({ "provider": "cursor", "peer_id": "cursor:three",
                "provider_session_id": sid(3) }),
            ),
        ];
        let stranger = StandInProcess::spawn();
        let mut processes = Vec::new();
        for (kind, first) in shapes {
            let process = StandInProcess::spawn();
            let peer = first["peer_id"].as_str().unwrap().to_owned();
            TEST_ANCESTOR_KIND.with(|cell| cell.set(kind));
            let update = |role: &str| {
                let mut args = first.clone();
                args["role"] = json!(role);
                args["branch"] = json!("feat/x");
                args["status_note"] = json!("halfway");
                register(args)
            };
            {
                let _ancestor = TestAncestor::bind(process.pid());
                register(first.clone()).expect(kind);
                assert_eq!(stored(&peer).pid, Some(process.pid()), "{kind}");
                update("reviewer").expect("its own record");
                let now = stored(&peer);
                assert_eq!(now.role.as_deref(), Some("reviewer"));
                assert_eq!(now.branch.as_deref(), Some("feat/x"));
            }
            let _ancestor = TestAncestor::bind(stranger.pid());
            let err = update("boss").expect_err("someone else's record");
            assert!(err.contains("peer_takeover_refused"));
            assert!(
                err.contains("registering first"),
                "the refusal must say how to get in"
            );
            assert_eq!(stored(&peer).role.as_deref(), Some("reviewer"));
            processes.push(process);
        }
        // Several sessions of one Codex process are each their own peer.
        TEST_ANCESTOR_KIND.with(|cell| cell.set("codex"));
        let shared = StandInProcess::spawn();
        let _ancestor = TestAncestor::bind(shared.pid());
        for round in ["first", "second"] {
            for n in [7, 8] {
                let peer = format!("codex:thread-{n}");
                register(json!({ "provider": "codex", "peer_id": peer,
                    "provider_session_id": sid(n), "role": format!("{round}-{n}") }))
                .unwrap_or_else(|_| panic!("{round} {n}"));
                assert_eq!(stored(&peer).role, Some(format!("{round}-{n}")));
            }
        }
        // An agent that registers one of another kind does not become it.
        register(json!({ "provider": "claude", "peer_id": "claude:helper" })).unwrap();
        assert_eq!(stored("claude:helper").pid, None);
        TEST_ANCESTOR_KIND.with(|cell| cell.set("claude"));
    }

    /// `/clear` starts another session in the same process, and with no hook to say so the
    /// agent says it itself, under the name it had or a new one.
    #[test]
    fn an_agent_can_register_the_session_a_clear_gave_it() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555559{n:02}");
        let call = |tool: &str, args: Value| {
            let mut args = args;
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let register = |peer: &str, n: u8| {
            call(
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": peer, "provider_session_id": sid(n),
                    "claimed_files": ["src/a.rs"] }),
            )
        };
        let process = StandInProcess::spawn();
        let ancestor = TestAncestor::bind(process.pid());
        register("claude:one", 1).expect("a first registration");
        register("claude:one", 2).expect("the same name after /clear");
        register("claude:two", 3).expect("another name after /clear");
        register("claude:two", 3).expect("and again");
        for (peer, n) in [("claude:one", 2), ("claude:two", 3)] {
            let stored = agent_bus::list_stored_peers(&repo_str).unwrap();
            let record = stored.iter().find(|p| p.peer_id == peer).unwrap();
            assert_eq!(record.provider_session_id, Some(sid(n)), "{peer}");
            assert_eq!(record.pid, Some(process.pid()), "{peer}");
            require_caller_is(&repo_str, peer).expect(peer);
        }
        // Each name is the agent's in full, whichever session its process is found under first.
        for (peer, n) in [("claude:one", 2), ("claude:two", 3)] {
            call(
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": peer, "role": "builder" }),
            )
            .unwrap_or_else(|_| panic!("{peer} by its name alone"));
            let read = call(
                "waylode_agent_inbox",
                json!({ "for_peer": peer, "provider_session_id": sid(n), "ack": true }),
            )
            .unwrap_or_else(|_| panic!("{peer} reads its inbox"));
            assert!(read["ack_error"].is_null(), "{peer}: {read}");
        }

        drop(ancestor);
        let stranger = StandInProcess::spawn();
        let ancestor = TestAncestor::bind(stranger.pid());
        for (peer, n) in [("claude:one", 4), ("claude:two", 3), ("claude:other", 2)] {
            let err = register(peer, n).expect_err("it is running");
            assert!(err.contains("peer_takeover_refused"), "{peer}");
        }
        drop(ancestor);

        let _ancestor = TestAncestor::bind(process.pid());
        for peer in ["claude:two", "claude:one"] {
            let gone = call("waylode_agent_deregister", json!({ "peer_id": peer }))
                .unwrap_or_else(|_| panic!("{peer} signs off"));
            assert_eq!(gone["removed_peer_ids"], json!([peer]), "{gone}");
        }
    }

    /// Two Claude Code agents with the role "reviewer". The first claimed `src/a.rs` as
    /// `claude:one` and `src/r.rs` as the reviewer, and then a `/clear` gave it another session.
    /// `check` gets a way to call a tool as either, and the repository.
    fn with_a_cleared_agent(
        check: impl Fn(&dyn Fn(bool, &str, Value) -> Result<Value, String>, &str),
    ) {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555556{n:02}");
        let (one, other) = (StandInProcess::spawn(), StandInProcess::spawn());
        let call = |first: bool, tool: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(if first { one.pid() } else { other.pid() });
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let register = |first: bool, session: u8, mut args: Value| {
            args["provider"] = json!("claude");
            args["peer_id"] = json!(if first { "claude:one" } else { "claude:other" });
            args["provider_session_id"] = json!(sid(session));
            call(first, "waylode_agent_register", args).expect("registers its own session");
        };
        let reviewer = json!({ "role": "reviewer" });
        register(
            true,
            1,
            json!({ "role": "reviewer", "claimed_files": ["src/a.rs"] }),
        );
        call(
            true,
            "waylode_worktree_claim",
            json!({ "agent_id": "reviewer", "branch": "main", "claimed_files": ["src/r.rs"] }),
        )
        .expect("claims under its role");
        register(false, 2, reviewer);
        register(true, 3, json!({}));
        for lane in agent_bus::list_lanes(&repo_str).unwrap() {
            assert!(lane.session_id.is_some(), "{lane:?}");
        }
        check(&call, &repo_str);
    }

    /// What a hook records of session `sid` in `process`: a turn state, and for an end the reason
    /// Claude Code gave.
    fn hook_records(repo_str: &str, process: u32, sid: &str, state: &str, reason: Option<&str>) {
        agent_bus::upsert_peer_with_meta(
            repo_str,
            PeerRichUpsert {
                base: PeerUpsert {
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid.into()),
                    turn_state: Some(state.into()),
                    pid: Some(process),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(process),
                    ..Default::default()
                },
                end_reason: reason.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap();
    }

    /// What the hooks record when a `/clear` ends session `from` of `process` and starts `to`: the
    /// one is over, the other waits for its prompt.
    fn hooks_record_a_clear(repo_str: &str, process: u32, from: &str, to: &str) {
        hook_records(repo_str, process, from, "exited", Some("clear"));
        hook_records(repo_str, process, to, "idle", None);
    }

    /// `claude` can start several sessions as its own children, and all of them are recorded with
    /// its process. One that ended for good, or that cannot be told from the others, is over
    /// although that process runs: its name is no sibling's, and the next kickoff gets it.
    #[test]
    fn a_session_that_ended_under_a_shared_process_is_over() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555553{n:02}");
        let too_long = "clear".repeat(400);
        // How the worker ended, and whether `/clear` gave it another session beside its sibling's,
        // or that one ended too.
        for (reason, then) in [
            (None, None),
            (Some("other"), None),
            (Some("prompt_input_exit"), None),
            (Some("Clear"), None),
            (Some(too_long.as_str()), None),
            (Some("clear"), Some(("idle", None))),
            (Some("clear"), Some(("exited", Some("other")))),
        ] {
            let case = format!("{:?} then {then:?}", reason.map(|r| &r[..r.len().min(20)]));
            let repo = crate::test_support::git_repo();
            crate::test_support::trust_repo(repo.path());
            let repo_str = repo.path().to_string_lossy().into_owned();
            let (parent, lead) = (StandInProcess::spawn(), StandInProcess::spawn());
            let call = |process: &StandInProcess, tool: &str, mut args: Value| {
                let _ancestor = TestAncestor::bind(process.pid());
                args["repo_path"] = json!(repo_str);
                super::super::handle_tool_call(tool, &args)
            };
            call(
                &parent,
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": "claude:worker",
                    "provider_session_id": sid(1), "claimed_files": ["src/a.rs"] }),
            )
            .unwrap();
            hook_records(&repo_str, parent.pid(), &sid(1), "exited", reason);
            hook_records(&repo_str, parent.pid(), &sid(2), "working", None);
            if let Some((state, reason)) = then {
                hook_records(&repo_str, parent.pid(), &sid(3), state, reason);
            }

            for (tool, args) in [
                (
                    "waylode_agent_send",
                    json!({ "from_peer": "claude:worker", "to_peer": "all", "body": "hello" }),
                ),
                (
                    "waylode_worktree_release",
                    json!({ "agent_id": "claude:worker" }),
                ),
                (
                    "waylode_agent_register",
                    json!({ "provider": "claude", "peer_id": "claude:sibling",
                        "provider_session_id": sid(1), "end_reason": "clear" }),
                ),
            ] {
                let got = call(&parent, tool, args);
                assert!(got.is_err(), "{case}: a sibling's {tool}");
            }
            let kickoff = call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": "claude:lead", "to_agent": "claude:worker",
                    "task_id": "next", "branch": "feat/next", "isolate_worktree": false,
                    "claimed_files": ["src/b.rs"] }),
            )
            .unwrap_or_else(|_| panic!("{case}: the worker is gone"));
            assert_eq!(kickoff["ok"], true, "{case}: {kickoff}");
        }
    }

    /// The agent goes on without its name, and nobody reads the mailbox of the session it had. The
    /// refusal names the one to ask, and what it says to do frees the name.
    #[test]
    fn a_kickoff_held_by_a_cleared_worker_says_whom_to_ask_and_how_to_go_on() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555554{n:02}");
        let now = format!("claude:{}", sid(2));
        for signs_off in [true, false] {
            let repo = crate::test_support::git_repo();
            crate::test_support::trust_repo(repo.path());
            let repo_str = repo.path().to_string_lossy().into_owned();
            let [worker, lead, next] = [(); 3].map(|()| StandInProcess::spawn());
            let call = |process: &StandInProcess, tool: &str, mut args: Value| {
                let _ancestor = TestAncestor::bind(process.pid());
                args["repo_path"] = json!(repo_str);
                super::super::handle_tool_call(tool, &args)
            };
            let kickoff = || {
                call(
                    &lead,
                    "waylode_kickoff_agent",
                    json!({ "from_agent": "claude:lead", "to_agent": "claude:worker",
                        "task_id": "next", "branch": "feat/next", "isolate_worktree": false,
                        "claimed_files": ["src/a.rs"] }),
                )
            };
            let register = |process: &StandInProcess, n: u8| {
                call(
                    process,
                    "waylode_agent_register",
                    json!({ "provider": "claude", "peer_id": "claude:worker",
                        "provider_session_id": sid(n) }),
                )
            };
            register(&worker, 1).unwrap();
            call(
                &worker,
                "waylode_worktree_claim",
                json!({ "agent_id": "claude:worker", "branch": "main", "claimed_files": ["src/a.rs"] }),
            )
            .unwrap();
            let err = kickoff().expect_err("it is running");
            assert!(err.contains("send it a message or a handoff"));

            // Between the two hooks, no peer has the process.
            hook_records(&repo_str, worker.pid(), &sid(1), "exited", Some("clear"));
            let err = kickoff().expect_err("its process goes on");
            assert!(err.contains("claims_held"));
            assert!(err.contains("under no peer that can be named"));

            hook_records(&repo_str, worker.pid(), &sid(2), "idle", None);
            let err = kickoff().expect_err("its process goes on");
            assert!(err.contains("claims_held"));
            assert!(err.contains(&format!("goes on as '{now}'")));
            assert!(err.contains(&format!("ask '{now}' to register")));
            assert!(err.contains("waylode_agent_deregister"));
            assert!(!err.contains("send it a message"));

            let send = |to: &str| {
                let args = json!({ "from_peer": "claude:lead", "to_peer": to, "body": "next?" });
                call(&lead, "waylode_agent_send", args).unwrap()
            };
            let unread = send("claude:worker");
            assert_ne!(unread["liveness"], "live", "{unread}");
            assert_eq!(unread["delivery_outcome"], "requires_resume", "{unread}");
            assert_eq!(send(&now)["liveness"], "live");

            if signs_off {
                let gone = call(
                    &worker,
                    "waylode_agent_deregister",
                    json!({ "peer_id": "claude:worker" }),
                )
                .expect("its own name");
                assert_eq!(gone["lane_released"], true, "{gone}");
                assert_eq!(kickoff().expect("the name is free")["ok"], true);
                register(&next, 3).expect("the next worker has the name");
            } else {
                register(&worker, 2).expect("its own name");
                let err = kickoff().expect_err("it is running");
                assert!(err.contains("send it a message or a handoff"));
                assert_eq!(send("claude:worker")["liveness"], "live");
            }
        }
    }

    /// The record of the session that a `/clear` ended says `exited`, and the worker goes on.
    #[test]
    fn a_worker_that_a_hook_saw_cleared_keeps_its_claims_its_name_and_its_mail() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555552{n:02}");
        let (worker, lead) = (StandInProcess::spawn(), StandInProcess::spawn());
        let call = |process: &StandInProcess, tool: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let register = |process: &StandInProcess, peer: &str, n: u8| {
            call(
                process,
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": peer, "provider_session_id": sid(n) }),
            )
        };
        let kickoff = |branch: &str| {
            call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": "claude:lead", "to_agent": "claude:worker",
                    "task_id": branch, "branch": branch, "isolate_worktree": false,
                    "claimed_files": ["src/a.rs"] }),
            )
        };
        let lane = || {
            let mut lanes = agent_bus::list_lanes(&repo_str).unwrap();
            assert_eq!(lanes.len(), 1, "{lanes:?}");
            lanes.remove(0)
        };
        let held = |branch: &str| {
            let err = kickoff(branch).expect_err("the worker is running");
            assert!(err.contains("claims_held"), "{branch}");
            assert_eq!(lane().branch, "feat/one");
        };
        let read_inbox = |process: &StandInProcess| {
            call(
                process,
                "waylode_agent_inbox",
                json!({ "for_peer": "claude:worker", "ack": true }),
            )
        };

        register(&lead, "claude:lead", 9).unwrap();
        assert_eq!(kickoff("feat/one").unwrap()["ok"], true);
        register(&worker, "claude:worker", 1).unwrap();
        held("feat/two");
        hooks_record_a_clear(&repo_str, worker.pid(), &sid(1), &sid(2));
        held("feat/three");

        // Its name, mail and claims are its own, and nobody else's.
        let read = read_inbox(&worker).unwrap();
        assert!(read["ack_error"].is_null(), "{read}");
        read_inbox(&lead).expect_err("another agent's mail");
        let release = |process| {
            let agent = json!({ "agent_id": "claude:worker" });
            call(process, "waylode_worktree_release", agent)
        };
        release(&lead).expect_err("another agent's claims");
        for (peer, n) in [("claude:worker", 9), ("claude:worker", 8)] {
            register(&lead, peer, n).expect_err("another agent's name");
        }

        // Mail goes to the session that reads it, by a word for the kind of agent too.
        let live: Vec<_> = agent_bus::list_reconciled_peers(&repo_str)
            .unwrap()
            .into_iter()
            .filter(|p| p.liveness == "live")
            .filter_map(|p| p.record.provider_session_id)
            .collect();
        assert_eq!(live, [sid(2), sid(9)]);

        // It says which session it has now, by its name alone or in full, and all of it moves.
        for by_name in [true, false] {
            let args = if by_name {
                json!({ "peer_id": "claude:worker" })
            } else {
                json!({ "provider": "claude", "peer_id": "claude:worker",
                    "provider_session_id": sid(2) })
            };
            call(&worker, "waylode_agent_register", args).expect("its own name");
            let stored = agent_bus::list_stored_peers(&repo_str).unwrap();
            let record = stored
                .iter()
                .find(|p| p.peer_id == "claude:worker")
                .unwrap();
            assert_eq!(record.provider_session_id, Some(sid(2)), "{record:?}");
        }
        held("feat/four");
        assert_eq!(release(&worker).unwrap()["released"], true);

        // Once the process is gone too, the name is free.
        assert_eq!(kickoff("feat/one").unwrap()["ok"], true);
        hooks_record_a_clear(&repo_str, worker.pid(), &sid(2), &sid(3));
        drop(worker);
        assert_eq!(kickoff("feat/five").unwrap()["ok"], true);
        assert_eq!(lane().branch, "feat/five");
    }

    /// The worker of a cleared session has taken another name when a kickoff to its first one is
    /// refused. What the refusal says to do leaves one record, which has both names, their claims
    /// and their mail, also after the next `/clear`; and no registration brings a session back.
    #[test]
    fn a_cleared_worker_with_another_name_takes_its_first_one_back() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555551{n:02}");
        let (worker, lead) = (StandInProcess::spawn(), StandInProcess::spawn());
        let call = |process: &StandInProcess, tool: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let names = ["claude:worker", "claude:two"];
        let register = |process: &StandInProcess, peer: &str, n: u8, file: &str| {
            call(
                process,
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": peer, "provider_session_id": sid(n),
                    "claimed_files": [file] }),
            )
            .unwrap_or_else(|e| panic!("{peer}: {}", refusal_code(&e)))
        };
        let by_name = || {
            let args = json!({ "provider": "claude", "peer_id": "claude:worker" });
            call(&worker, "waylode_agent_register", args).unwrap()["peer"].clone()
        };
        let kickoff = |to: &str| {
            call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": "claude:lead", "to_agent": to, "task_id": "next",
                    "branch": "feat/next", "isolate_worktree": false,
                    "claimed_files": ["src/a.rs"] }),
            )
        };
        let send = |process: &StandInProcess, from: &str, to: &str, body: &str| {
            let args = json!({ "from_peer": from, "to_peer": to, "body": body });
            call(process, "waylode_agent_send", args)
        };
        let release = |process: &StandInProcess, name: &str| {
            let args = json!({ "agent_id": name });
            call(process, "waylode_worktree_release", args)
        };

        register(&lead, "claude:lead", 9, "src/lead.rs");
        register(&worker, "claude:worker", 1, "src/a.rs");
        hooks_record_a_clear(&repo_str, worker.pid(), &sid(1), &sid(2));
        send(&lead, "claude:lead", "claude:worker", "to the worker").unwrap();
        register(&worker, "claude:two", 2, "src/b.rs");
        send(&lead, "claude:lead", "claude:two", "to two").unwrap();

        let err = kickoff("claude:worker").expect_err("its process goes on");
        let advice = "ask 'claude:two' to register with peer_id \"claude:worker\" again";
        assert!(err.contains(advice));
        assert!(!err.contains("provider_session_id"));

        let now = by_name();
        assert_eq!(now["provider_session_id"], json!(sid(2)), "{now}");
        assert_eq!(now["turn_state"], "running", "{now}");
        let stored = agent_bus::list_stored_peers(&repo_str).unwrap();
        let ids: Vec<_> = stored.iter().map(|p| p.peer_id.as_str()).collect();
        assert_eq!(ids, ["claude:lead", "claude:worker"], "{stored:?}");

        // Both names are the worker's, and nobody else's, now and after the next `/clear`.
        for cleared in [false, true] {
            if cleared {
                hooks_record_a_clear(&repo_str, worker.pid(), &sid(2), &sid(3));
            }
            for name in names {
                let case = format!("{name}, cleared: {cleared}");
                let err = kickoff(name).expect_err(&case);
                assert!(err.contains("claims_held"), "{case}");
                assert_eq!(err.contains("send it a message"), !cleared, "{case}");
                send(&worker, name, "claude:lead", "hello").expect(&case);
                send(&lead, name, "all", "hello").expect_err(&case);
                release(&lead, name).expect_err(&case);
                let inbox = |process: &StandInProcess, ack: bool| {
                    let args = json!({ "for_peer": name, "ack": ack });
                    call(process, "waylode_agent_inbox", args)
                };
                inbox(&lead, true).expect_err(&case);
                let read = inbox(&worker, false).expect(&case).to_string();
                for body in ["to the worker", "to two"] {
                    assert!(read.contains(body), "{case}: {read}");
                }
            }
        }
        assert_eq!(by_name()["provider_session_id"], json!(sid(3)));
        let sent = send(&lead, "claude:lead", "claude:two", "still there?").unwrap();
        assert_eq!(sent["liveness"], "live", "{sent}");
        // The claims of the name it had meanwhile are released apart, or with those of its own.
        for name in names.into_iter().rev() {
            assert_eq!(release(&worker, name).unwrap()["released"], true, "{name}");
        }
    }

    /// Between the two hooks of a `/clear` nobody knows the session the agent has now. A
    /// registration without one changes nothing about the end of the old, unless the session scan
    /// shows it running; one that names the new session takes the claims along.
    #[test]
    fn a_registration_does_not_bring_an_ended_session_back() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555550{n:02}");
        let (worker, lead) = (StandInProcess::spawn(), StandInProcess::spawn());
        let register = |process: &StandInProcess, extra: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            let mut args = json!({ "repo_path": repo_str, "provider": "claude",
                "peer_id": "claude:worker" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            super::super::handle_tool_call("waylode_agent_register", &args)
                .unwrap_or_else(|e| panic!("the register call: {}", refusal_code(&e)))["peer"]
                .clone()
        };
        let session = |n: u8| json!({ "provider_session_id": sid(n) });
        register(
            &worker,
            json!({ "provider_session_id": sid(1), "claimed_files": ["src/a.rs"] }),
        );
        hook_records(&repo_str, worker.pid(), &sid(1), "exited", Some("clear"));
        for (process, args) in [
            (&worker, json!({})),
            (&worker, session(1)),
            // Another agent that says the peer is there.
            (&lead, session(1)),
        ] {
            let peer = register(process, args.clone());
            assert_eq!(peer["turn_state"], "exited", "{args}: {peer}");
            assert_eq!(peer["end_reason"], "clear", "{args}: {peer}");
        }
        {
            let _scan = ObservationOverride::set(claude_scan(vec![scanned_claude(
                &repo_str,
                &sid(1),
                worker.pid(),
            )]));
            let peer = register(&lead, session(1));
            assert_eq!(peer["turn_state"], "running", "{peer}");
            assert!(peer["end_reason"].is_null(), "{peer}");
        }

        hook_records(&repo_str, worker.pid(), &sid(1), "exited", Some("clear"));
        let err = {
            let _ancestor = TestAncestor::bind(lead.pid());
            refuse_replacing_claims(&repo_str, "claude:worker").expect_err("its process goes on")
        };
        assert!(err.contains("current provider_session_id"));
        let peer = register(&worker, session(2));
        assert_eq!(peer["turn_state"], "running", "{peer}");
        let lanes = agent_bus::list_lanes(&repo_str).unwrap();
        assert_eq!(lanes[0].session_id, Some(sid(2)), "{lanes:?}");

        // The agent that resumed the session in a process of its own does bring it back.
        hook_records(&repo_str, worker.pid(), &sid(2), "exited", Some("other"));
        drop(worker);
        let resumed = StandInProcess::spawn();
        let peer = register(&resumed, session(2));
        assert_eq!(peer["turn_state"], "running", "{peer}");
        assert_eq!(peer["pid"], json!(resumed.pid()), "{peer}");
    }

    /// The end of a session that no hook could write leaves its record as it was. Claude Code says
    /// which session its process runs, so the record is no second one there. The siblings that one
    /// process started are: Claude Code shows each in its own process.
    #[test]
    fn a_session_whose_end_was_missed_is_no_second_one() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555549{n:02}");
        for alone in [true, false] {
            let repo = crate::test_support::git_repo();
            crate::test_support::trust_repo(repo.path());
            let repo_str = repo.path().to_string_lossy().into_owned();
            let [worker, lead, child] = [(); 3].map(|()| StandInProcess::spawn());
            let call = |process: &StandInProcess, tool: &str, mut args: Value| {
                let _ancestor = TestAncestor::bind(process.pid());
                args["repo_path"] = json!(repo_str);
                super::super::handle_tool_call(tool, &args)
            };
            let register = |args: Value| call(&worker, "waylode_agent_register", args);
            // Its id sorts before those of the others, as the one that is found first.
            hook_records(&repo_str, worker.pid(), &sid(0), "idle", None);
            register(json!({ "provider": "claude", "peer_id": "claude:worker",
                "provider_session_id": sid(1), "claimed_files": ["src/a.rs"] }))
            .unwrap();
            hooks_record_a_clear(&repo_str, worker.pid(), &sid(1), &sid(2));
            let runs_in = if alone { &worker } else { &child };
            let _scan = ObservationOverride::set(claude_scan(vec![scanned_claude(
                &repo_str,
                &sid(2),
                runs_in.pid(),
            )]));

            let hello = json!({ "from_peer": "claude:worker", "to_peer": "all", "body": "hello" });
            let sent = call(&worker, "waylode_agent_send", hello);
            let kickoff = call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": "claude:lead", "to_agent": "claude:worker",
                    "task_id": "next", "branch": "feat/next", "isolate_worktree": false,
                    "claimed_files": ["src/a.rs"] }),
            );
            if !alone {
                sent.expect_err("a sibling's name");
                assert_eq!(kickoff.expect("the worker is gone")["ok"], true);
                continue;
            }
            sent.expect("its own name");
            let err = kickoff.expect_err("the worker is running");
            let now = format!("claude:{}", sid(2));
            assert!(err.contains(&format!("ask '{now}' to register")));
            let peer = register(json!({ "peer_id": "claude:worker" })).unwrap()["peer"].clone();
            assert_eq!(peer["provider_session_id"], json!(sid(2)), "{peer}");
            let lanes = agent_bus::list_lanes(&repo_str).unwrap();
            assert_eq!(lanes[0].session_id, Some(sid(2)), "{lanes:?}");
        }
    }

    /// Left with the session that ended, the claims would be nobody's.
    #[test]
    fn a_kickoff_does_not_replace_the_claims_of_an_agent_that_was_cleared() {
        with_a_cleared_agent(|call, repo_str| {
            let kickoff = json!({ "from_agent": "claude:other", "to_agent": "claude:one",
                "task_id": "t-1", "isolate_worktree": false, "claimed_files": ["src/b.rs"] });
            let err = call(false, "waylode_kickoff_agent", kickoff)
                .expect_err("the agent is running and holds claims");
            assert!(err.contains("claims_held"));
            let lanes = agent_bus::list_lanes(repo_str).unwrap();
            assert_eq!(lanes[0].claimed_files, ["src/a.rs"], "{lanes:?}");
        });
    }

    #[test]
    fn an_agent_that_was_cleared_releases_what_it_claimed_under_a_shared_role() {
        with_a_cleared_agent(|call, repo_str| {
            let release = |first| {
                let role = json!({ "agent_id": "reviewer" });
                call(first, "waylode_worktree_release", role)
            };
            let err = release(false).expect_err("the claims are not its own");
            assert!(err.contains("role_claims_refused"));
            let done = release(true).expect("its own claims");
            assert_eq!(done["released"], true, "{done}");
            assert_eq!(agent_bus::list_lanes(repo_str).unwrap().len(), 1);
        });
    }

    /// The first record can have the name its session gave it, which sorts before the one the
    /// agent chose after `/clear`.
    #[test]
    fn a_name_chosen_after_a_clear_keeps_the_new_session() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555554{n:02}");
        let process = StandInProcess::spawn();
        let _ancestor = TestAncestor::bind(process.pid());
        let call = |tool: &str, args: Value| {
            let mut args = args;
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
                .unwrap_or_else(|e| panic!("{tool}: {}", refusal_code(&e)))
        };
        call(
            "waylode_agent_register",
            json!({ "provider": "claude", "provider_session_id": sid(1) }),
        );
        call(
            "waylode_agent_register",
            json!({ "peer_id": "claude:two", "provider_session_id": sid(2), "role": "builder" }),
        );
        let updated = call(
            "waylode_agent_register",
            json!({ "peer_id": "claude:two", "status_note": "at it" }),
        );
        assert_eq!(updated["peer"]["status_note"], "at it", "{updated}");
        let sessions: Vec<_> = agent_bus::list_stored_peers(&repo_str)
            .unwrap()
            .into_iter()
            .map(|p| (p.peer_id, p.provider_session_id.unwrap()))
            .collect();
        let auto = format!("claude:{}", sid(1));
        assert_eq!(
            sessions,
            [(auto, sid(1)), ("claude:two".to_string(), sid(2))]
        );

        // Claims under a role are bound to the session that has it, not to the first record.
        assert_eq!(
            require_claims_owner(&repo_str, "builder").unwrap(),
            Some(sid(2))
        );
        let read = call(
            "waylode_agent_inbox",
            json!({ "for_peer": "claude:two", "ack": true }),
        );
        assert!(read["ack_error"].is_null(), "{read}");
        let gone = call(
            "waylode_agent_deregister",
            json!({ "peer_id": "claude:two" }),
        );
        assert_eq!(gone["removed_peer_ids"], json!(["claude:two"]), "{gone}");
    }

    /// A process cannot take the session another one runs, whether or not it is registered, nor
    /// while nobody can tell.
    #[test]
    fn a_session_another_process_runs_is_refused_to_a_newcomer_too() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555553{n:02}");
        let (me, theirs) = (StandInProcess::spawn(), StandInProcess::spawn());
        let elsewhere = claude_scan(vec![
            scanned_claude("/elsewhere", &sid(1), theirs.pid()),
            scanned_claude(&repo_str, &sid(2), me.pid()),
        ]);
        let mut blind = claude_scan(Vec::new());
        blind[0].ok = false;
        blind[0].error = "no access".into();
        let _ancestor = TestAncestor::bind(me.pid());
        let register = |scan: &crate::insights::live_sessions::Observation, n: u8, extra: Value| {
            let _seen = ObservationOverride::set(scan.clone());
            let mut args = json!({ "repo_path": repo_str, "provider": "claude",
                "peer_id": "claude:fresh", "provider_session_id": sid(n) });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        let refused = |scan, n, extra, why: &str| {
            let before = agent_bus::list_stored_peers(&repo_str).unwrap();
            let err = register(scan, n, extra).expect_err(why);
            assert!(err.contains(why), "the refusal must say {why}");
            assert_eq!(agent_bus::list_stored_peers(&repo_str).unwrap(), before);
        };
        // With no record yet, under any provider's name.
        refused(&elsewhere, 1, json!({}), "session_in_use");
        refused(
            &elsewhere,
            1,
            json!({ "provider": "codex", "peer_id": "codex:fresh", "pid": me.pid() }),
            "session_in_use",
        );
        refused(&blind, 1, json!({}), "session_unverified");
        refused(
            &blind,
            1,
            json!({ "provider": "codex", "peer_id": "codex:fresh" }),
            "session_unverified",
        );
        register(&elsewhere, 2, json!({})).expect("its own session");
        // And with one.
        refused(&elsewhere, 1, json!({}), "session_in_use");
        refused(&blind, 1, json!({}), "session_unverified");
        register(&blind, 2, json!({})).expect("the session it is recorded under");
    }

    /// An agent that is only seen to run keeps its process: a record made on it would hide the
    /// agent from the listing, and the next call could take its session.
    #[test]
    fn a_running_peers_process_is_not_given_to_another_record() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = "55555555-5555-4555-8555-555555555201";
        let (me, theirs) = (StandInProcess::spawn(), StandInProcess::spawn());
        let _seen = ObservationOverride::set(claude_scan(vec![scanned_claude(
            &repo_str,
            sid,
            theirs.pid(),
        )]));
        let _ancestor = TestAncestor::bind(me.pid());
        let register = |args: Value| {
            let mut args = args;
            args["repo_path"] = json!(repo_str);
            args["provider"] = json!("claude");
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        for args in [
            json!({ "peer_id": "claude:mine", "pid": theirs.pid() }),
            json!({ "pid": theirs.pid() }),
        ] {
            let err = register(args.clone()).expect_err("the process of a running peer");
            assert!(err.contains("peer_takeover_refused"), "{args}");
            assert!(err.contains("leave pid out"), "{args}");
        }
        assert!(agent_bus::list_stored_peers(&repo_str).unwrap().is_empty());
        register(json!({ "peer_id": "claude:mine", "pid": me.pid() })).expect("its own process");
        let err = register(json!({ "peer_id": "claude:mine", "provider_session_id": sid }))
            .expect_err("a running agent's session");
        assert!(err.contains("peer_takeover_refused"));
    }

    /// A process of the other hosts holds several sessions, each an agent of its own. One of
    /// another host is not among them.
    #[test]
    fn two_sessions_of_a_host_that_holds_several_share_its_process() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555558{n:02}");
        for (n, host) in ["agy", "codex", "cursor"].into_iter().enumerate() {
            let n = u8::try_from(n).unwrap() * 3;
            let shared = StandInProcess::spawn();
            let register = |provider: &str, n: u8| {
                let args = json!({ "repo_path": repo_str, "provider": provider,
                    "provider_session_id": sid(n), "pid": shared.pid() });
                super::super::handle_tool_call("waylode_agent_register", &args)
            };
            register(host, n).expect(host);
            register(host, n + 1).expect(host);
            let err = register("claude", n + 2).expect_err(host);
            assert!(err.contains("peer_takeover_refused"), "{host}");
            let there = agent_bus::list_reconciled_peers(&repo_str).unwrap();
            for n in [n, n + 1] {
                let peer = there
                    .iter()
                    .find(|p| p.record.provider_session_id == Some(sid(n)))
                    .unwrap_or_else(|| panic!("{host}: {there:?}"));
                assert_eq!(peer.liveness, "live", "{host}: {peer:?}");
            }
        }
    }

    /// Saying that one has a new session is not a way to another agent's: neither its session
    /// nor its name, running or not.
    #[test]
    fn a_new_session_opens_no_other_agents_record() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555557{n:02}");
        let (me, running, ended) = (
            StandInProcess::spawn(),
            StandInProcess::spawn(),
            StandInProcess::spawn(),
        );
        for (peer, n, process) in [
            ("claude:me", 1, &me),
            ("claude:running", 2, &running),
            ("claude:ended", 3, &ended),
        ] {
            register_test_peer(
                &repo_str,
                peer,
                Some(&sid(n)),
                process.pid(),
                crate::workbench::process_birth::started_unix_nanos(process.pid()),
            );
        }
        drop(ended);
        let stored = || agent_bus::list_stored_peers(&repo_str).unwrap();
        let before = stored();
        let _ancestor = TestAncestor::bind(me.pid());
        let register = |peer: &str, n: u8| {
            super::super::handle_tool_call(
                "waylode_agent_register",
                &json!({ "repo_path": repo_str, "provider": "claude", "peer_id": peer,
                    "provider_session_id": sid(n) }),
            )
        };
        for (peer, n) in [
            ("claude:me", 2),
            ("claude:me", 3),
            ("claude:new", 2),
            ("claude:new", 3),
            ("claude:running", 9),
            ("claude:ended", 2),
            ("claude:ended", 3),
        ] {
            register(peer, n).expect_err(&format!("{peer} with session {n} is another agent's"));
            assert_eq!(stored(), before, "{peer} {n}");
        }
        super::super::handle_tool_call(
            "waylode_agent_deregister",
            &json!({ "repo_path": repo_str, "peer_id": "claude:ended" }),
        )
        .expect_err("another agent's record");
        assert_eq!(stored(), before);
        // The name of an agent that is gone is free, with a session of one's own.
        let taken = register("claude:ended", 9).expect("nobody has the name");
        assert_eq!(taken["peer"]["provider_session_id"], json!(sid(9)));
        assert_eq!(taken["peer"]["pid"], json!(me.pid()));
    }

    /// The usual way to use a worker again, as it happens: the claims of the kickoff wait for the
    /// next agent with the name, and the hook of that agent has recorded its session under an
    /// automatic one before it registers.
    #[test]
    fn the_next_worker_takes_the_name_of_one_that_has_ended_and_its_claims() {
        for kind in ["claude", "codex"] {
            struct Kind;
            impl Drop for Kind {
                fn drop(&mut self) {
                    TEST_ANCESTOR_KIND.with(|cell| cell.set("claude"));
                }
            }
            let _kind = Kind;
            let repo = crate::test_support::git_repo();
            crate::test_support::trust_repo(repo.path());
            let repo_str = repo.path().to_string_lossy().into_owned();
            let sid = |n: u8| format!("55555555-5555-4555-8555-5555555545{n:02}");
            let name = format!("{kind}:worker");
            let [first, lead, next] = [(); 3].map(|()| StandInProcess::spawn());
            let call = |process: &StandInProcess, tool: &str, mut args: Value| {
                let _ancestor = TestAncestor::bind(process.pid());
                TEST_ANCESTOR_KIND.with(|cell| cell.set(kind));
                args["repo_path"] = json!(repo_str);
                super::super::handle_tool_call(tool, &args)
            };
            let register = |process: &StandInProcess, peer: &str, n: u8, mut args: Value| {
                args["provider"] = json!(kind);
                args["peer_id"] = json!(peer);
                args["provider_session_id"] = json!(sid(n));
                call(process, "waylode_agent_register", args)
            };
            register(&lead, &format!("{kind}:lead"), 9, json!({})).expect("the lead");
            register(&first, &name, 1, json!({ "role": "first-task" })).expect("the first worker");
            drop(first);
            let kickoff = call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": format!("{kind}:lead"), "to_agent": name, "task_id": "next",
                    "branch": "feat/next", "isolate_worktree": false,
                    "claimed_files": ["src/a.rs"] }),
            )
            .expect("the first worker is gone");
            assert!(kickoff["claim"]["owner_pid"].is_null(), "{kickoff}");

            agent_bus::upsert_peer(
                &repo_str,
                PeerUpsert {
                    provider: kind.into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid(2)),
                    turn_state: Some("idle".into()),
                    pid: Some(next.pid()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(next.pid()),
                    ..Default::default()
                },
            )
            .expect("the hook's write");
            if kind == "claude" {
                // Not with the session that has ended, which is the first worker's own.
                register(&next, &name, 1, json!({})).expect_err("another agent's session");
            }
            let peer =
                register(&next, &name, 2, json!({})).expect("the name is free")["peer"].clone();
            assert_eq!(peer["provider_session_id"], json!(sid(2)), "{peer}");
            assert!(peer["role"].is_null(), "nothing of the first one: {peer}");
            let ids: Vec<_> = agent_bus::list_stored_peers(&repo_str)
                .unwrap()
                .into_iter()
                .map(|p| p.peer_id)
                .collect();
            assert_eq!(ids, [format!("{kind}:lead"), name.clone()]);

            let read = call(
                &next,
                "waylode_agent_inbox",
                json!({ "for_peer": name, "ack": true }),
            )
            .expect("its own mail");
            assert!(read["ack_error"].is_null(), "{read}");
            let claimed = call(
                &next,
                "waylode_worktree_claim",
                json!({ "agent_id": name, "branch": "feat/next",
                    "claimed_files": ["src/a.rs", "src/b.rs"] }),
            )
            .expect("its own claims");
            assert_eq!(claimed["claim_conflicts"], json!([]), "{claimed}");
            let release = json!({ "agent_id": name });
            call(&lead, "waylode_worktree_release", release.clone()).expect_err("the worker's");
            let released =
                call(&next, "waylode_worktree_release", release).expect("its own claims");
            assert_eq!(released["released"], true, "{released}");
        }
    }

    /// A repository, and a way to register a Claude Code agent there from its own process.
    fn with_registrations(
        check: impl Fn(&dyn Fn(&StandInProcess, &str, &str, Value) -> Result<Value, String>, &str),
    ) {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let register = |process: &StandInProcess, peer: &str, sid: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            args["repo_path"] = json!(repo_str);
            args["provider"] = json!("claude");
            args["provider_session_id"] = json!(sid);
            args["peer_id"] = json!(peer);
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        check(&register, &repo_str);
    }

    /// A kickoff can use any name the ended worker had. An agent that no hook has recorded gets the
    /// name in the same way, and nothing else of the record.
    #[test]
    fn each_name_of_an_ended_agent_is_free_and_only_the_name() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555546{n:02}");
        for by_hook in [false, true] {
            with_registrations(|register, repo_str| {
                let [first, second, third] = [(); 3].map(|()| StandInProcess::spawn());
                let described = json!({ "role": "first-task", "status_note": "at it",
                    "terminal_session_id": "term-old", "run_id": "run-old" });
                register(&first, "claude:worker", &sid(1), described).expect("the first one");
                register(&first, "claude:reviewer", &sid(1), json!({})).expect("a rename");
                let taken = register(&second, "claude:worker", &sid(2), json!({}));
                taken.expect_err("it is running, under both names");
                drop(first);
                let joins = |process: &StandInProcess, peer: &str, n: u8| {
                    if by_hook {
                        hook_records(repo_str, process.pid(), &sid(n), "idle", None);
                    }
                    let now = register(process, peer, &sid(n), json!({}))
                        .unwrap_or_else(|_| panic!("{peer} is free, by hook: {by_hook}"));
                    assert_eq!(now["peer"]["provider_session_id"], json!(sid(n)), "{now}");
                    for of_the_first in ["role", "status_note", "terminal_session_id", "run_id"] {
                        assert!(now["peer"][of_the_first].is_null(), "{of_the_first}: {now}");
                    }
                };
                joins(&second, "claude:worker", 2);
                let stored = agent_bus::list_stored_peers(repo_str).unwrap();
                let left = stored.iter().find(|p| p.peer_id == "claude:reviewer");
                let left = left.expect("the ended one keeps the name nobody asked for");
                assert_eq!(left.role.as_deref(), Some("first-task"));
                assert!(left.former_ids.is_empty(), "{left:?}");
                joins(&third, "claude:reviewer", 3);
                assert_eq!(agent_bus::list_stored_peers(repo_str).unwrap().len(), 2);
            });
        }
    }

    /// The listing of a repository calls a session ended that was resumed in another one. Its name
    /// is not free while it runs there.
    #[test]
    fn the_name_of_an_agent_that_runs_in_another_repository_is_not_free() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555547{n:02}");
        with_registrations(|register, repo_str| {
            let [first, resumed, taker, newcomer] = [(); 4].map(|()| StandInProcess::spawn());
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            register(&first, "claude:first", &sid(1), json!({})).expect("its first name");
            let in_a_tab = json!({ "terminal_session_id": "term-old" });
            register(&first, "claude:worker", &sid(1), in_a_tab).expect("its name");
            drop(first);
            register(&taker, "claude:taker", &sid(2), json!({})).expect("another agent");
            let stored = || agent_bus::list_stored_peers(repo_str).unwrap();
            let before = stored();
            {
                let away = scanned_claude("/elsewhere", &sid(1), resumed.pid());
                let _scan = ObservationOverride::set(claude_scan(vec![away]));
                for (process, n) in [(&taker, 2), (&newcomer, 3)] {
                    for name in ["claude:worker", " claude:worker ", "claude:first"] {
                        let err = register(process, name, &sid(n), json!({}))
                            .expect_err("the agent runs in another repository");
                        assert!(err.contains("peer_takeover_refused"), "{name} {n}");
                        assert_eq!(stored(), before, "{name} {n}");
                    }
                }
                let by_terminal = register_without_a_name(repo_str, &newcomer);
                by_terminal.expect_err("the terminal of its record leads to the name");
                assert_eq!(stored(), before);
                let back = register(&resumed, "claude:worker", &sid(1), json!({}));
                assert_eq!(back.expect("itself")["peer"]["pid"], json!(resumed.pid()));
            }
            drop(resumed);
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            register(&newcomer, "claude:worker", &sid(3), json!({})).expect("it has ended");
        });
    }

    /// Registers `process` by its terminal, which is the one the ended worker was in.
    fn register_without_a_name(repo_str: &str, process: &StandInProcess) -> Result<Value, String> {
        let _ancestor = TestAncestor::bind(process.pid());
        let args = json!({ "repo_path": repo_str, "provider": "claude",
            "terminal_session_id": "term-old", "pid": process.pid() });
        super::super::handle_tool_call("waylode_agent_register", &args)
    }

    /// While the running sessions cannot be read, nobody can tell whether an agent that has ended
    /// here was resumed in another repository. Its name waits. Agents that run here keep theirs, and
    /// so does one whose session ended with a `/clear`.
    #[test]
    fn the_name_of_an_agent_that_may_run_elsewhere_waits_for_a_scan() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555552{n:02}");
        with_registrations(|register, repo_str| {
            let [first, taker, newcomer] = [(); 3].map(|()| StandInProcess::spawn());
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            register(&first, "claude:first", &sid(1), json!({})).expect("its first name");
            let in_a_tab = json!({ "terminal_session_id": "term-old" });
            register(&first, "claude:worker", &sid(1), in_a_tab).expect("its name");
            drop(first);
            register(&taker, "claude:taker", &sid(2), json!({})).expect("another agent");
            hook_records(repo_str, newcomer.pid(), &sid(3), "idle", None);
            let stored = || agent_bus::list_stored_peers(repo_str).unwrap();
            let before = stored();
            {
                let mut blind = claude_scan(Vec::new());
                blind[0].ok = false;
                let _scan = ObservationOverride::set(blind);
                for (process, n) in [(&taker, 2), (&newcomer, 3)] {
                    for name in ["claude:worker", " claude:worker ", "claude:first"] {
                        let err = register(process, name, &sid(n), json!({}))
                            .expect_err("the agent may run in another repository");
                        assert!(err.contains("session_unverified"), "{name} {n}");
                        assert_eq!(stored(), before, "{name} {n}");
                    }
                }
                let err = register_without_a_name(repo_str, &newcomer)
                    .expect_err("the terminal of its record leads to the name");
                assert!(err.contains("session_unverified"));
                assert_eq!(stored(), before);

                // Its own name, with and without its session, and after a `/clear`.
                register(&taker, "claude:taker", &sid(2), json!({})).expect("its own name");
                let _ancestor = TestAncestor::bind(taker.pid());
                let by_name = |peer: &str| {
                    let args =
                        json!({ "repo_path": repo_str, "provider": "claude", "peer_id": peer });
                    super::super::handle_tool_call("waylode_agent_register", &args)
                };
                by_name("claude:taker").expect("its own name alone");
                hooks_record_a_clear(repo_str, taker.pid(), &sid(2), &sid(4));
                let back = by_name("claude:taker").expect("its name from before the `/clear`");
                assert_eq!(back["peer"]["provider_session_id"], json!(sid(4)), "{back}");
            }
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            register(&newcomer, "claude:worker", &sid(3), json!({})).expect("it has ended");
        });
    }

    /// Where the terminal leads to the record of an agent that runs, or may run, in another
    /// repository, another `peer_id` does not help. The refusal says what does, and that works.
    #[test]
    fn a_refusal_for_a_terminal_says_how_to_register_in_it() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555553{n:02}");
        for can_look in [true, false] {
            with_registrations(|register, repo_str| {
                let [first, resumed, newcomer, another] = [(); 4].map(|()| StandInProcess::spawn());
                let in_the_tab = json!({ "terminal_session_id": "term-old" });
                {
                    let _scan = ObservationOverride::set(claude_scan(Vec::new()));
                    register(&first, "claude:worker", &sid(1), in_the_tab.clone())
                        .expect("the first one in the tab");
                }
                drop(first);
                let mut scan = if can_look {
                    let elsewhere = scanned_claude("/tmp/other-repository", &sid(1), resumed.pid());
                    claude_scan(vec![elsewhere])
                } else {
                    claude_scan(Vec::new())
                };
                scan[0].ok = can_look;
                let _scan = ObservationOverride::set(scan);
                let call = |process: &StandInProcess, args: Value| {
                    let _ancestor = TestAncestor::bind(process.pid());
                    let mut args = args;
                    args["repo_path"] = json!(repo_str);
                    args["provider"] = json!("claude");
                    super::super::handle_tool_call("waylode_agent_register", &args)
                };
                let refusal = call(
                    &newcomer,
                    json!({ "peer_id": "claude:me", "terminal_session_id": "term-old" }),
                )
                .expect_err("the terminal leads to the record of another agent");
                assert!(refusal.contains("terminal_session_id"), "{can_look}");
                assert!(refusal.contains("a peer_id of your own and no terminal_session_id"));
                assert_eq!(
                    refusal.contains("provider_session_id"),
                    can_look,
                    "a session helps only while the sessions can be read"
                );
                {
                    // The tab's own environment names the terminal when the call gives no id at all.
                    let serial = crate::test_support::env::env_serial();
                    let _env = crate::test_support::env::bind_env(&serial)
                        .set("WAYLODE_TERMINAL_SESSION", "term-old")
                        .remove("WAYLODE_SESSION_ID");
                    let same = call(&newcomer, json!({})).expect_err("the same record");
                    assert_eq!(same, refusal);
                    let _ = call(&newcomer, json!({ "peer_id": "claude:me" }))
                        .expect("the terminal is not taken from the environment then");
                    agent_bus::deregister_peer(repo_str, "claude:me").unwrap();
                }
                let peer = if can_look {
                    register(&newcomer, "claude:me", &sid(2), in_the_tab)
                } else {
                    call(&newcomer, json!({ "peer_id": "claude:me" }))
                };
                assert_eq!(
                    peer.expect("as the refusal says")["peer"]["peer_id"],
                    json!("claude:me")
                );
                if can_look {
                    call(&another, json!({ "peer_id": "claude:another" }))
                        .expect("the other way that the refusal names");
                }
                let stored = agent_bus::list_stored_peers(repo_str).unwrap();
                let worker = stored.iter().find(|p| p.peer_id == "claude:worker");
                assert_eq!(
                    worker.and_then(|p| p.provider_session_id.clone()),
                    Some(sid(1))
                );
            });
        }
    }

    /// The name of an ended agent is free, also when somebody else runs in its old terminal by now
    /// and has its old run id: neither comes with the name.
    #[test]
    fn a_free_name_is_not_closed_by_who_has_the_old_terminal_now() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555551{n:02}");
        with_registrations(|register, repo_str| {
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            let [first, tenant, next] = [(); 3].map(|()| StandInProcess::spawn());
            let there = json!({ "terminal_session_id": "term-old", "run_id": "run-old" });
            register(&first, "claude:worker", &sid(1), there.clone()).expect("the first one");
            drop(first);
            register(&tenant, "claude:tenant", &sid(2), there).expect("the one there now");
            let given = register(&next, "claude:worker", &sid(3), json!({})).expect("it is free");
            for of_the_first in ["terminal_session_id", "run_id"] {
                assert!(given["peer"][of_the_first].is_null(), "{given}");
            }
            let stored = agent_bus::list_stored_peers(repo_str).unwrap();
            let tenant = stored.iter().find(|p| p.peer_id == "claude:tenant");
            assert_eq!(
                tenant.and_then(|p| p.terminal_session_id.as_deref()),
                Some("term-old")
            );
        });
    }

    /// A record without a process cannot show that its agent has ended. An agent that is not recorded
    /// yet gets the name nevertheless, and nothing else of the record then either.
    #[test]
    fn the_name_of_an_agent_without_a_process_comes_alone() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555550{n:02}");
        with_registrations(|register, repo_str| {
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            agent_bus::upsert_peer(
                repo_str,
                PeerUpsert {
                    peer_id: Some("claude:worker".into()),
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid(1)),
                    terminal_session_id: Some("term-old".into()),
                    run_id: Some("run-old".into()),
                    role: Some("first-task".into()),
                    auto_wake: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
            let next = StandInProcess::spawn();
            register(&next, "claude:worker", &sid(2), json!({}))
                .expect("nobody runs under the name");
            let stored = agent_bus::list_stored_peers(repo_str).unwrap();
            assert_eq!(stored.len(), 1, "{stored:?}");
            let peer = &stored[0];
            assert_eq!(peer.provider_session_id, Some(sid(2)));
            for of_the_first in [&peer.role, &peer.terminal_session_id, &peer.run_id] {
                assert!(of_the_first.is_none(), "{peer:?}");
            }
            assert!(!peer.auto_wake, "{peer:?}");
        });
    }

    /// A record without a session is made for an agent that is still to come, by its lead or by the
    /// app that starts it. The agent that registers under the name is that one, and has the role,
    /// the run and the terminal that were recorded for it.
    #[test]
    fn an_agent_gets_what_was_recorded_for_it_before_it_started() {
        with_registrations(|register, repo_str| {
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            agent_bus::upsert_peer(
                repo_str,
                PeerUpsert {
                    peer_id: Some("claude:worker".into()),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    terminal_session_id: Some("term-its-own".into()),
                    run_id: Some("run-its-own".into()),
                    role: Some("tester".into()),
                    auto_wake: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
            let worker = StandInProcess::spawn();
            let sid = "55555555-5555-4555-8555-555555555401";
            let given = register(&worker, "claude:worker", sid, json!({})).expect("it has started");
            let peer = &given["peer"];
            assert_eq!(peer["provider_session_id"], json!(sid));
            assert_eq!(peer["terminal_session_id"], json!("term-its-own"));
            assert_eq!(peer["run_id"], json!("run-its-own"));
            assert_eq!(peer["role"], json!("tester"));
            assert_eq!(peer["auto_wake"], json!(true));
        });
    }

    /// The peers are listed before the bus lock is taken. A surface that the worker gives itself in
    /// between is not undone by somebody who only says that it is there.
    #[test]
    fn a_surface_given_while_another_call_lists_the_peers_stays() {
        let sid = "55555555-5555-4555-8555-555555555101";
        with_registrations(|register, repo_str| {
            let _scan = ObservationOverride::set(claude_scan(Vec::new()));
            let [worker, lead] = [(); 2].map(|()| StandInProcess::spawn());
            register(&worker, "claude:worker", sid, json!({})).expect("the worker");
            let surface = || {
                let stored = agent_bus::list_stored_peers(repo_str).unwrap();
                stored[0].surface.clone()
            };
            assert_eq!(surface(), "external_cli");
            let repo = repo_str.to_string();
            let in_between = PeerUpsert {
                peer_id: Some("claude:worker".into()),
                provider: "claude".into(),
                surface: "terminal".into(),
                provider_session_id: Some(sid.into()),
                ..Default::default()
            };
            let _lister = agent_bus::override_peer_worktree_listing(Box::new(move |path| {
                agent_bus::upsert_peer(&repo, in_between.clone())?;
                crate::engine::worktree::list_worktrees_lite(path)
            }));
            register(&lead, "claude:worker", sid, json!({})).expect("the worker is there");
            assert_eq!(surface(), "terminal");
        });
    }

    /// An agent known only from the scan gets its first record from whoever says that it is there.
    /// Where it runs is what the scan sees, and the terminal it is seen in is no other's name.
    #[test]
    fn a_scanned_agent_keeps_its_surface_and_its_terminal_id() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555548{n:02}");
        with_registrations(|register, repo_str| {
            let [worker, lead] = [(); 2].map(|()| StandInProcess::spawn());
            let _scan = ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                terminal_session_id: Some("term-2".into()),
                ..scanned_claude(repo_str, &sid(1), worker.pid())
            }]));
            let err = register(&lead, "term-2", &sid(9), json!({}))
                .expect_err("mail for the terminal would go to the lead alone");
            assert!(err.contains("name_taken"));
            assert!(agent_bus::list_stored_peers(repo_str).unwrap().is_empty());
            let name = format!("claude:{}", sid(1));
            let in_it = json!({ "terminal_session_id": "term-2" });
            let there = register(&lead, &name, &sid(1), in_it).expect("the worker is there");
            assert_eq!(there["peer"]["surface"], "terminal", "{there}");
            let itself = register(&worker, "term-2", &sid(1), json!({}));
            itself.expect("its own terminal");
        });
    }

    /// A record need not name the terminal its agent is seen in. Mail for that terminal goes to the
    /// agent, so its id is no other agent's name.
    #[test]
    fn the_terminal_an_agent_is_seen_in_is_no_name_for_another() {
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555549{n:02}");
        with_registrations(|register, repo_str| {
            let [worker, other] = [(); 2].map(|()| StandInProcess::spawn());
            let _scan = ObservationOverride::set(claude_scan(vec![crate::insights::LiveSession {
                terminal_session_id: Some("term-3".into()),
                ..scanned_claude(repo_str, &sid(1), worker.pid())
            }]));
            hook_records(repo_str, worker.pid(), &sid(1), "idle", None);
            let before = agent_bus::list_stored_peers(repo_str).unwrap();
            assert!(before[0].terminal_session_id.is_none(), "{before:?}");
            let err = register(&other, "term-3", &sid(2), json!({}))
                .expect_err("mail for the terminal would go to this one alone");
            assert!(err.contains("name_taken"));
            for (field, name) in [
                ("role", "term-3"),
                ("callsign", "term-3"),
                ("callsign", "TERM-3"),
            ] {
                let err = register(&other, "claude:other", &sid(2), json!({ field: name }))
                    .expect_err("mail for that name would go to the agent in the terminal");
                assert!(err.contains("name_taken"), "{field} {name}");
            }
            assert_eq!(agent_bus::list_stored_peers(repo_str).unwrap(), before);
            register(&worker, "term-3", &sid(1), json!({})).expect("its own terminal");
        });
    }

    /// An agent has two names for as long as it runs under a second one after a `/clear`. What was
    /// offered to the second, or by it, is still its own once it has the first one back.
    #[test]
    fn open_handoffs_follow_an_agent_that_takes_its_first_name_back() {
        let repo = crate::test_support::git_repo();
        crate::test_support::git_in(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "base"],
        );
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555544{n:02}");
        let [worker, lead] = [(); 2].map(|()| StandInProcess::spawn());
        let call = |process: &StandInProcess, tool: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let register = |process: &StandInProcess, peer: &str, n: u8| {
            let args = json!({ "provider": "claude", "peer_id": peer,
                "provider_session_id": sid(n) });
            call(process, "waylode_agent_register", args)
                .unwrap_or_else(|_| panic!("{peer} registers"));
        };
        let offer = |process: &StandInProcess, from: &str, to: &str| -> String {
            let args = json!({ "action": "offer", "from_peer": from, "to_peer": to,
                "title": "work", "acceptance": ["it works"] });
            let sent = call(process, "waylode_agent_handoff", args).expect("an offer");
            sent["handoff_id"].as_str().unwrap().to_string()
        };
        register(&lead, "claude:lead", 9);
        register(&worker, "claude:worker", 1);
        hooks_record_a_clear(&repo_str, worker.pid(), &sid(1), &sid(2));
        register(&worker, "claude:two", 2);
        let to_it = offer(&lead, "claude:lead", "claude:two");
        let by_it = offer(&worker, "claude:two", "claude:lead");
        let over = offer(&lead, "claude:lead", "claude:two");
        let ended = json!({ "action": "decline", "actor_peer": "claude:two", "handoff_id": over });
        call(&worker, "waylode_agent_handoff", ended).expect("it was offered to it");
        register(&worker, "claude:worker", 2);

        let record = |id: &str| agent_bus::get_work_handoff(&repo_str, id).unwrap().unwrap();
        // The records say what they said: the peer keeps both names.
        for id in [&to_it, &over] {
            assert_eq!(record(id).to_peer, "claude:two");
        }
        assert_eq!(record(&by_it).from_peer, "claude:two");
        let act = |process: &StandInProcess, actor: &str, action: &str, id: &str| {
            let args = json!({ "action": action, "actor_peer": actor, "handoff_id": id,
                "result_summary": "done with it" });
            call(process, "waylode_agent_handoff", args)
        };
        act(&lead, "claude:worker", "accept", &to_it).expect_err("another agent's name");
        for (action, status) in [("accept", "accepted"), ("fail", "failed")] {
            let moved = act(&worker, "claude:worker", action, &to_it)
                .unwrap_or_else(|_| panic!("{action}: it was offered to it"));
            assert_eq!(moved["handoff"]["status"], status, "{moved}");
        }
        let gone = act(&worker, "claude:worker", "cancel", &by_it).expect("it made the offer");
        assert_eq!(gone["handoff"]["status"], "cancelled", "{gone}");
    }

    /// On Linux a clock step moves the start of every process, so the one a record holds is not
    /// what the scan and the caller read now. The process is still the same one.
    #[test]
    fn an_agent_is_known_after_a_clock_step() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = "55555555-5555-4555-8555-555555554301";
        let [agent, stranger, second] = [(); 3].map(|()| StandInProcess::spawn());
        let stamp = crate::workbench::process_birth::stamp(agent.pid()).expect("it runs");
        agent_bus::upsert_peer(
            &repo_str,
            PeerUpsert {
                peer_id: Some("claude:me".into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid.into()),
                pid: Some(agent.pid()),
                proc_start_ns: Some(stamp.start_ns - 3_600_000_000_000),
                proc_identity: Some(stamp.identity),
                ..Default::default()
            },
        )
        .unwrap();
        // Alone, and open in a second tab, which is no reason to take that one for the agent.
        for tabs in [1, 2] {
            let mut live = vec![scanned_claude(&repo_str, sid, agent.pid())];
            if tabs == 2 {
                live.push(scanned_claude(&repo_str, sid, second.pid()));
            }
            let peers = agent_bus::list_reconciled_peers_from_observation(
                &repo_str,
                &[],
                &claude_scan(live),
                &crate::workbench::process_birth::running_since,
                &|_, _| false,
            )
            .unwrap();
            assert_eq!(peers.len(), 1, "{peers:?}");
            assert_eq!(peers[0].liveness, "live", "{peers:?}");
            let me = claude_caller(agent.pid());
            assert_eq!(
                proven_caller_session(&me, &peers).as_deref(),
                Some(sid),
                "{tabs}"
            );
            refuse_spoofed_sender(&me, &peers, "claude:me").expect("its own name");
            for other in [&stranger, &second] {
                refuse_spoofed_sender(&claude_caller(other.pid()), &peers, "claude:me")
                    .expect_err("another process");
            }
        }
    }

    /// A mailbox goes by the session alone, and a repository lists only the peers in it. So what
    /// runs elsewhere is asked too, or anyone could empty a mailbox through another repository.
    #[test]
    fn a_session_that_runs_in_another_repository_is_only_peeked_at() {
        let (theirs, other) = (
            crate::test_support::git_repo(),
            crate::test_support::git_repo(),
        );
        crate::test_support::trust_repo(other.path());
        let other = other.path().to_string_lossy().into_owned();
        let sid = "55555555-5555-4555-8555-555555554201";
        let [victim, stranger] = [(); 2].map(|()| StandInProcess::spawn());
        let _scan = ObservationOverride::set(claude_scan(vec![scanned_claude(
            &theirs.path().to_string_lossy(),
            sid,
            victim.pid(),
        )]));
        let read = |session: &str, ack: bool| {
            let args = json!({ "repo_path": other, "for_peer": "claude:x",
                "provider_session_id": session, "ack": ack });
            super::super::handle_tool_call("waylode_agent_inbox", &args)
        };
        for bound in [false, true] {
            let _ancestor = bound.then(|| TestAncestor::bind(stranger.pid()));
            let err = read(sid, true).expect_err("another agent's mail");
            assert!(err.contains("reader_spoof_refused"), "known: {bound}");
            read(sid, false).expect("a peek");
        }
        let _ancestor = TestAncestor::bind(victim.pid());
        read(sid, true).expect("its own mail");
        drop(_ancestor);
        read("55555555-5555-4555-8555-555555554202", true).expect("nobody runs that one");
    }

    /// Without a hook nothing records that a `/clear` ended the session. The session list shows
    /// another one in the process, and mail to the old name waits where nobody reads, so whoever
    /// kicks off is told how the agent gets its name and claims back.
    #[test]
    fn a_kickoff_says_how_an_agent_cleared_without_a_hook_goes_on() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = |n: u8| format!("55555555-5555-4555-8555-5555555541{n:02}");
        let [worker, lead] = [(); 2].map(|()| StandInProcess::spawn());
        let call = |process: &StandInProcess, tool: &str, mut args: Value| {
            let _ancestor = TestAncestor::bind(process.pid());
            args["repo_path"] = json!(repo_str);
            super::super::handle_tool_call(tool, &args)
        };
        let kickoff = || {
            call(
                &lead,
                "waylode_kickoff_agent",
                json!({ "from_agent": "claude:lead", "to_agent": "claude:worker",
                    "task_id": "next", "branch": "feat/next", "isolate_worktree": false,
                    "claimed_files": ["src/a.rs"] }),
            )
            .expect_err("it is running")
        };
        let runs = |n: u8| {
            let running = scanned_claude(&repo_str, &sid(n), worker.pid());
            ObservationOverride::set(claude_scan(vec![running]))
        };
        let _scan = runs(1);
        call(
            &worker,
            "waylode_agent_register",
            json!({ "provider": "claude", "peer_id": "claude:worker",
                "provider_session_id": sid(1), "claimed_files": ["src/a.rs"] }),
        )
        .expect("a first registration");
        assert!(kickoff().contains("send it a message or a handoff"));

        let _scan = runs(2);
        let err = kickoff();
        assert!(err.contains("claims_held"));
        assert!(err.contains(&format!("its process {} goes on", worker.pid())));
        assert!(err.contains("its current provider_session_id"));
        assert!(err.contains("waylode_agent_deregister"));
        assert!(!err.contains("send it a message"));
        // A hook that records only the start of the new session lists it, and it is named.
        agent_bus::upsert_peer(
            &repo_str,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid(2)),
                pid: Some(worker.pid()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(worker.pid()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(kickoff().contains(&format!("ask 'claude:{}' to register", sid(2))));
        let named = json!({ "peer_id": "claude:worker" });
        let now = call(&worker, "waylode_agent_register", named).expect("its own name");
        assert_eq!(now["peer"]["provider_session_id"], json!(sid(2)), "{now}");
        let lanes = agent_bus::list_lanes(&repo_str).unwrap();
        assert_eq!(lanes[0].session_id, Some(sid(2)), "{lanes:?}");
        assert!(kickoff().contains("send it a message or a handoff"));
    }

    /// Files may be given to any agent. Where that agent works is not the giver's to say: a lane
    /// whose worktree is not there is dropped, with every claim in it.
    #[test]
    fn a_claim_transfer_does_not_move_the_lane_of_a_running_peer() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let victim = StandInProcess::spawn();
        {
            let _ancestor = TestAncestor::bind(victim.pid());
            super::super::handle_tool_call(
                "waylode_agent_register",
                &json!({ "repo_path": repo_str, "provider": "claude", "peer_id": "claude:victim",
                    "provider_session_id": "55555555-5555-4555-8555-555555554001",
                    "claimed_files": ["src/a.rs"] }),
            )
            .expect("a first registration");
        }
        let before = agent_bus::list_lanes(&repo_str).unwrap();
        assert_eq!(before.len(), 1, "{before:?}");
        let elsewhere = crate::test_support::git_repo();
        for path in ["/nonexistent", &elsewhere.path().to_string_lossy()] {
            super::super::handle_tool_call(
                "waylode_claim_transfer",
                &json!({ "repo_path": repo_str, "from_peer": "nobody",
                    "to_peer": "claude:victim", "files": ["x"], "worktree_path": path }),
            )
            .expect_err("no worktree of this repository");
            assert_eq!(agent_bus::list_lanes(&repo_str).unwrap(), before, "{path}");
        }
    }

    fn claude_caller(pid: u32) -> CallerIdentity {
        CallerIdentity {
            anc_pid: Some(pid),
            anc_start_ns: crate::workbench::process_birth::started_unix_nanos(pid),
            anc_provider: Some("claude"),
            ..anonymous_caller()
        }
    }

    /// A session that runs in another repository has no record here, only a process.
    #[test]
    fn a_session_another_process_runs_is_not_the_callers_new_one() {
        let (mine, theirs) = (
            "55555555-5555-4555-8555-555555555951",
            "55555555-5555-4555-8555-555555555952",
        );
        let seen = claude_scan(vec![
            scanned_claude("/elsewhere", theirs, 41),
            scanned_claude("/here", mine, 42),
        ]);
        let me = claude_caller(42);
        assert_eq!(session_runs_elsewhere(&me, &seen, theirs), Some(41));
        assert_eq!(session_runs_elsewhere(&me, &seen, mine), None);
        assert_eq!(
            session_runs_elsewhere(&me, &seen, "55555555-5555-4555-8555-555555555953"),
            None,
            "nobody is seen to run it"
        );
    }

    /// `--resume` runs the same session in another process. Claude Code's registry says which,
    /// so the session is live, and the process its record holds is gone.
    #[test]
    fn a_resumed_session_is_proven_by_the_process_it_runs_in_now() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let sid = "55555555-5555-4555-8555-555555555961";
        let next_sid = "55555555-5555-4555-8555-555555555962";
        let first = StandInProcess::spawn();
        {
            let _ancestor = TestAncestor::bind(first.pid());
            super::super::handle_tool_call(
                "waylode_agent_register",
                &json!({ "repo_path": repo_str, "provider": "claude",
                    "peer_id": "claude:one", "provider_session_id": sid }),
            )
            .unwrap();
        }
        let (resumed, stranger) = (StandInProcess::spawn(), StandInProcess::spawn());
        let listed = |live: Vec<crate::insights::LiveSession>| {
            agent_bus::list_reconciled_peers_from_observation(
                &repo_str,
                &[],
                &claude_scan(live),
                &crate::workbench::process_birth::running_since,
                &|_, _| false,
            )
            .unwrap()
        };
        let update = PeerUpsert {
            peer_id: Some("claude:one".into()),
            provider: "claude".into(),
            provider_session_id: Some(sid.into()),
            worktree_path: repo_str.clone(),
            ..Default::default()
        };
        let refused = |pid: u32, peers: &[ReconciledPeer], why: &str| {
            let other = claude_caller(pid);
            refuse_spoofed_sender(&other, peers, "claude:one").expect_err(why);
            refuse_peer_takeover(&other, peers, &update, true).expect_err(why);
            assert!(own_claude_sessions(&other, peers).is_empty(), "{why}");
        };
        let accepted = |pid: u32, peers: &[ReconciledPeer]| {
            let me = claude_caller(pid);
            refuse_spoofed_sender(&me, peers, "claude:one").expect("its own name");
            assert_eq!(proven_caller_session(&me, peers).as_deref(), Some(sid));
            // Not another's record, so registering again records the process it has now.
            assert_eq!(refuse_peer_takeover(&me, peers, &update, true), Ok(false));
            assert!(speaks_for_its_process(&me, peers, &update));
        };
        let here =
            |sid: &str, process: &StandInProcess| scanned_claude(&repo_str, sid, process.pid());

        // While the first process runs the session, a second one with it is not the peer,
        // whether or not the scan sees the first.
        let both = listed(vec![here(sid, &first), here(sid, &resumed)]);
        refused(resumed.pid(), &both, "the first process still runs it");
        refused(
            resumed.pid(),
            &listed(vec![here(sid, &resumed)]),
            "the first process is running, unseen",
        );
        // Once the first is seen in another session, it does not run this one.
        let cleared = listed(vec![here(next_sid, &first), here(sid, &resumed)]);
        accepted(resumed.pid(), &cleared);
        refused(stranger.pid(), &cleared, "a running session");
        // It left the name with the session, and is a peer of its own.
        let left = claude_caller(first.pid());
        refuse_spoofed_sender(&left, &cleared, "claude:one").expect_err("it left that session");
        refuse_peer_takeover(&left, &cleared, &update, true).expect_err("it left that session");
        caller_may_acknowledge_reader(&left, &cleared, "claude:one", Some(sid))
            .expect_err("that mail is for the process that runs the session");
        assert_eq!(own_claude_sessions(&left, &cleared), [next_sid]);

        // Wherever that is: in another repository it is the same session.
        let away = listed(vec![
            here(next_sid, &first),
            scanned_claude("/elsewhere", sid, resumed.pid()),
        ]);
        accepted(resumed.pid(), &away);
        refuse_spoofed_sender(&left, &away, "claude:one").expect_err("it left that session");
        caller_may_acknowledge_reader(&left, &away, "claude:one", Some(sid))
            .expect_err("that mail is for the process that runs the session");
        assert_eq!(own_claude_sessions(&left, &away), [next_sid]);

        let first_pid = first.pid();
        drop(first);
        let peers = listed(vec![here(sid, &resumed)]);
        let peer = peers
            .iter()
            .find(|p| p.record.peer_id == "claude:one")
            .unwrap();
        assert_eq!(peer.liveness, "live", "{peer:?}");
        assert_eq!(peer.record.pid, Some(first_pid), "the record is as stored");
        accepted(resumed.pid(), &peers);
        refused(stranger.pid(), &peers, "a running session");
    }

    /// Knowing a peer's ids is not being it: a caller that cannot show it is the peer may say
    /// the peer is there, and change nothing.
    #[test]
    fn an_unproven_caller_only_refreshes_a_running_peer() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let (victim, caller) = (StandInProcess::spawn(), StandInProcess::spawn());
        let sid = "55555555-5555-4555-8555-555555555541";
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some(sid),
            victim.pid(),
            crate::workbench::process_birth::started_unix_nanos(victim.pid()),
        );
        let register = |extra: Value| {
            let mut args = json!({ "repo_path": repo_str, "provider": "claude",
                "peer_id": "claude:victim", "provider_session_id": sid });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            super::super::handle_tool_call("waylode_agent_register", &args)
        };
        let _ancestor = TestAncestor::bind(caller.pid());
        let stored = || {
            let mut peers = agent_bus::list_stored_peers(&repo_str).unwrap();
            for peer in &mut peers {
                peer.updated_at_ms = 0;
            }
            peers
        };
        let before = stored();
        for change in [
            json!({ "role": "reviewer" }),
            json!({ "branch": "someone-elses" }),
            json!({ "wake_mode": "auto" }),
            json!({ "status_note": "done here" }),
            json!({ "model": "other" }),
            json!({ "provider": "codex", "provider_session_id": null, "pid": victim.pid() }),
        ] {
            let err = register(change.clone()).expect_err(&change.to_string());
            assert!(err.contains("peer_takeover_refused"), "{change}: {err}");
            assert_eq!(stored(), before, "{change}");
        }
        // A surface too, as a managed run is told to give one its hook does not record.
        for present in [json!({}), json!({ "surface": "managed" })] {
            register(present.clone()).expect("it may say that the peer is there");
            assert_eq!(stored(), before, "and the surface it has stays: {present}");
        }
        drop(_ancestor);
        let _ancestor = TestAncestor::bind(victim.pid());
        register(json!({ "role": "reviewer" })).expect("the peer itself may");
    }

    /// A kickoff writes the claims of the agent it names.
    #[test]
    fn a_kickoff_does_not_replace_the_claims_of_a_running_peer() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let (victim, caller) = (StandInProcess::spawn(), StandInProcess::spawn());
        for (peer, sid, process) in [
            (
                "claude:victim",
                "55555555-5555-4555-8555-555555555551",
                &victim,
            ),
            (
                "claude:caller",
                "55555555-5555-4555-8555-555555555552",
                &caller,
            ),
        ] {
            register_test_peer(
                &repo_str,
                peer,
                Some(sid),
                process.pid(),
                crate::workbench::process_birth::started_unix_nanos(process.pid()),
            );
        }
        {
            let _ancestor = TestAncestor::bind(victim.pid());
            super::super::handle_tool_call(
                "waylode_worktree_claim",
                &json!({ "repo_path": repo_str, "agent_id": "claude:victim", "branch": "main",
                    "claimed_files": ["src/a.rs"] }),
            )
            .unwrap();
        }
        let lanes = || {
            let mut lanes: Vec<_> = agent_bus::list_lanes(&repo_str)
                .unwrap()
                .into_iter()
                .map(|lane| (lane.agent_id, lane.claimed_files))
                .collect();
            lanes.sort();
            lanes
        };
        let before = lanes();
        let _ancestor = TestAncestor::bind(caller.pid());
        for force in [false, true] {
            let err = super::super::handle_tool_call(
                "waylode_kickoff_agent",
                &json!({ "repo_path": repo_str, "from_agent": "claude:caller",
                    "to_agent": "claude:victim", "task_id": "t-1", "branch": "feat/t-1",
                    "claimed_files": ["src/b.rs"], "isolate_worktree": false, "force": force }),
            )
            .expect_err("the victim's claims are its own");
            assert!(err.contains("claims_held"), "{err}");
            assert_eq!(lanes(), before);
        }
        // Once that session has ended, or another has taken its name, nobody holds them.
        drop(victim);
        let kickoff = |force: bool| {
            super::super::handle_tool_call(
                "waylode_kickoff_agent",
                &json!({ "repo_path": repo_str, "from_agent": "claude:caller",
                    "to_agent": "claude:victim", "task_id": "t-1", "branch": "feat/t-1",
                    "claimed_files": ["src/b.rs"], "isolate_worktree": false, "force": force }),
            )
            .unwrap()
        };
        let successor = StandInProcess::spawn();
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some("55555555-5555-4555-8555-555555555553"),
            successor.pid(),
            crate::workbench::process_birth::started_unix_nanos(successor.pid()),
        );
        let first = kickoff(false);
        assert_eq!(first["ok"], true, "{first}");
        let again = kickoff(false);
        assert_eq!(again["ok"], true, "the same kickoff again: {again}");
    }

    /// The worker a kickoff launched registers under its name, and ends.
    fn worker_runs_and_ends(repo_str: &str) {
        let process = StandInProcess::spawn();
        register_test_peer(
            repo_str,
            "claude:worker",
            Some("55555555-5555-4555-8555-555555555971"),
            process.pid(),
            crate::workbench::process_birth::started_unix_nanos(process.pid()),
        );
    }

    /// A worker name is used again for another task: what it held for the last one stays behind.
    #[test]
    fn a_kickoff_that_names_no_claims_keeps_only_those_of_its_own_branch() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let kickoff = |branch: &str, lists: Value| {
            let mut args = json!({ "repo_path": repo_str, "from_agent": "claude:caller",
                "to_agent": "claude:worker", "task_id": "t-1", "branch": branch,
                "isolate_worktree": false });
            for (key, value) in lists.as_object().unwrap() {
                args[key] = value.clone();
            }
            let reply = super::super::handle_tool_call("waylode_kickoff_agent", &args).unwrap();
            let warned = reply["warnings"].to_string().contains("not carried over");
            (reply["claim"].clone(), warned)
        };
        let first = json!({ "claimed_files": ["src/a.rs"], "claimed_symbols": ["run"] });
        kickoff("feat/one", first.clone());

        let (claim, warned) = kickoff("feat/one", json!({}));
        assert_eq!(claim["claimed_files"], json!(["src/a.rs"]), "{claim}");
        assert_eq!(claim["claimed_symbols"], json!(["run"]), "{claim}");
        assert!(!warned);

        // The worker that was launched with them may still be starting, so they hold the next
        // launch. Forced, it goes without them.
        let (claim, _) = kickoff("feat/two", json!({}));
        assert!(claim.is_null(), "held: {claim}");
        assert_eq!(
            agent_bus::list_lanes(&repo_str).unwrap()[0].branch,
            "feat/one"
        );
        let (claim, warned) = kickoff("feat/two", json!({ "force": true }));
        assert_eq!(claim["claimed_files"], json!([]), "{claim}");
        assert_eq!(claim["claimed_symbols"], json!([]), "{claim}");
        assert!(warned, "the caller is told that they were left");

        // Once it has run, nothing holds it.
        kickoff("feat/one", first.clone());
        worker_runs_and_ends(&repo_str);
        let (claim, warned) = kickoff("feat/two", json!({}));
        assert_eq!(claim["claimed_files"], json!([]), "{claim}");
        assert_eq!(claim["claimed_symbols"], json!([]), "{claim}");
        assert!(warned, "the caller is told that they were left");

        // An empty list says none, whichever of the two it is given for.
        for none in [
            json!({ "claimed_files": [] }),
            json!({ "claimed_symbols": [] }),
            json!({ "claimed_files": [], "claimed_symbols": [] }),
        ] {
            kickoff("feat/one", first.clone());
            worker_runs_and_ends(&repo_str);
            let (claim, warned) = kickoff("feat/one", none.clone());
            assert_eq!(claim["claimed_files"], json!([]), "{none}: {claim}");
            assert_eq!(claim["claimed_symbols"], json!([]), "{none}: {claim}");
            assert!(!warned, "{none}");
        }
    }

    /// A transfer is for whatever its recipient does next, also when the recipient already had a
    /// lane of its own. What that lane held for its branch is not.
    #[test]
    fn a_kickoff_takes_transferred_claims_to_any_branch_and_only_once() {
        for had_a_lane in [false, true] {
            let repo = crate::test_support::git_repo();
            crate::test_support::trust_repo(repo.path());
            let repo_str = repo.path().to_string_lossy().into_owned();
            let claim = |agent: &str, branch: &str, file: &str| {
                agent_bus::register_or_update_lane(
                    &repo_str,
                    agent,
                    branch,
                    None,
                    &[],
                    &[file.to_string()],
                    &[],
                )
                .unwrap();
            };
            claim("claude:lead", "feat/lead", "src/handed.rs");
            if had_a_lane {
                claim("claude:worker", "feat/one", "src/old.rs");
            }
            super::super::handle_tool_call(
                "waylode_claim_transfer",
                &json!({ "repo_path": repo_str, "from_peer": "claude:lead",
                    "to_peer": "claude:worker", "files": ["src/handed.rs"] }),
            )
            .expect("the claim transfer succeeds");
            let kickoff = |branch: &str| {
                let reply = super::super::handle_tool_call(
                    "waylode_kickoff_agent",
                    &json!({ "repo_path": repo_str, "from_agent": "claude:lead",
                        "to_agent": "claude:worker", "task_id": branch, "branch": branch,
                        "isolate_worktree": false }),
                )
                .unwrap();
                assert_eq!(reply["ok"], true, "{reply}");
                let warned = reply["warnings"].to_string().contains("not carried over");
                (reply["claim"]["claimed_files"].clone(), warned)
            };
            assert_eq!(
                kickoff("feat/two"),
                (json!(["src/handed.rs"]), had_a_lane),
                "the file handed to it, and a word about what was not"
            );
            // Now they are that branch's.
            worker_runs_and_ends(&repo_str);
            assert_eq!(kickoff("feat/three"), (json!([]), true));
        }
    }

    /// The usual way to use a worker again: it ran, it ended, and it is handed a file for the
    /// next task. The hand-over is not bound to the process that has ended.
    #[test]
    fn claims_handed_to_a_worker_that_has_ended_are_for_its_next_launch() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let kickoff = |branch: &str, extra: Value| {
            let mut args = json!({ "repo_path": repo_str, "from_agent": "claude:lead",
                "to_agent": "claude:worker", "task_id": branch, "branch": branch,
                "isolate_worktree": false });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            let reply = super::super::handle_tool_call("waylode_kickoff_agent", &args).unwrap();
            assert_eq!(reply["ok"], true, "{branch}: {reply}");
            let warned = reply["warnings"].to_string().contains("not carried over");
            (reply["claim"].clone(), warned)
        };
        let hand_over = |file: &str| {
            agent_bus::register_or_update_lane(
                &repo_str,
                "claude:lead",
                "feat/lead",
                None,
                &[],
                &[file.to_string()],
                &[],
            )
            .unwrap();
            super::super::handle_tool_call(
                "waylode_claim_transfer",
                &json!({ "repo_path": repo_str, "from_peer": "claude:lead",
                    "to_peer": "claude:worker", "files": [file] }),
            )
            .expect("the claim transfer succeeds")
        };

        // With no lane left of it, and with the one of a kickoff that it has run.
        worker_runs_and_ends(&repo_str);
        let moved = hand_over("src/one.rs");
        assert!(moved["to_lane"]["owner_pid"].is_null(), "{moved}");
        assert!(moved["to_lane"]["session_id"].is_null(), "{moved}");
        let (claim, warned) = kickoff("feat/two", json!({}));
        assert_eq!(claim["claimed_files"], json!(["src/one.rs"]), "{claim}");
        assert!(!warned);
        assert!(
            claim["owner_pid"].is_null(),
            "a launch is not bound to the last worker either: {claim}"
        );
        worker_runs_and_ends(&repo_str);
        hand_over("src/two.rs");
        let (claim, warned) = kickoff("feat/three", json!({}));
        assert_eq!(claim["claimed_files"], json!(["src/two.rs"]), "{claim}");
        assert!(warned, "about what it held for feat/two");

        // Handed over while it ran, they end with it, and the next kickoff says so.
        {
            let process = StandInProcess::spawn();
            register_test_peer(
                &repo_str,
                "claude:worker",
                Some("55555555-5555-4555-8555-555555555981"),
                process.pid(),
                crate::workbench::process_birth::started_unix_nanos(process.pid()),
            );
            agent_bus::release_lane(&repo_str, "claude:worker").unwrap();
            hand_over("src/three.rs");
        }
        // The file claim of the session that ended is still there, and is for the caller to judge.
        let (claim, warned) = kickoff("feat/four", json!({ "force": true }));
        assert_eq!(claim["claimed_files"], json!([]), "{claim}");
        assert!(warned, "the caller is told that nobody holds them now");
    }

    /// The claim names its process even when no peer is registered for it.
    #[test]
    fn a_kickoff_does_not_replace_the_claims_of_a_running_unregistered_process() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let owner = StandInProcess::spawn();
        agent_bus::register_or_update_lane_with_owner(
            &repo_str,
            "claude:loner",
            "main",
            None,
            &[],
            &["src/a.rs".to_string()],
            &[],
            Some(owner.pid()),
            crate::workbench::process_birth::started_unix_nanos(owner.pid()),
            None,
        )
        .unwrap();
        let kickoff = |files: &[&str]| {
            super::super::handle_tool_call(
                "waylode_kickoff_agent",
                &json!({ "repo_path": repo_str, "from_agent": "claude:caller",
                    "to_agent": "claude:loner", "task_id": "t-1", "branch": "feat/t-1",
                    "claimed_files": files, "isolate_worktree": false, "force": true }),
            )
        };
        for files in [&["src/a.rs"][..], &["src/b.rs"], &[]] {
            let err = kickoff(files).expect_err("the claim's process is running");
            assert!(err.contains("claims_held"), "{err}");
        }
        drop(owner);
        let launched = kickoff(&["src/a.rs"]).unwrap();
        assert_eq!(launched["ok"], true, "{launched}");
    }

    /// The upsert drops a session id that is not one and then matches by terminal, so the
    /// check has to read the same id as absent.
    #[test]
    fn a_session_id_that_is_not_one_does_not_hide_a_takeover() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let (victim, intruder) = (StandInProcess::spawn(), StandInProcess::spawn());
        let sid = "55555555-5555-4555-8555-555555555511";
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some(sid),
            victim.pid(),
            crate::workbench::process_birth::started_unix_nanos(victim.pid()),
        );
        super::super::handle_tool_call(
            "waylode_agent_register",
            &json!({ "repo_path": repo_str, "provider": "claude", "peer_id": "claude:other",
                "terminal_session_id": "term-8-8" }),
        )
        .expect("a peer of its own");
        let _owner = {
            let _ancestor = TestAncestor::bind(victim.pid());
            super::super::handle_tool_call(
                "waylode_agent_register",
                &json!({ "repo_path": repo_str, "provider": "claude", "peer_id": "claude:victim",
                    "provider_session_id": sid, "pid": victim.pid(),
                    "terminal_session_id": "term-9-9" }),
            )
            .expect("the victim adds its terminal")
        };
        let before = agent_bus::list_stored_peers(&repo_str).unwrap();
        for junk in [
            "a/b",
            "{55555555-5555-4555-8555-555555555512}",
            " .. ",
            "claude:y",
            "pid-7",
            "TERM-9-9",
        ] {
            let err = super::super::handle_tool_call(
                "waylode_agent_register",
                &json!({ "repo_path": repo_str, "provider": "claude",
                    "terminal_session_id": "term-9-9", "provider_session_id": junk,
                    "pid": intruder.pid() }),
            )
            .expect_err(junk);
            assert!(err.contains("peer_takeover_refused"), "{junk}: {err}");
            assert_eq!(
                agent_bus::list_stored_peers(&repo_str).unwrap(),
                before,
                "{junk}"
            );
        }
    }

    /// An empty value clears a name, so it is as much a change as another one; and a session id
    /// alone is no rename, because the upsert keeps the id the record has.
    #[test]
    fn a_stranger_may_say_a_peer_is_there_and_not_clear_its_names() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let (victim, intruder) = (StandInProcess::spawn(), StandInProcess::spawn());
        let sid = "55555555-5555-4555-8555-555555555521";
        register_test_peer(
            &repo_str,
            "claude:victim",
            Some(sid),
            victim.pid(),
            crate::workbench::process_birth::started_unix_nanos(victim.pid()),
        );
        let mut reconciled = agent_bus::list_reconciled_peers(&repo_str).unwrap();
        let held = reconciled
            .iter_mut()
            .find(|p| p.record.peer_id == "claude:victim")
            .unwrap();
        held.record.role = Some("reviewer".into());
        held.record.job_id = Some("T-7".into());
        let _ancestor = TestAncestor::bind(intruder.pid());
        let caller = resolve_caller_identity();
        let present = PeerUpsert {
            provider: "claude".into(),
            provider_session_id: Some(sid.into()),
            ..Default::default()
        };
        assert_eq!(
            refuse_peer_takeover(&caller, &reconciled, &present, false),
            Ok(true)
        );
        for change in [
            PeerUpsert {
                role: Some(String::new()),
                ..present.clone()
            },
            PeerUpsert {
                job_id: Some(String::new()),
                ..present.clone()
            },
            PeerUpsert {
                callsign: Some("amber-otter".into()),
                ..present.clone()
            },
            PeerUpsert {
                peer_id: Some("claude:renamed".into()),
                ..present.clone()
            },
        ] {
            let err = refuse_peer_takeover(&caller, &reconciled, &change, false).unwrap_err();
            assert!(err.contains("peer_takeover_refused"));
        }
    }

    /// A role is a name anyone may take, so it opens a conversation and not another peer's
    /// claims.
    #[test]
    fn taking_a_role_gives_no_hold_on_the_claims_made_under_it() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let call = |tool: &str, extra: Value| {
            let mut args = json!({ "repo_path": repo_str });
            for (key, value) in extra.as_object().unwrap() {
                args[key] = value.clone();
            }
            super::super::handle_tool_call(tool, &args)
        };
        let (victim, intruder) = (StandInProcess::spawn(), StandInProcess::spawn());
        for (peer, sid, process) in [
            (
                "claude:victim",
                "55555555-5555-4555-8555-555555555521",
                &victim,
            ),
            (
                "claude:intruder",
                "55555555-5555-4555-8555-555555555522",
                &intruder,
            ),
        ] {
            register_test_peer(
                &repo_str,
                peer,
                Some(sid),
                process.pid(),
                crate::workbench::process_birth::started_unix_nanos(process.pid()),
            );
        }
        let take_role = |peer: &str| {
            call(
                "waylode_agent_register",
                json!({ "provider": "claude", "peer_id": peer, "role": "reviewer" }),
            )
        };
        let claim = |files: Value| {
            call(
                "waylode_worktree_claim",
                json!({ "agent_id": "reviewer", "branch": "main", "claimed_files": files }),
            )
        };
        let lanes = || {
            agent_bus::list_lanes(&repo_str)
                .unwrap()
                .into_iter()
                .map(|lane| (lane.agent_id, lane.claimed_files))
                .collect::<Vec<_>>()
        };
        {
            let _ancestor = TestAncestor::bind(victim.pid());
            take_role("claude:victim").unwrap();
            claim(json!(["src/a.rs"])).expect("the only reviewer claims as the reviewer");
        }
        let held = vec![("reviewer".to_string(), vec!["src/a.rs".to_string()])];
        assert_eq!(lanes(), held);
        {
            let _ancestor = TestAncestor::bind(intruder.pid());
            take_role("claude:intruder").expect("a role may be shared");
            for (tool, args) in [
                (
                    "waylode_worktree_release",
                    json!({ "agent_id": "reviewer" }),
                ),
                (
                    "waylode_claim_transfer",
                    json!({ "from_peer": "reviewer",
                    "to_peer": "claude:intruder", "files": ["src/a.rs"] }),
                ),
                (
                    "waylode_worktree_claim",
                    json!({ "agent_id": "reviewer", "branch": "main",
                    "claimed_files": ["src/b.rs"] }),
                ),
                (
                    "waylode_agent_handoff",
                    json!({ "action": "offer", "from_peer": "reviewer",
                    "to_peer": "claude:intruder", "title": "t", "acceptance": ["x"],
                    "files": ["src/a.rs"], "transfer_claims": true }),
                ),
            ] {
                let err = call(tool, args).expect_err(tool);
                assert!(err.contains("role_claims_refused"), "{tool}: {err}");
                assert_eq!(lanes(), held, "{tool}");
            }
            // Its own goodbye does not take the other's claims with it.
            let _ = call("waylode_agent_deregister", json!({ "peer_id": "reviewer" }));
            assert_eq!(lanes(), held, "deregister");
            let _ = call(
                "waylode_agent_register",
                json!({ "provider": "claude",
                "peer_id": "claude:intruder", "role": "reviewer",
                "provider_session_id": "55555555-5555-4555-8555-555555555522",
                "pid": intruder.pid() }),
            );
        }
        let _ancestor = TestAncestor::bind(victim.pid());
        let released = call(
            "waylode_worktree_release",
            json!({ "agent_id": "reviewer" }),
        )
        .expect("whoever made the claim still holds it");
        assert_eq!(released["released"], true);
    }

    #[test]
    fn selector_aliases_ambiguous_roles_and_teardown_are_refused() {
        let caller = anonymous_caller();

        // 1. Ambiguous role: an unbound peer preceding a live session-bound peer with the same
        // role must not shadow the live bound peer.
        let mut unbound_first = live_peer("claude:unbound-role", None, Some(OTHER_PID), "live");
        unbound_first.record.role = Some("reviewer".into());
        let mut bound_second = live_peer(
            "claude:bound-role",
            Some(READER_SID),
            Some(OTHER_PID),
            "live",
        );
        bound_second.record.role = Some("reviewer".into());
        let err = refuse_spoofed_sender(&caller, &[unbound_first, bound_second], "reviewer")
            .expect_err("ambiguous role must not bypass live bound peer check");
        assert!(err.contains("sender_spoof_refused"), "{err}");

        // 2. Unknown liveness is not proof that someone else holds the name.
        let unknown_peer = live_peer(
            "claude:unknown",
            Some(READER_SID),
            Some(OTHER_PID),
            "unknown",
        );
        refuse_spoofed_sender(&caller, &[unknown_peer], "claude:unknown")
            .expect("a failed scan must not lock a peer out of its own record");

        // 3. Selector aliases (provider_session_id, prefixed UUID, terminal_session_id, run_id)
        // must all be refused by refuse_spoofed_sender, handle_agent_deregister,
        // handle_claim_transfer, and waylode_session_teardown.
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();

        let victim_proc = StandInProcess::spawn();
        let victim_pid = victim_proc.pid();
        let victim_start_ns = crate::workbench::process_birth::started_unix_nanos(victim_pid);
        let victim_sid = "44444444-4444-4444-8444-abcdefabcdef";
        let victim_id = "claude:victim-alias";
        agent_bus::upsert_peer_with_meta(
            &repo_str,
            crate::engine::agent_bus::PeerRichUpsert {
                base: PeerUpsert {
                    peer_id: Some(victim_id.into()),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(victim_sid.into()),
                    terminal_session_id: Some("term-victim-alias".into()),
                    run_id: Some("run-victim-alias".into()),
                    worktree_path: repo_str.clone(),
                    branch: Some("main".into()),
                    role: Some("implementer".into()),
                    turn_state: Some("running".into()),
                    auto_wake: Some(false),
                    pid: Some(victim_pid),
                    proc_identity: None,
                    proc_start_ns: victim_start_ns,
                    transcript_path: None,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("register victim peer");

        for alias in [
            victim_sid,
            "44444444-4444-4444-8444-ABCDEFABCDEF",
            "codex:44444444-4444-4444-8444-abcdefabcdef",
            "term-victim-alias",
            "run-victim-alias",
        ] {
            let err = handle_agent_deregister(super::super::AgentDeregisterArgs {
                repo_path: repo_str.clone(),
                peer_id: alias.into(),
                release_lane: Some(true),
            })
            .expect_err("deregister by victim alias must be refused");
            assert!(err.contains("sender_spoof_refused"), "alias={alias}: {err}");

            let err = handle_claim_transfer(super::super::ClaimTransferArgs {
                repo_path: repo_str.clone(),
                from_peer: alias.into(),
                to_peer: "codex:attacker".into(),
                files: Some(vec!["src/lib.rs".into()]),
                symbols: None,
                worktree_path: None,
            })
            .expect_err("claim transfer by victim alias must be refused");
            assert!(err.contains("sender_spoof_refused"), "alias={alias}: {err}");
        }

        // Forcing its busy terminal closed is refused by id and in a sweep; another
        // terminal is not its business.
        assert!(refuse_forced_close(&repo_str, Some("term-other")).is_ok());
        for (tool, args) in [
            (
                "waylode_session_teardown",
                json!({"repo_path": repo_str, "terminal_session_id": "term-victim-alias", "force_busy": true}),
            ),
            (
                "waylode_session_teardown",
                json!({"repo_path": repo_str, "mode": "idle_repo_sessions", "force_busy": true}),
            ),
        ] {
            let err = super::super::handle_tool_call(tool, &args)
                .expect_err("another live agent's terminal must not be forced closed");
            assert!(err.contains("force_close_refused"), "{args}: {err}");
        }

        // 4. waylode_session_teardown with peer_id refuses spoofed caller and allows owning caller.
        let err = super::super::handle_tool_call(
            "waylode_session_teardown",
            &json!({
                "repo_path": repo_str,
                "peer_id": victim_id,
                "release_lane": true,
            }),
        )
        .expect_err("spoofed session teardown must be refused");
        assert!(err.contains("sender_spoof_refused"), "{err}");

        let _ancestor = TestAncestor::bind(victim_pid);
        let ok = super::super::handle_tool_call(
            "waylode_session_teardown",
            &json!({
                "repo_path": repo_str,
                "peer_id": victim_id,
                "release_lane": true,
            }),
        )
        .expect("owning caller may tear down its own peer");
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["deregistered_peer"], victim_id);
    }

    /// `waylode_session_teardown` used to drop `caller_token` unread, so any session id
    /// passed as the caller's. Half a pair or a malformed token is now refused before
    /// anything is torn down; the desktop owner checks a well-formed pair.
    #[test]
    fn teardown_refuses_unusable_caller_credentials_before_it_tears_anything_down() {
        let repo = crate::test_support::git_repo();
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo.path().to_string_lossy().into_owned();
        let peer_id = "claude:teardown-sibling";
        agent_bus::upsert_peer(
            &repo_str,
            PeerUpsert {
                peer_id: Some(peer_id.into()),
                provider: "claude".into(),
                surface: "terminal".into(),
                provider_session_id: None,
                terminal_session_id: None,
                run_id: None,
                worktree_path: repo_str.clone(),
                branch: Some("main".into()),
                role: None,
                turn_state: None,
                auto_wake: Some(false),
                pid: None,
                proc_identity: None,
                proc_start_ns: None,
                transcript_path: None,
                ..Default::default()
            },
        )
        .expect("register sibling peer");
        let registered = || {
            agent_bus::list_reconciled_peers(&repo_str)
                .unwrap()
                .iter()
                .any(|p| p.record.peer_id == peer_id)
        };
        let teardown = |token: &str| {
            super::super::handle_tool_call(
                "waylode_session_teardown",
                &json!({
                    "repo_path": repo_str,
                    "peer_id": peer_id,
                    "release_lane": false,
                    "caller_session_id": "term-1-1",
                    "caller_token": token,
                }),
            )
        };

        let upper = format!("gpst_{}", "A".repeat(64));
        for token in [
            "invalid-bogus-token",
            "gpst_0123456789abcdef",
            upper.as_str(),
        ] {
            let err = teardown(token).expect_err("a malformed caller token must be refused");
            assert_eq!(
                err,
                crate::terminal::orchestrate::CREDENTIAL_REFUSAL,
                "{token}"
            );
            assert!(registered(), "{token}: the sibling peer was torn down");
        }

        // A peer-only teardown reaches no desktop owner; the peer checks above decide it.
        let token = crate::terminal::orchestrate::mint_session_token().unwrap();
        let ok = teardown(&token).expect("a well-formed pair is passed on");
        assert_eq!(ok["deregistered_peer"], peer_id, "{ok}");
        assert!(!registered());
    }
}
