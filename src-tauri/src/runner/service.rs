// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The runner service: adding and probing runners, moving a repository's work
//! to one, starting and reconnecting an agent session there, stopping it, and
//! bringing the work back.
//!
//! 100% sign-in-free and paywall-free in Waylode Primary (`specs/003`). Everything
//! it reaches outside itself is injected ([`Deps`]): the registry path, the ssh
//! environment (so a test hands it a fake `ssh` rather than touching a network),
//! the confirmation dialog and the clock.

use super::approval::{self, GrantRequest, Tier};
use super::bundle::{
    self as local_bundle, git_out, hardened, is_hex_oid, Built, LocalBundleError,
    RunnerQuarantineAccepted, RunnerQuarantineEntry, SnapshotReview,
};
use super::error::{Code, RunnerError, RunnerRefusal};
use super::launch::{self, SignIn};
use super::mac_signin;
use super::probe;
use super::provision;
use super::ptyd::{self, RemotePtydClient, SessionTransport};
use super::registry::{
    self, Origin, ProvisionerRecord, Runner, RunnerTransport, RunnersFile, Session, SessionState,
    SshRef, Tools,
};
use super::ssh::{self, sh_quote, Run, SshEnv};
use super::transport::{sibling_ssh_tool, supervisor::auth_backoff_delay};
use super::types::{
    ApprovalList, ApprovalView, CloudVmView, EndedApproval, ProvisionBudgetView, RunnerProbe,
    RunnerSession, RunnerStarted, RunnerStatus, RunnerView, SigninAccountView, StopOutcome,
    TeardownOutcome,
};
use super::wire::{self, is_session_id};
#[cfg(feature = "gui")]
use crate::desktop::confirm;
use crate::engine::git_cli::{git_with_timeout, validate_repo};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use crate::terminal::session_identity::{Placement, Workspace};
use crate::terminal::TerminalSpawned;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const CONFIG_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the runners list waits for `ssh -G` of one host. The list is
/// drawn each time the panel opens, so a slow ssh configuration must not hold
/// it for [`CONFIG_TIMEOUT`]; a host it cannot read in time is shown as not
/// verified, never as holding.
const LIST_IDENTITY_TIMEOUT: Duration = Duration::from_secs(4);
/// How many hosts the list reads at once.
const LIST_IDENTITY_FANOUT: usize = 4;
/// How many runners the session list and the tick talk to at once. Above the
/// few that are usually off, so those do not hold up the ones that answer.
const RUNNER_FANOUT: usize = 8;
/// How long `ssh-add -l` may take to say what the agent holds.
const AGENT_TIMEOUT: Duration = Duration::from_secs(5);
/// How often, a second apart, a stop asked for while the first tab opened is
/// tried at once; the tick carries on after that.
const STOP_AFTER_OPEN_TRIES: u32 = 5;

/// Where "use my Mac's sign-in" stands for a host. Three states, so a host that
/// could not be checked is not folded into either of the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SigninState {
    /// The switch is off, or its approval no longer holds.
    Off,
    /// The switch is on and the approval holds for the host as it is now.
    Holds,
    /// The switch is on, but the host could not be read just now.
    Unverified,
}
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(180);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const KILL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the Mac waits for the agent's pane to open the token pipe.
const MAC_SIGNIN_TIMEOUT: Duration = Duration::from_secs(20);
/// The most a prompt may be.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// A bundle bigger than this is not sent.
pub const MAX_BUNDLE_BYTES: u64 = crate::engine::process::MAX_OUTPUT_BYTES as u64;
/// How often the retry/cleanup tick looks.
pub const TICK_INTERVAL: Duration = Duration::from_secs(30);
const STARTUP_GRACE_MS: i64 = 2 * 60 * 1000;
const MISS_SPACING_MS: i64 = 20 * 1000;
const MISSES_TO_END: u32 = 3;

/// A native Yes/No the webview cannot answer: title, then message.
pub type Confirm = dyn Fn(&str, &str) -> bool + Send + Sync;

/// Everything the service reaches outside itself.
pub struct Deps {
    /// `runners.json`.
    pub state_path: Option<PathBuf>,
    pub ssh: SshEnv,
    /// Why connection sharing is off, when it is.
    pub multiplexing_note: Option<String>,
    pub confirm: Arc<Confirm>,
    /// Unix milliseconds.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// The most a snapshot bundle may be; [`MAX_BUNDLE_BYTES`] in production.
    pub max_bundle_bytes: u64,
    /// Optional Cloud VM provisioner adapter (`None` fails closed via `UnconfiguredProvisioner`).
    pub provisioner: Option<Arc<dyn provision::Provisioner>>,
    /// Where the Mac's Claude sign-in token is read from, for the hosts the
    /// person opted in (`mac_signin`): the Keychain in production.
    pub tokens: Arc<dyn mac_signin::TokenSource>,
}

/// Starts the terminal tab that shows a session. The production implementation
/// spawns a PTY running `/usr/bin/env … ssh -t …`, records the session ledger
/// row (with the runner) and tells the webview; a test records the request.
pub trait TabSpawner {
    fn spawn(&self, tab: &TabSpec) -> Result<TerminalSpawned, CommandError>;
}

/// How a runner tab connects to its remote session.
#[derive(Clone)]
pub enum TabTransport {
    /// Classic local PTY running `/usr/bin/env ... ssh -t ... tmux ...`.
    SshPty,
    /// Direct stream binding to a runner's multiplexed [`RemotePtydClient`].
    RemotePtyd {
        client: Arc<RemotePtydClient>,
        /// Deterministic remote session id (`wl-<sid>`).
        remote_session_id: String,
        /// Remote worktree path (`<remote_home>/.waylode-runner/worktrees/<sid>`),
        /// populated for initial start (`Request::Spawn`).
        remote_worktree: Option<String>,
        /// Remote `start.sh` path (`<remote_home>/.waylode-runner/sessions/<sid>/start.sh`),
        /// populated for initial start (`Request::Spawn`).
        remote_start_script: Option<String>,
        /// `true` on initial start (`Request::Spawn`), `false` on reconnect (`Request::Attach`).
        create: bool,
    },
}

impl std::fmt::Debug for TabTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SshPty => write!(f, "SshPty"),
            Self::RemotePtyd {
                remote_session_id,
                remote_worktree,
                remote_start_script,
                create,
                ..
            } => f
                .debug_struct("RemotePtyd")
                .field("remote_session_id", remote_session_id)
                .field("remote_worktree", remote_worktree)
                .field("remote_start_script", remote_start_script)
                .field("create", create)
                .finish(),
        }
    }
}

impl PartialEq for TabTransport {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SshPty, Self::SshPty) => true,
            (
                Self::RemotePtyd {
                    client: c1,
                    remote_session_id: id1,
                    remote_worktree: w1,
                    remote_start_script: s1,
                    create: cr1,
                },
                Self::RemotePtyd {
                    client: c2,
                    remote_session_id: id2,
                    remote_worktree: w2,
                    remote_start_script: s2,
                    create: cr2,
                },
            ) => c1.ptr_eq(c2) && id1 == id2 && w1 == w2 && s1 == s2 && cr1 == cr2,
            _ => false,
        }
    }
}

impl Eq for TabTransport {}

/// What the tab runs and what the ledger records about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSpec {
    /// The laptop repository.
    pub repo_path: String,
    /// `/usr/bin/env` for tmux tabs, or `/bin/sh` for `waylode-ptyd` tabs.
    pub program: String,
    pub args: Vec<String>,
    /// `claude` or `codex`, or `shell` for a sign-in tab.
    pub launcher: String,
    pub mode: Option<String>,
    /// The runner's host alias, recorded in the session ledger.
    pub runner: String,
    /// Where the session runs: the host, as it is pinned now.
    pub placement: Placement,
    /// Whether the tab spawns a local `ssh -t` PTY or binds directly to `RemotePtydClient`.
    pub transport: TabTransport,
}

/// The task attempt a session is started for (docs/remote-runners.md section 6).
/// The runner layer knows nothing of the store: it calls these at the points
/// where the attempt's record must change, and the workbench implements them.
pub trait AttemptLink {
    /// The attempt's id; recorded on the session as `run_id`.
    fn run_id(&self) -> &str;
    /// Claims the attempt for session `session_id`. Called after everything
    /// that would be sent has been built and checked and before the first
    /// connection, so a refusal leaves nothing on the runner.
    fn claim(&self, session_id: &str) -> Result<(), RunnerRefusal>;
    /// The start did not reach a running session: end the attempt (cancel it
    /// before a claim, record it failed after) so it is not left holding its
    /// checkout.
    fn abandon(&self, reason: &str);
}

/// What a start needs from the caller.
pub struct StartRequest<'a> {
    pub repo_path: &'a str,
    pub runner_id: &'a str,
    pub launcher: &'a str,
    pub permission_mode: Option<&'a str>,
    pub acknowledged: bool,
    pub prompt: Option<&'a str>,
    /// The attempt this session runs, when it was started from a task.
    pub attempt: Option<&'a dyn AttemptLink>,
    /// A sign-in account picked for this start, on a host that uses the Mac's
    /// sign-in; `None` uses the host's own choice.
    pub signin_account: Option<&'a str>,
}

/// When the tick may log in again to a runner that turned a login down.
struct RetryGate {
    refusals: u32,
    /// Unix milliseconds.
    not_before: i64,
}

/// Whether `code` is a login the runner (or its host key) turned down. Asking
/// again soon changes nothing, and repeated failed logins get this machine's
/// address banned there, which would block a later stop too.
fn is_login_refusal(code: Code) -> bool {
    matches!(
        code,
        Code::SshAuthFailed | Code::HostKeyUnknown | Code::HostKeyChanged | Code::HostKeyAlgorithm
    )
}

/// Runs `ask` for each of `items` on at most `limit` threads, each taking the
/// next item as it finishes one, so a slow answer holds up only itself. The
/// answers come back in input order.
fn fan_out<T: Sync, R: Send>(items: &[T], limit: usize, ask: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let answers = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..limit.min(items.len()) {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(at) else {
                    break;
                };
                let answer = ask(item);
                answers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((at, answer));
            });
        }
    });
    let mut answers = answers.into_inner().unwrap_or_else(PoisonError::into_inner);
    answers.sort_by_key(|(at, _)| *at);
    answers.into_iter().map(|(_, answer)| answer).collect()
}

struct Shared {
    deps: Deps,
    lock: Mutex<()>,
    /// Why the kill-switch tick could not read `runners.json` on its last pass;
    /// `None` when it could (or has not run).
    tick_problem: Mutex<Option<String>>,
    /// The hidden snapshot refs of starts that are running now, so the sweep
    /// of stale ones never takes a live start's ref.
    in_flight: Mutex<BTreeSet<String>>,
    /// The ids of the sessions being started now (recorded `Starting`, their
    /// work on its way): no look at the runner counts against them.
    starting: Mutex<BTreeSet<String>>,
    /// The task attempts a start is running for now: one start per attempt.
    attempts: Mutex<BTreeSet<String>>,
    /// One persistent multiplexed `waylode-ptyd connect` client per runner id.
    ptyd_clients: Mutex<HashMap<String, Arc<RemotePtydClient>>>,
    /// Per-runner connect serialization so concurrent callers never race to
    /// open two `waylode-ptyd connect` links against a single-client daemon.
    ptyd_connect_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Cached remote `$HOME` per runner id for `waylode-ptyd` spawn paths.
    remote_homes: Mutex<HashMap<String, String>>,
    /// The runners that turned a login down, by id ([`RetryGate`]).
    retry_gates: Mutex<HashMap<String, RetryGate>>,
    /// A test's stand-in for an OS that does not run remote runners, so the
    /// refusal is exercised on the platforms that do. Shared by every clone of
    /// the service, so a command run off the test's thread sees it too.
    #[cfg(test)]
    platform_forced_off: std::sync::atomic::AtomicBool,
}

/// Why a runner is being asked. Only a person's request, or a stop still owed to
/// one, may end another computer's connection to a `waylode-ptyd` runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    ForPerson,
    Refresh,
}

#[derive(Clone)]
pub struct RunnerService {
    shared: Arc<Shared>,
}

static SERVICE: OnceLock<RunnerService> = OnceLock::new();

/// Whether remote runners run on this OS: only on Unix, where their contract
/// holds (an OpenSSH client, POSIX shell scripts on both ends, unix sockets for
/// connection sharing, and local paths [`ssh::is_recorded_path`] accepts, which
/// refuses a backslash). The one owner of the answer: [`RunnerService::status`]
/// reports it and every entry point that would reach or create a runner is
/// refused on it. Lift it here if Windows support lands.
pub const fn platform_supported() -> bool {
    cfg!(unix)
}

/// This OS as a person names it, for a refusal that says where it ran.
pub(crate) fn os_label() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// What a test answers [`RunnerService::global`] with, so code that asks the
/// process's service (an attempt's preparation) can be driven against a fake
/// runner. Tests that set it hold [`GlobalOverride`] for their whole run.
#[cfg(test)]
static OVERRIDE: Mutex<Option<&'static RunnerService>> = Mutex::new(None);
#[cfg(test)]
static OVERRIDE_SERIAL: Mutex<()> = Mutex::new(());

/// Keeps a test's service as the process's, and other such tests waiting.
#[cfg(test)]
pub(crate) struct GlobalOverride(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl RunnerService {
    pub(crate) fn override_global(service: &RunnerService) -> GlobalOverride {
        let serial = OVERRIDE_SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A leaked clone: a handful per run of the suite, each a few Arcs.
        let leaked: &'static RunnerService = Box::leak(Box::new(service.clone()));
        *OVERRIDE.lock().unwrap_or_else(PoisonError::into_inner) = Some(leaked);
        GlobalOverride(serial)
    }
}

#[cfg(test)]
impl Drop for GlobalOverride {
    fn drop(&mut self) {
        *OVERRIDE.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl From<LocalBundleError> for RunnerError {
    fn from(error: LocalBundleError) -> Self {
        match error {
            LocalBundleError::SecretsFound(message) => {
                Self::Refused(refuse(Code::SecretsFound, message))
            }
            LocalBundleError::SnapshotRefused(message) => {
                Self::Refused(refuse(Code::SnapshotRefused, message))
            }
            LocalBundleError::Declined(message) => Self::Refused(refuse(Code::Declined, message)),
            LocalBundleError::Command(command) => Self::Command(command),
        }
    }
}

fn refuse(code: Code, message: impl Into<String>) -> RunnerRefusal {
    RunnerRefusal::new(code, message)
}

fn state_error(error: registry::Unusable) -> RunnerRefusal {
    refuse(Code::StateUnusable, error.0)
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn iso(ms: i64) -> String {
    crate::ledger::ids::iso8601_utc(u64::try_from(ms).unwrap_or(0))
}

/// Text from a remote or from ssh, made safe to put in a native dialog.
pub(super) fn plain(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn random_hex(bytes: usize) -> Result<String, RunnerRefusal> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|_| refuse(Code::RemoteFailed, "No randomness for an id."))?;
    Ok(hex_encode(&buffer))
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

/// `key=value` lines of a script's answer.
fn key_values(stdout: &[u8]) -> BTreeMap<String, String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// `(user@host:port, host, port)` from `ssh -G`.
fn resolved_target_parts(stdout: &[u8]) -> Result<(String, String, String), RunnerRefusal> {
    let values = ssh::config_values(stdout);
    let pick = |key: &str| values.get(key).map(|value| plain(value, 100));
    let (user, host, port) = (pick("user"), pick("hostname"), pick("port"));
    match (user, host, port) {
        (Some(user), Some(host), Some(port)) if !host.is_empty() => {
            Ok((format!("{user}@{host}:{port}"), host, port))
        }
        _ => Err(refuse(
            Code::RunnerUnreachable,
            "ssh could not say where that alias goes.",
        )),
    }
}

/// What the person supplies to [`RunnerService::add_with_pins`] besides the alias.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddPins<'a> {
    /// A host public key they pasted.
    pub host_public_key: Option<&'a str>,
    /// An `@cert-authority <host> <key>` line they typed or pasted.
    pub host_ca_line: Option<&'a str>,
}

/// Which tab of a session is being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabKind {
    /// The tab `start` opens: creates the tmux session and runs `start.sh`.
    First,
    /// A tab `reconnect` opens: attaches to a tmux session that must exist.
    Later,
}

/// What a start has ready before its first connection.
struct LocalSend {
    /// The bundle of unpublished work, when there is any.
    bundle: Option<Vec<u8>>,
    /// The text of `start.sh`.
    script: String,
    /// Whether any history is on a remote and so goes to the mirror by push.
    has_remotes: bool,
}

/// Why a start's sending stopped, and so whether anything may be on the runner.
enum SendFailure {
    /// Before any connection: nothing to clean up.
    Local(RunnerError),
    /// During or after one: files may have reached the runner.
    Remote(RunnerRefusal),
}

/// A hidden snapshot ref that a running start holds, until it is dropped.
struct InFlight<'a> {
    set: &'a Mutex<BTreeSet<String>>,
    name: String,
}

impl<'a> InFlight<'a> {
    fn enter(set: &'a Mutex<BTreeSet<String>>, name: &str) -> Self {
        set.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_string());
        Self {
            set,
            name: name.to_string(),
        }
    }

    /// [`InFlight::enter`], or `None` when `name` is already held.
    fn claim(set: &'a Mutex<BTreeSet<String>>, name: &str) -> Option<Self> {
        let added = set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_string());
        added.then(|| Self {
            set,
            name: name.to_string(),
        })
    }
}

fn holds(set: &Mutex<BTreeSet<String>>, name: &str) -> bool {
    set.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(name)
}

/// Records that the runner, asked, did not list `session`'s tmux session.
/// Ends it only after [`MISSES_TO_END`] misses at least [`MISS_SPACING_MS`]
/// apart, once [`STARTUP_GRACE_MS`] has passed since its first tab. A session a
/// start in this process is still sending is not counted against at all.
fn record_miss(session: &mut Session, now: i64, being_started: bool) {
    if being_started || session.state == SessionState::Ended {
        return;
    }
    if session
        .last_missed_at
        .is_some_and(|at| now.saturating_sub(at) < MISS_SPACING_MS)
    {
        return;
    }
    session.missed = session.missed.saturating_add(1);
    session.last_missed_at = Some(now);
    let since = session.active_since.unwrap_or(session.created_at);
    if session.missed >= MISSES_TO_END && now.saturating_sub(since) >= STARTUP_GRACE_MS {
        session.state = SessionState::Ended;
    }
}

/// A listing only ever ends an `Active` or `Starting` session this way (it skips
/// `StopPending`, and the stop path clears the count when it ends one), so
/// reviving one as `Active` never undoes a stop request.
/// Whether `session` is ended because enough looks failed to find it, as
/// opposed to a stop that succeeded (which leaves no misses behind).
fn ended_by_misses(session: &Session) -> bool {
    session.state == SessionState::Ended && session.missed >= MISSES_TO_END
}

/// The runner listed `session`: the misses start again from none.
fn record_seen(session: &mut Session) {
    session.missed = 0;
    session.last_missed_at = None;
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

/// What a stop found, before it is stored.
enum StopFound {
    Stopped,
    NotRunning,
    Unreachable(RunnerRefusal),
}

/// The live sessions a runner listed, by id, with how many terminals are
/// attached to each when the listing says.
type LiveSessions = BTreeMap<String, Option<u32>>;

/// What asking a runner for its sessions gave.
enum Look {
    /// No tool paths are recorded, so there was nothing to ask with.
    NotAsked,
    Listed(LiveSessions),
    Failed(RunnerRefusal),
}

impl Look {
    fn listed(self) -> Option<LiveSessions> {
        match self {
            Self::Listed(live) => Some(live),
            Self::NotAsked | Self::Failed(_) => None,
        }
    }
}

/// What the kill-switch tick did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Sessions the tick stopped (or found already gone) this time.
    pub stopped: usize,
    /// Sessions whose stop is still pending because the runner was unreachable.
    pub pending: usize,
    /// Why the tick could not read `runners.json` and so looked at no session.
    /// `None` when it could. A tick with this set is a check that did not run,
    /// not a check that found nothing to do.
    pub unusable: Option<String>,
}

/// What the later provisioning lane asks about a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub last_used_at: Option<i64>,
    /// Sessions not known to be ended.
    pub live_sessions: usize,
    /// Sessions whose work was never brought back.
    pub not_brought_back: usize,
}

impl RunnerService {
    /// The process's service: the real files, `/usr/bin/ssh` and the native
    /// dialog.
    pub fn global() -> &'static Self {
        #[cfg(test)]
        if let Some(service) = *OVERRIDE.lock().unwrap_or_else(PoisonError::into_inner) {
            return service;
        }
        SERVICE.get_or_init(|| {
            let (ssh, multiplexing_note) = SshEnv::system();
            Self::new(Deps {
                state_path: registry::default_path(),
                ssh,
                multiplexing_note,
                #[cfg(feature = "gui")]
                confirm: Arc::new(confirm::native),
                // No window to ask in: every confirmation is refused, so host
                // key trust, teardown and removal never go ahead unasked.
                #[cfg(not(feature = "gui"))]
                confirm: Arc::new(|_: &str, _: &str| false),
                clock: Arc::new(unix_ms),
                max_bundle_bytes: MAX_BUNDLE_BYTES,
                provisioner: None,
                tokens: mac_signin::system(),
            })
        })
    }

    pub fn new(deps: Deps) -> Self {
        Self {
            shared: Arc::new(Shared {
                deps,
                lock: Mutex::new(()),
                tick_problem: Mutex::new(None),
                in_flight: Mutex::new(BTreeSet::new()),
                starting: Mutex::new(BTreeSet::new()),
                attempts: Mutex::new(BTreeSet::new()),
                ptyd_clients: Mutex::new(HashMap::new()),
                ptyd_connect_locks: Mutex::new(HashMap::new()),
                remote_homes: Mutex::new(HashMap::new()),
                retry_gates: Mutex::new(HashMap::new()),
                #[cfg(test)]
                platform_forced_off: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn for_test(data_dir: PathBuf, ssh_bin: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let control_dir = data_dir.join("ctl");
        let _ = std::fs::create_dir_all(&control_dir);
        let known_hosts = data_dir.join("known_hosts");
        let ssh = SshEnv {
            ssh: ssh_bin,
            config_file: None,
            known_hosts_file: Some(known_hosts),
            control_dir: Some(control_dir),
        };
        Self::new(Deps {
            state_path: Some(data_dir.join("runners.json")),
            ssh,
            multiplexing_note: None,
            confirm: Arc::new(|_: &str, _: &str| true),
            clock: Arc::new(unix_ms),
            max_bundle_bytes: MAX_BUNDLE_BYTES,
            provisioner: None,
            tokens: mac_signin::system(),
        })
    }

    /// [`platform_supported`] for this service.
    fn runs_here(&self) -> bool {
        #[cfg(test)]
        if self
            .shared
            .platform_forced_off
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        platform_supported()
    }

    /// Makes this service (and its clones) answer as if on an OS that does not
    /// run remote runners.
    #[cfg(test)]
    pub(crate) fn force_platform_unsupported(&self) {
        self.shared
            .platform_forced_off
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a start in this process is still running for session `sid`, or
    /// for the task attempt `run_id`: its session may not exist on the runner
    /// yet, and it is not over.
    pub fn is_starting(&self, sid: &str, run_id: Option<&str>) -> bool {
        holds(&self.shared.starting, sid)
            || run_id.is_some_and(|run| holds(&self.shared.attempts, run))
    }

    fn set_tick_problem(&self, problem: Option<String>) {
        *self
            .shared
            .tick_problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = problem;
    }

    fn tick_problem(&self) -> Option<String> {
        self.shared
            .tick_problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn deps(&self) -> &Deps {
        &self.shared.deps
    }

    fn now_ms(&self) -> i64 {
        (self.deps().clock)()
    }

    // ------------------------------------------------------------ gates

    pub fn gate_features(&self, _snapshot_import: bool) -> Result<(), RunnerError> {
        Ok(())
    }

    pub fn gate_cloud_vms(&self) -> Result<(), RunnerError> {
        Ok(())
    }

    /// The injected provisioner, else the AWS adapter when its helper binary is
    /// found and `cloud-vms.json` is configured, else the fail-closed default.
    /// Decided per call (never cached), after [`Self::gate_cloud_vms`] has passed.
    fn provisioner(&self) -> Arc<dyn provision::Provisioner> {
        self.deps()
            .provisioner
            .clone()
            .or_else(|| {
                super::cloud::configured(
                    self.deps().state_path.as_deref(),
                    super::cloud::resolve_helper_here(),
                )
            })
            .unwrap_or_else(|| Arc::new(provision::UnconfiguredProvisioner))
    }

    /// A VM the provisioner created could not be registered: destroy it so it
    /// does not bill unseen, and say so (or say it could not be) in the refusal.
    fn abandon_provisioned(
        provisioner: &dyn provision::Provisioner,
        resource_id: &str,
        mut refusal: RunnerRefusal,
    ) -> RunnerError {
        if let provision::Teardown::Failed(why) = provisioner.teardown(resource_id) {
            refusal.message = format!(
                "{} The VM ({}) could not be destroyed either ({}); remove it in your cloud console so it stops billing.",
                refusal.message,
                plain(resource_id, 80),
                plain(&why, 200)
            );
        }
        refusal.into()
    }

    /// Whether ssh may be run at all: on a platform that runs remote runners,
    /// with an ssh binary. The local reads (the list, the sessions, the tick,
    /// remove) look at a runner only when this holds, and otherwise answer from
    /// the record, as they do when ssh is missing.
    fn ssh_usable(&self) -> bool {
        self.runs_here() && self.deps().ssh.available()
    }

    fn gate_ssh(&self) -> Result<(), RunnerRefusal> {
        if self.deps().ssh.available() {
            Ok(())
        } else {
            Err(refuse(
                Code::SshUnavailable,
                "/usr/bin/ssh is not available here, so remote runners cannot be used. They \
                 work from macOS and Linux.",
            ))
        }
    }

    /// Refuses on an OS that does not run remote runners ([`platform_supported`]),
    /// before ssh is looked for, anything is read from a host or a VM is asked
    /// for, so the refusal names the platform rather than whatever would have
    /// failed first.
    fn gate_platform(&self) -> Result<(), RunnerRefusal> {
        if self.runs_here() {
            return Ok(());
        }
        Err(refuse(
            Code::PlatformUnsupported,
            format!(
                "Remote runners are not supported on {}: they work from Unix-like systems \
                 such as macOS and Linux. Nothing was sent and nothing was created.",
                os_label()
            ),
        ))
    }

    /// The gate of the calls exempt from the platform refusal, as teardown is:
    /// the approvals list (a local read) and revoking (which only narrows
    /// access). Where runners run they still need ssh, as before; off platform
    /// they answer from local state and never ask a host.
    fn gate_local(&self) -> Result<(), RunnerError> {
        self.gate_features(false)?;
        if self.runs_here() {
            self.gate_ssh()?;
        }
        Ok(())
    }

    fn gate(&self, snapshot_import: bool) -> Result<(), RunnerError> {
        self.gate_platform()?;
        self.gate_features(snapshot_import)?;
        self.gate_ssh()?;
        Ok(())
    }

    // ------------------------------------------------------------ registry

    fn load(&self) -> Result<RunnersFile, RunnerRefusal> {
        registry::load(self.deps().state_path.as_deref()).map_err(state_error)
    }

    /// Load, change, save, under the service lock. Never held across ssh.
    fn update<R>(
        &self,
        change: impl FnOnce(&mut RunnersFile) -> Result<R, RunnerRefusal>,
    ) -> Result<R, RunnerRefusal> {
        let _held = self
            .shared
            .lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut file = self.load()?;
        let out = change(&mut file)?;
        registry::save(self.deps().state_path.as_deref(), &file).map_err(state_error)?;
        Ok(out)
    }

    fn runner_in<'a>(file: &'a RunnersFile, id: &str) -> Result<&'a Runner, RunnerRefusal> {
        file.runners
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| refuse(Code::UnknownRunner, "No runner has that id."))
    }

    fn session_in<'a>(
        file: &'a RunnersFile,
        session_id: &str,
    ) -> Result<(&'a Runner, &'a Session), RunnerRefusal> {
        file.runners
            .iter()
            .find_map(|r| {
                r.sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .map(|s| (r, s))
            })
            .ok_or_else(|| refuse(Code::UnknownSession, "No runner session has that id."))
    }

    fn env_for(&self, runner: &Runner) -> SshEnv {
        let mut env = self.deps().ssh.clone();
        if let Some(config) = &runner.ssh.config_file {
            env.config_file = Some(PathBuf::from(config));
        }
        if let Some(known_hosts) = &runner.ssh.known_hosts_file {
            env.known_hosts_file = Some(PathBuf::from(known_hosts));
        }
        env
    }

    /// The saved runner a chat thread on `host` runs through: the one named by
    /// `runner_id`, or, with none named, the one whose ssh alias is `host`.
    /// `Ok(None)` when none is saved for that host.
    ///
    /// A thread keeps the id it started with, and that id ends with the runner:
    /// one added again for the same host gets a new one. So an id that no runner
    /// has is looked up by `host` as if none were named.
    ///
    /// Refused when the named runner is not `host`, so its keys and its Mac
    /// sign-in never serve another machine, and when the runner is a container:
    /// a thread runs through plain ssh, which would reach the machine around the
    /// container instead. A registry that cannot be read is a refusal too,
    /// never "no runner": the pinned host key it holds would be skipped.
    fn runner_for_mavi(
        &self,
        runner_id: Option<&str>,
        host: &str,
    ) -> Result<Option<Runner>, RunnerRefusal> {
        let file = self.load()?;
        let named = runner_id.and_then(|id| Self::runner_in(&file, id.trim()).ok());
        let runner = match named {
            Some(runner) => {
                if runner.alias != host {
                    return Err(refuse(
                        Code::UnknownRunner,
                        "That saved runner is another host than the one picked.",
                    ));
                }
                runner
            }
            None => {
                let plain = |r: &&Runner| r.transport == RunnerTransport::Ssh;
                let mut named = file.runners.iter().filter(|r| r.alias == host);
                match named.clone().find(plain).or_else(|| named.next()) {
                    Some(runner) => runner,
                    None => return Ok(None),
                }
            }
        };
        if runner.transport != RunnerTransport::Ssh {
            return Err(refuse(
                Code::InvalidConfig,
                "That runner is a container. A thread there would run on the machine around \
                 it instead, so it was not started. Pick a host reached over ssh.",
            ));
        }
        Ok(Some(runner.clone()))
    }

    /// The [`SshEnv`] of a chat thread's host, with the shared connections and
    /// the pinned `config_file` and `known_hosts_file` of its saved runner, and
    /// that runner's id ([`Self::runner_for_mavi`]). The system's own when none
    /// is saved for the host.
    pub fn ssh_env_for_mavi(
        &self,
        runner_id: Option<&str>,
        host: &str,
    ) -> Result<(SshEnv, Option<String>), RunnerRefusal> {
        Ok(match self.runner_for_mavi(runner_id, host)? {
            Some(runner) => (self.env_for(&runner), Some(runner.id)),
            None => (self.deps().ssh.clone(), None),
        })
    }

    /// The Mac's Claude sign-in for a chat thread on `host`, `None` when that
    /// host is not set to use it. Judged as a runner session's start is: the
    /// person's approval for this host as it is now ([`Self::current_identity`],
    /// [`Self::mac_signin_for_start`]), and a Claude Code there that can keep the
    /// token from what the agent runs ([`super::launch::require_scrub`]). That is
    /// the version the runner check recorded; the agent's own script asks the one
    /// that will run before it takes the token.
    pub fn mavi_mac_signin_token(
        &self,
        runner_id: Option<&str>,
        host: &str,
        requested_account: Option<&str>,
    ) -> Result<Option<mac_signin::Token>, RunnerError> {
        let asked = requested_account.is_some_and(|name| !name.trim().is_empty());
        let Some(runner) = self.runner_for_mavi(runner_id, host)? else {
            if asked {
                return Err(refuse(
                    Code::UnknownRunner,
                    "The Mac's sign-in is used only on a saved runner. Add this host under Runners first.",
                )
                .into());
            }
            return Ok(None);
        };
        if let Err(refusal) = self.gate(false) {
            // Runners are not served here, so none of them has an approval.
            return if asked { Err(refusal) } else { Ok(None) };
        }
        let current = self.current_identity(&runner)?;
        let Some((token, _)) =
            self.mac_signin_for_start(&runner, "claude", requested_account, &current)?
        else {
            return Ok(None);
        };
        let tools = runner.tools.as_ref().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "This host was not checked yet, so the Mac's sign-in is not sent there. Run the runner check first.",
            )
        })?;
        super::launch::require_scrub(tools)?;
        Ok(Some(token))
    }

    /// How commands reach a container runner, `None` for a plain SSH runner
    /// (whose commands run in the host's login shell). Every branch is named,
    /// so a transport added later cannot fall through to running on a host:
    /// a container on another host is reached only by its pinned ssh hop and
    /// then the runtime's `exec`.
    fn exec_route(&self, runner: &Runner) -> Result<Option<ssh::ExecRoute>, RunnerRefusal> {
        let via = || {
            runner
                .transport
                .container_via()
                .map_err(|msg| refuse(Code::InvalidConfig, msg))?
                .ok_or_else(|| {
                    refuse(
                        Code::InvalidConfig,
                        "A container runner has no container exec transport.",
                    )
                })
        };
        match &runner.transport {
            RunnerTransport::Ssh => Ok(None),
            RunnerTransport::OciExec { .. } => Ok(Some(ssh::ExecRoute::local(via()?))),
            RunnerTransport::OciRemoteExec { .. } => {
                self.gate_ssh()?;
                Ok(Some(ssh::ExecRoute::over_ssh(
                    via()?,
                    self.env_for(runner),
                    &runner.alias,
                )?))
            }
        }
    }

    /// Git's `core.sshCommand`, `ssh.variant` and the program word for
    /// `tool` (`--receive-pack` / `--upload-pack`) for this runner.
    fn git_route(
        &self,
        runner: &Runner,
        tool: &str,
    ) -> Result<(String, &'static str, String), RunnerRefusal> {
        match self.exec_route(runner)? {
            None => Ok((
                ssh::git_ssh_command(&self.env_for(runner))?,
                "ssh.variant=ssh",
                sh_quote(tool)?,
            )),
            Some(route) => {
                let (command, variant) = route.git_transport()?;
                Ok((command, variant, route.git_program(tool)?))
            }
        }
    }

    // ------------------------------------------------------------ retry gates

    /// Counts a login `runner_id` turned down and holds the tick off it for the
    /// next step of the ladder (2, 5, then 10 minutes). Any other failure (a
    /// network drop) changes nothing: the kill switch keeps trying those.
    fn note_refusal(&self, runner_id: &str, code: Code) {
        if !is_login_refusal(code) {
            return;
        }
        let now = self.now_ms();
        let mut gates = self
            .shared
            .retry_gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let gate = gates.entry(runner_id.to_string()).or_insert(RetryGate {
            refusals: 0,
            not_before: now,
        });
        let wait = i64::try_from(auth_backoff_delay(gate.refusals).as_millis()).unwrap_or(i64::MAX);
        gate.refusals = gate.refusals.saturating_add(1);
        gate.not_before = now.saturating_add(wait);
    }

    /// The runner answered, or the person asked for it again: no more waiting.
    fn clear_retry_gate(&self, runner_id: &str) {
        self.shared
            .retry_gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(runner_id);
    }

    /// The person asked for something on `runner` now: no more waiting, and a
    /// runner another Waylode took over may be taken back.
    fn person_asked(&self, runner: &Runner) {
        self.clear_retry_gate(&runner.id);
        #[cfg(unix)]
        if let Some(path) = runner
            .tools
            .as_ref()
            .and_then(|t| t.waylode_ptyd.as_deref())
        {
            ptyd::forget_taken_over(&runner.alias, path);
        }
    }

    fn retry_due(&self, runner_id: &str, now: i64) -> bool {
        self.shared
            .retry_gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(runner_id)
            .is_none_or(|gate| now >= gate.not_before)
    }

    // ------------------------------------------------------------ ssh helpers

    /// Runs a fixed script on the runner: the script on stdin to `sh -s -- <args>`.
    fn run_script(
        &self,
        runner: &Runner,
        what: &str,
        script: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Run, RunnerRefusal> {
        if let Some(via) = self.exec_route(runner)? {
            let mut remote_argv = vec!["sh".to_string(), "-s".to_string()];
            if !args.is_empty() {
                remote_argv.push("--".to_string());
                remote_argv.extend(args.iter().map(|a| (*a).to_string()));
            }
            let spec = via.build_pipe_command(&remote_argv)?;
            return ssh::run_transport_spec(
                &spec,
                Some(script.as_bytes()),
                timeout,
                ssh::MAX_OUTPUT,
            )?
            .check(what);
        }
        let env = self.env_for(runner);
        let mut remote = String::from("sh -s");
        if !args.is_empty() {
            remote.push_str(" --");
            for arg in args {
                remote.push(' ');
                remote.push_str(&sh_quote(arg)?);
            }
        }
        let argv = ssh::batch_argv(&env, &runner.alias, &remote)?;
        ssh::run(
            &env,
            &argv,
            Some(script.as_bytes()),
            timeout,
            ssh::MAX_OUTPUT,
        )?
        .check(what)
    }

    /// Writes `data` to `<home>/.waylode-runner/sessions/<sid>/<name>` (private).
    fn put_session_file(
        &self,
        runner: &Runner,
        sid: &str,
        name: &str,
        data: &[u8],
    ) -> Result<(), RunnerRefusal> {
        // `sid` and `name` are fixed alphabets here; check rather than trust.
        if !is_session_id(sid) || !matches!(name, "lane.bundle" | "start.sh" | "prompt.txt") {
            return Err(refuse(Code::UnknownSession, "That is not a session file."));
        }
        let shell_body = format!(
            "umask 077 && mkdir -p {dir} && cat > {dir}/{name}",
            dir = wire::session_dir(sid)
        );
        if let Some(via) = self.exec_route(runner)? {
            let spec =
                via.build_pipe_command(&["/bin/sh".to_string(), "-c".to_string(), shell_body])?;
            ssh::run_transport_spec(&spec, Some(data), TRANSFER_TIMEOUT, ssh::MAX_OUTPUT)?
                .check("Uploading to the session folder")?;
            return Ok(());
        }
        let env = self.env_for(runner);
        let remote = format!("/bin/sh -c '{shell_body}'");
        let argv = ssh::batch_argv(&env, &runner.alias, &remote)?;
        ssh::run(&env, &argv, Some(data), TRANSFER_TIMEOUT, ssh::MAX_OUTPUT)?
            .check("Uploading to the session folder")?;
        Ok(())
    }

    /// Returns the persistent multiplexed `waylode-ptyd connect` client for
    /// `runner`, connecting once and reusing it across all concurrent RPCs and
    /// active tabs so `waylode-ptyd`'s single-client-per-daemon invariant holds.
    fn ptyd_client(
        &self,
        runner: &Runner,
        waylode_ptyd: &str,
        asked: Asked,
    ) -> Result<Arc<RemotePtydClient>, RunnerRefusal> {
        let connect_lock = {
            let mut locks = self
                .shared
                .ptyd_connect_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            locks
                .entry(runner.id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = connect_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let existing = self
            .shared
            .ptyd_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&runner.id)
            .cloned();
        if let Some(existing) = existing {
            // A person is not made to wait until ssh notices a dead link.
            if existing.is_alive()
                && existing.matches(&runner.alias, waylode_ptyd)
                && (asked == Asked::Refresh || existing.answers())
            {
                return Ok(existing);
            }
        }
        let stale = self
            .shared
            .ptyd_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&runner.id);
        if let Some(old) = stale {
            old.close();
        }
        let take_over = asked == Asked::ForPerson;
        let client = if let Some(via) = self.exec_route(runner)? {
            let remote = ssh::ptyd_connect_command(waylode_ptyd, take_over)?;
            let spec = via.build_stream_command(&["/bin/sh".into(), "-c".into(), remote])?;
            Arc::new(RemotePtydClient::connect_transport(
                &spec,
                &runner.alias,
                waylode_ptyd,
            )?)
        } else {
            let env = self.env_for(runner);
            let own = RemotePtydClient::connect(&env, &runner.alias, waylode_ptyd, take_over);
            Arc::new(match own {
                // The stream logs in by itself, which a host that asks a person
                // turns down. Only a sign-in that is still open is worth a
                // second try: any other would be one more failed login there.
                Err(refusal)
                    if refusal.code == Code::SshAuthFailed
                        && ssh::is_shared(&env, &runner.alias) =>
                {
                    RemotePtydClient::connect_shared(&env, &runner.alias, waylode_ptyd, take_over)?
                }
                own => own?,
            })
        };
        self.shared
            .ptyd_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runner.id.clone(), Arc::clone(&client));
        Ok(client)
    }

    fn evict_ptyd_client(&self, runner_id: &str) {
        let removed = self
            .shared
            .ptyd_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(runner_id);
        if let Some(client) = removed {
            client.close();
        }
        self.shared
            .remote_homes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(runner_id);
    }

    fn remote_home(&self, runner: &Runner) -> Result<String, RunnerRefusal> {
        if let Some(cached) = self
            .shared
            .remote_homes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&runner.id)
            .cloned()
        {
            return Ok(cached);
        }
        let run = if let Some(via) = self.exec_route(runner)? {
            let spec = via.build_pipe_command(&[
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s\\n' \"$HOME\"".into(),
            ])?;
            ssh::run_transport_spec(&spec, None, CONFIG_TIMEOUT, ssh::MAX_OUTPUT)?
                .check("Resolving the runner home directory")?
        } else {
            let env = self.env_for(runner);
            let argv = ssh::batch_argv(&env, &runner.alias, "printf '%s\\n' \"$HOME\"")?;
            ssh::run(&env, &argv, None, CONFIG_TIMEOUT, ssh::MAX_OUTPUT)?
                .check("Resolving the runner home directory")?
        };
        let home = String::from_utf8_lossy(&run.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .to_string();
        if !home.starts_with('/') || !ssh::is_remote_text(&home) {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner did not report a valid absolute $HOME path.",
            ));
        }
        self.shared
            .remote_homes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runner.id.clone(), home.clone());
        Ok(home)
    }

    /// Lists live session ids (`<sid>` without the `wl-` prefix) held by `runner`,
    /// dispatching to either `waylode-ptyd` (`Request::List`) or `tmux list-sessions`.
    fn list_sessions(
        &self,
        runner: &Runner,
        tools: &Tools,
        asked: Asked,
    ) -> Result<LiveSessions, RunnerRefusal> {
        let listed = self.ask_sessions(runner, tools, asked);
        match &listed {
            Ok(_) => self.clear_retry_gate(&runner.id),
            Err(refusal) => self.note_refusal(&runner.id, refusal.code),
        }
        listed
    }

    fn ask_sessions(
        &self,
        runner: &Runner,
        tools: &Tools,
        asked: Asked,
    ) -> Result<LiveSessions, RunnerRefusal> {
        match ptyd::select_transport(tools)? {
            SessionTransport::Tmux(_) => self.list_tmux(runner, tools),
            SessionTransport::WaylodePtyd(ptyd_path) => {
                #[cfg(unix)]
                {
                    let client = self.ptyd_client(runner, ptyd_path, asked)?;
                    match client.list() {
                        Ok(listings) => Ok(listings
                            .into_iter()
                            .filter(|item| !item.ending)
                            .filter_map(|item| {
                                wire::sid_of_tmux_session(&item.id)
                                    .filter(|sid| is_session_id(sid))
                                    // The listing does not say who is attached.
                                    .map(|sid| (sid.to_string(), None))
                            })
                            .collect()),
                        Err(err) => {
                            if !client.is_alive() {
                                self.evict_ptyd_client(&runner.id);
                            }
                            Err(err)
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = (ptyd_path, asked);
                    Err(refuse(
                        Code::PlatformUnsupported,
                        "waylode-ptyd remote transport is only supported on Unix.",
                    ))
                }
            }
        }
    }

    /// The tmux session names (`wl-<sid>` without the prefix) the runner holds,
    /// each with how many terminals are attached to it.
    fn list_tmux(&self, runner: &Runner, tools: &Tools) -> Result<LiveSessions, RunnerRefusal> {
        const FORMAT: &str = "#{session_name}:#{session_attached}";
        let run = if let Some(via) = self.exec_route(runner)? {
            let spec = via.build_pipe_command(&[
                tools.tmux.clone(),
                "-L".to_string(),
                wire::TMUX_SOCKET.to_string(),
                "list-sessions".to_string(),
                "-F".to_string(),
                FORMAT.to_string(),
            ])?;
            ssh::run_transport_spec(&spec, None, KILL_TIMEOUT, ssh::MAX_OUTPUT)?
        } else {
            let env = self.env_for(runner);
            let remote = format!(
                "{} -L {} list-sessions -F {}",
                sh_quote(&tools.tmux)?,
                wire::TMUX_SOCKET,
                sh_quote(FORMAT)?
            );
            let argv = ssh::batch_argv(&env, &runner.alias, &remote)?;
            ssh::run(&env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT)?
        };
        match run.status {
            0 => Ok(String::from_utf8_lossy(&run.stdout)
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split(':');
                    let sid = wire::sid_of_tmux_session(parts.next()?)?;
                    let attached = parts.next().and_then(|count| count.trim().parse().ok());
                    is_session_id(sid).then(|| (sid.to_string(), attached))
                })
                .collect()),
            1 if no_tmux_server(&run.stderr) => Ok(LiveSessions::new()),
            _ => Err(run
                .check("Listing tmux sessions")
                .err()
                .unwrap_or_else(|| refuse(Code::RemoteFailed, "Listing tmux sessions failed."))),
        }
    }

    fn stop_one(
        &self,
        runner: &Runner,
        tools: &Tools,
        sid: &str,
    ) -> Result<StopFound, RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        match ptyd::select_transport(tools)? {
            SessionTransport::Tmux(_) => {
                let run = if let Some(via) = self.exec_route(runner)? {
                    let spec = via.build_pipe_command(&[
                        tools.tmux.clone(),
                        "-L".to_string(),
                        wire::TMUX_SOCKET.to_string(),
                        "kill-session".to_string(),
                        "-t".to_string(),
                        wire::tmux_session(sid),
                    ])?;
                    match ssh::run_transport_spec(&spec, None, KILL_TIMEOUT, ssh::MAX_OUTPUT) {
                        Ok(run) => run,
                        Err(error) => return Ok(StopFound::Unreachable(error)),
                    }
                } else {
                    let env = self.env_for(runner);
                    let remote = format!(
                        "{} -L {} kill-session -t {}",
                        sh_quote(&tools.tmux)?,
                        wire::TMUX_SOCKET,
                        sh_quote(&wire::tmux_session(sid))?
                    );
                    let argv = ssh::batch_argv(&env, &runner.alias, &remote)?;
                    match ssh::run(&env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT) {
                        Ok(run) => run,
                        // ssh could not run or timed out: the runner was not reached.
                        Err(error) => return Ok(StopFound::Unreachable(error)),
                    }
                };
                match run.status {
                    0 => Ok(StopFound::Stopped),
                    255 => Ok(StopFound::Unreachable(ssh::classify_failure(&run.stderr))),
                    1 if no_tmux_server(&run.stderr)
                        || run
                            .stderr
                            .to_ascii_lowercase()
                            .contains("can't find session") =>
                    {
                        Ok(StopFound::NotRunning)
                    }
                    _ => Err(run
                        .check("Stopping the tmux session")
                        .err()
                        .unwrap_or_else(|| {
                            refuse(Code::RemoteFailed, "Stopping the tmux session failed.")
                        })),
                }
            }
            SessionTransport::WaylodePtyd(ptyd_path) => {
                #[cfg(unix)]
                {
                    let client = match self.ptyd_client(runner, ptyd_path, Asked::ForPerson) {
                        Ok(client) => client,
                        Err(err) if err.code == Code::RunnerNotReady => return Err(err),
                        Err(err) => return Ok(StopFound::Unreachable(err)),
                    };
                    let remote_id = wire::tmux_session(sid);
                    let listings = match client.list() {
                        Ok(listings) => listings,
                        Err(err) => {
                            if !client.is_alive() {
                                self.evict_ptyd_client(&runner.id);
                            }
                            return Ok(StopFound::Unreachable(err));
                        }
                    };
                    let running = listings
                        .iter()
                        .any(|item| !item.ending && item.id == remote_id);
                    if !running {
                        return Ok(StopFound::NotRunning);
                    }
                    match client.kill(&remote_id) {
                        Ok(()) => Ok(StopFound::Stopped),
                        Err(ptyd::CallError::Transport(err)) => {
                            if !client.is_alive() {
                                self.evict_ptyd_client(&runner.id);
                            }
                            Ok(StopFound::Unreachable(err))
                        }
                        Err(ptyd::CallError::Remote(msg)) => {
                            if msg.to_ascii_lowercase().contains("not found") {
                                Ok(StopFound::NotRunning)
                            } else {
                                Err(refuse(Code::RemoteFailed, msg))
                            }
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = ptyd_path;
                    Err(refuse(
                        Code::PlatformUnsupported,
                        "waylode-ptyd remote transport is only supported on Unix.",
                    ))
                }
            }
        }
    }

    // ------------------------------------------------------------ status, list

    /// Where remote runners stand, from local state only: never an error, never ssh.
    pub fn status(&self) -> RunnerStatus {
        let mut problem = None;
        if let Err(error) = registry::load(self.deps().state_path.as_deref()) {
            problem = Some(error.0);
        }
        let multiplexing = self.deps().ssh.control_dir.is_some();
        RunnerStatus {
            build: "present",
            primary: true,
            problem,
            platform_supported: self.runs_here(),
            multiplexing,
            multiplexing_note: if multiplexing {
                None
            } else {
                self.deps().multiplexing_note.clone()
            },
            kill_switch_problem: self.tick_problem(),
        }
    }

    pub fn list(&self) -> Result<Vec<RunnerView>, RunnerError> {
        self.gate_features(false)?;
        let file = self.load()?;
        // One scan of the approvals serves every runner, and ssh is asked only
        // about the runners whose switch is on, a few at a time.
        let records = self
            .approvals()
            .ok()
            .and_then(|store| store.list().ok())
            .map(|listing| listing.items);
        let states = self.signin_states(&file.runners, records.as_deref().unwrap_or(&[]));
        Ok(file
            .runners
            .iter()
            .zip(states)
            .map(|(runner, state)| {
                let mut view = Self::view(runner);
                // The host's own login is not what the agent will use here.
                if let Some(probe) = view.last_probe.as_mut() {
                    Self::label_signin(probe, state);
                }
                view
            })
            .collect())
    }

    fn label_signin(probe: &mut RunnerProbe, state: SigninState) {
        match state {
            SigninState::Off => {}
            SigninState::Holds => mac_signin::label_probe(probe),
            SigninState::Unverified => mac_signin::label_probe_unverified(probe),
        }
    }

    /// Where the Mac sign-in stands for `runner`, given every approval record
    /// (any runner's). Asks ssh where the host goes only when the switch is on.
    fn signin_state(
        &self,
        runner: &Runner,
        records: &[approval::RemoteApproval],
        timeout: Duration,
    ) -> SigninState {
        let own = records
            .iter()
            .filter(|record| record.runner_id == runner.id);
        if !approval::wants_mac_signin(own.clone()) {
            return SigninState::Off;
        }
        match self.current_identity_within(runner, timeout) {
            Err(_) => SigninState::Unverified,
            Ok(current) => {
                if approval::mac_signin_holder(own, self.now_ms(), &current).is_some() {
                    SigninState::Holds
                } else {
                    SigninState::Off
                }
            }
        }
    }

    /// [`Self::signin_state`] for every runner, reading at most
    /// [`LIST_IDENTITY_FANOUT`] hosts at once.
    fn signin_states(
        &self,
        runners: &[Runner],
        records: &[approval::RemoteApproval],
    ) -> Vec<SigninState> {
        let mut states = vec![SigninState::Off; runners.len()];
        let wanting: Vec<usize> = (0..runners.len())
            .filter(|&at| {
                approval::wants_mac_signin(
                    records
                        .iter()
                        .filter(|record| record.runner_id == runners[at].id),
                )
            })
            .collect();
        for group in wanting.chunks(LIST_IDENTITY_FANOUT) {
            let answers: Vec<(usize, SigninState)> = std::thread::scope(|scope| {
                let handles: Vec<_> = group
                    .iter()
                    .map(|&at| {
                        let runner = &runners[at];
                        scope.spawn(move || {
                            (
                                at,
                                self.signin_state(runner, records, LIST_IDENTITY_TIMEOUT),
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .zip(group)
                    .map(|(handle, &at)| handle.join().unwrap_or((at, SigninState::Unverified)))
                    .collect()
            });
            for (at, state) in answers {
                states[at] = state;
            }
        }
        states
    }

    /// What each host is right now, for a listing: `ssh -G` for at most
    /// [`LIST_IDENTITY_FANOUT`] hosts at once, each bounded by
    /// [`LIST_IDENTITY_TIMEOUT`]. A host that cannot be read in time is `None`
    /// (shown as unverified), never a guess. Answers come back in input order.
    fn listing_identities(&self, runners: &[&Runner]) -> Vec<Option<approval::Current>> {
        let mut out = Vec::with_capacity(runners.len());
        for group in runners.chunks(LIST_IDENTITY_FANOUT) {
            std::thread::scope(|scope| {
                let handles: Vec<_> = group
                    .iter()
                    .map(|&runner| {
                        scope.spawn(move || {
                            self.current_identity_within(runner, LIST_IDENTITY_TIMEOUT)
                                .ok()
                        })
                    })
                    .collect();
                out.extend(
                    handles
                        .into_iter()
                        .map(|handle| handle.join().ok().flatten()),
                );
            });
        }
        out
    }

    /// [`Self::signin_state`] for one runner, reading its own approvals.
    fn signin_state_of(&self, runner: &Runner) -> SigninState {
        match self
            .approvals()
            .ok()
            .and_then(|store| store.for_runner(&runner.id).ok())
        {
            Some(listing) => self.signin_state(runner, &listing.items, CONFIG_TIMEOUT),
            None => SigninState::Off,
        }
    }

    fn view(runner: &Runner) -> RunnerView {
        RunnerView {
            id: runner.id.clone(),
            alias: runner.alias.clone(),
            label: runner.label.clone(),
            origin: runner.origin,
            added_at: iso(runner.added_at),
            target: runner.target.clone(),
            container: runner.transport != RunnerTransport::Ssh,
            last_probe: runner.last_probe.clone(),
            last_used_at: runner.last_used_at.map(iso),
            sessions: runner
                .sessions
                .iter()
                .filter(|s| s.state != SessionState::Ended)
                .count(),
        }
    }

    fn session_view(
        runner: &Runner,
        session: &Session,
        liveness: &str,
        attached: Option<u32>,
    ) -> RunnerSession {
        RunnerSession {
            id: session.id.clone(),
            runner_id: runner.id.clone(),
            runner_label: runner.label.clone(),
            repo_path: session.repo_path.clone(),
            launcher: session.launcher.clone(),
            mode: session.mode.clone(),
            created_at: iso(session.created_at),
            head: session.head.clone(),
            state: session.state,
            liveness: liveness.to_string(),
            brought_back: session.brought_back_tree.is_some(),
            ungated: true,
            run_id: session.run_id.clone(),
            attached,
        }
    }

    /// A session record this build cannot read, as the list shows it: whatever
    /// text it holds, bounded and stripped of control characters, with the
    /// liveness `unsupported`. `state` is `ended` because nothing here may act on
    /// it (stop, reconnect and clean up find no session of that id).
    fn unsupported_view(runner: &Runner, record: &serde_json::Value) -> RunnerSession {
        let text = |key: &str, max: usize| {
            record
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(|value| plain(value, max))
                .unwrap_or_default()
        };
        RunnerSession {
            id: text("id", 64),
            runner_id: runner.id.clone(),
            runner_label: runner.label.clone(),
            repo_path: text("repo_path", 4096),
            launcher: text("launcher", 64),
            mode: None,
            created_at: iso(record
                .get("created_at")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)),
            head: text("head", 64),
            state: SessionState::Ended,
            liveness: "unsupported".to_string(),
            brought_back: false,
            ungated: true,
            run_id: None,
            attached: None,
        }
    }

    fn activity_of(runner: &Runner) -> Activity {
        Activity {
            last_used_at: runner.last_used_at,
            live_sessions: runner
                .sessions
                .iter()
                .filter(|s| s.state != SessionState::Ended)
                .count(),
            not_brought_back: runner
                .sessions
                .iter()
                .filter(|s| s.brought_back_tree.is_none())
                .count(),
        }
    }

    /// What the later provisioning lane asks: how a runner has been used.
    pub fn activity(&self, runner_id: &str) -> Result<Activity, RunnerError> {
        self.gate_features(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?;
        Ok(Self::activity_of(runner))
    }

    // ------------------------------------------------------------ add, probe, remove

    fn probe_via(&self, env: &SshEnv, alias: &str) -> Result<probe::Evaluated, RunnerRefusal> {
        let argv = ssh::batch_argv(env, alias, "sh -s")?;
        let run = ssh::run(
            env,
            &argv,
            Some(probe::SCRIPT.as_bytes()),
            PROBE_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("The probe")?;
        let facts = probe::parse(&run.stdout)?;
        Ok(probe::evaluate(&facts, iso(self.now_ms())))
    }

    fn probe_runner(&self, runner: &Runner) -> Result<probe::Evaluated, RunnerRefusal> {
        if let Some(via) = self.exec_route(runner)? {
            let spec = via.build_pipe_command(&["sh".to_string(), "-s".to_string()])?;
            let run = ssh::run_transport_spec(
                &spec,
                Some(probe::SCRIPT.as_bytes()),
                PROBE_TIMEOUT,
                ssh::MAX_OUTPUT,
            )?
            .check("The probe")?;
            let facts = probe::parse(&run.stdout)?;
            return Ok(probe::evaluate(&facts, iso(self.now_ms())));
        }
        self.probe_via(&self.env_for(runner), &runner.alias)
    }

    /// `refusal` with a sentence on which agent ssh asked, when it is an
    /// authentication failure: an app opened from the Dock does not have the
    /// agent a terminal has, and "load the key" does not say so. Says how many
    /// keys the agent holds, never which.
    pub(super) fn with_agent_note(
        env: &SshEnv,
        config_stdout: &[u8],
        mut refusal: RunnerRefusal,
    ) -> RunnerRefusal {
        if refusal.code != Code::SshAuthFailed {
            return refusal;
        }
        let values = ssh::config_values(config_stdout);
        let note = agent_sentence(
            values.get("identityagent").map(String::as_str),
            &|name| std::env::var(name).ok().filter(|value| !value.is_empty()),
            &|| {
                let mut tool = env.clone();
                tool.ssh = sibling_ssh_tool(&env.ssh, "ssh-add");
                match ssh::run(&tool, &["-l".into()], None, AGENT_TIMEOUT, ssh::MAX_OUTPUT) {
                    Ok(run) if run.status == 0 => AgentAnswer::Keys(
                        String::from_utf8_lossy(&run.stdout)
                            .lines()
                            .filter(|line| !line.trim().is_empty())
                            .count(),
                    ),
                    Ok(run) if run.status == 1 => AgentAnswer::NoKeys,
                    Ok(run) if run.status == 2 => AgentAnswer::NoAgent,
                    _ => AgentAnswer::NotAsked,
                }
            },
        );
        refusal.message = format!("{} {note}", refusal.message);
        refusal
    }

    /// A runner's label: the text given, or the host alias when it is blank.
    fn clean_label(label: Option<&str>, alias: &str) -> Result<String, RunnerRefusal> {
        match label.map(str::trim).filter(|l| !l.is_empty()) {
            Some(label) if label.len() <= 80 && !label.chars().any(char::is_control) => {
                Ok(label.to_string())
            }
            Some(_) => Err(refuse(
                Code::RunnerNotReady,
                "That label is too long or has control characters.",
            )),
            None => Ok(alias.to_string()),
        }
    }

    /// Changes only the label a runner is shown under: its id, host key,
    /// sessions and approvals stay. A local write; the host is not asked.
    pub fn rename(&self, runner_id: &str, label: &str) -> Result<RunnerView, RunnerError> {
        self.gate_features(false)?;
        let renamed = self.update(|file| {
            let runner = file
                .runners
                .iter_mut()
                .find(|r| r.id == runner_id)
                .ok_or_else(|| refuse(Code::UnknownRunner, "No runner has that id."))?;
            runner.label = Self::clean_label(Some(label), &runner.alias)?;
            Ok(runner.clone())
        })?;
        let mut view = Self::view(&renamed);
        if let Some(probe) = view.last_probe.as_mut() {
            Self::label_signin(probe, self.signin_state_of(&renamed));
        }
        Ok(view)
    }

    /// Pins the key ssh just verified this host with from the person's own
    /// `known_hosts`: approvals are bound to a runner's pinned keys, so a runner
    /// without a pin could never be approved. Which key ssh used is not said, so
    /// each candidate is proved by probing with it alone. `None` when the files
    /// name no single key that passes; the runner then stays unpinned.
    #[allow(clippy::too_many_arguments)]
    fn pin_recorded_key(
        &self,
        env: &SshEnv,
        config_stdout: &[u8],
        alias: &str,
        host: &str,
        port: &str,
        name: &str,
        id: &str,
    ) -> Result<Option<(super::hostkey::ScannedKey, PathBuf, probe::Evaluated)>, RunnerRefusal>
    {
        for key in super::hostkey::recorded_keys(env, config_stdout, host, port, name) {
            let line = super::hostkey::named_key_line(name, &key.key_type, &key.key_b64);
            let path = self.write_pinned_known_hosts(id, &line)?;
            let mut pinned = env.clone();
            pinned.known_hosts_file = Some(path.clone());
            match self.probe_via(&pinned, alias) {
                Ok(evaluated) => return Ok(Some((key, path, evaluated))),
                Err(refusal) => {
                    let _ = std::fs::remove_file(&path);
                    let not_this_key = matches!(
                        refusal.code,
                        Code::HostKeyUnknown | Code::HostKeyChanged | Code::HostKeyAlgorithm
                    );
                    if !not_this_key {
                        return Err(refusal);
                    }
                }
            }
        }
        Ok(None)
    }

    /// Writes `line` (one `known_hosts` line from [`super::hostkey`]: a pinned
    /// key or a host CA) to this runner's own file, mode 0600.
    fn write_pinned_known_hosts(
        &self,
        runner_id: &str,
        line: &str,
    ) -> Result<PathBuf, RunnerRefusal> {
        ssh::write_pinned_known_hosts(self.config_dir("a pinned host key")?, runner_id, line)
    }

    /// The folder `runners.json` lives in, where GitPulse keeps the files it
    /// owns for runners.
    fn config_dir(&self, what: &str) -> Result<&Path, RunnerRefusal> {
        self.deps()
            .state_path
            .as_deref()
            .and_then(Path::parent)
            .ok_or_else(|| {
                refuse(
                    Code::InvalidConfig,
                    format!(
                        "The Waylode configuration folder could not be resolved to store {what}."
                    ),
                )
            })
    }

    fn remove_owned_known_hosts(&self, path_str: &str) {
        let Some(base_dir) = self.deps().state_path.as_deref().and_then(Path::parent) else {
            return;
        };
        let owned_dir = base_dir.join(ssh::KNOWN_HOSTS_DIR);
        let path = Path::new(path_str);
        if path.parent() == Some(owned_dir.as_path()) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn write_provisioned_ssh_config(
        &self,
        runner_id: &str,
        reg: &provision::Registration,
    ) -> Result<PathBuf, RunnerRefusal> {
        ssh::write_provisioned_ssh_config(self.config_dir("ssh_config")?, runner_id, reg)
    }

    fn remove_owned_ssh_config(&self, path_str: &str) {
        let Some(base_dir) = self.deps().state_path.as_deref().and_then(Path::parent) else {
            return;
        };
        let owned_dir = base_dir.join(ssh::SSH_CONFIGS_DIR);
        let path = Path::new(path_str);
        if path.parent() == Some(owned_dir.as_path()) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn format_hourly_usd(cents: u64) -> String {
        format!("${:.2}/hr", (cents as f64) / 100.0)
    }

    fn current_period_ym(&self) -> String {
        provision::utc_period_ym_from_ms(self.now_ms())
    }

    /// The lifetime a VM made for `req` gets, and so the hours its budget
    /// reservation covers: the request's, else the configured one, else
    /// [`provision::DEFAULT_MAX_LIFETIME_S`].
    fn effective_max_lifetime_s(
        &self,
        req: &provision::ProvisionRequest,
    ) -> Result<u64, RunnerError> {
        if let Some(secs) = req.max_lifetime_s {
            return Ok(secs);
        }
        let dir = self.cloud_vms_config_dir()?;
        let cfg = provision::load_cloud_vms_config_in_dir(&dir)
            .map_err(|msg| refuse(Code::InvalidConfig, msg))?;
        Ok(cfg
            .and_then(|cfg| cfg.max_lifetime_s)
            .unwrap_or(provision::DEFAULT_MAX_LIFETIME_S))
    }

    fn budget_view(file: &RunnersFile, period_ym: &str) -> ProvisionBudgetView {
        let cap = file.provision_budget.as_ref();
        let monthly_cap_cents = cap.map_or(0, |c| c.monthly_cap_cents);
        let current_spend_cents = cap.map_or(0, |c| c.effective_spend_cents(period_ym));
        let remaining_cents = monthly_cap_cents.saturating_sub(current_spend_cents);
        let cap_set = monthly_cap_cents > 0;
        let vms = file
            .runners
            .iter()
            .filter(|r| r.origin == Origin::Provisioned)
            .filter_map(|r| {
                let rec = r.provisioner.as_ref()?;
                let act = Self::activity_of(r);
                let hourly_cost_cents = rec.hourly_cost_cents.unwrap_or(0);
                Some(CloudVmView {
                    id: r.id.clone(),
                    alias: r.alias.clone(),
                    label: r.label.clone(),
                    kind: rec.kind.clone(),
                    resource_id: rec.resource_id.clone(),
                    region: rec.region.clone(),
                    size: rec.size.clone(),
                    hourly_cost_cents,
                    hourly_cost_usd: Self::format_hourly_usd(hourly_cost_cents),
                    reserved_cents: rec.reserved_cents.unwrap_or(hourly_cost_cents),
                    idle_destroy_after_s: rec.idle_destroy_after_s,
                    live_sessions: act.live_sessions,
                    not_brought_back: act.not_brought_back,
                    ungated: true,
                })
            })
            .collect();
        ProvisionBudgetView {
            cap_set,
            monthly_cap_cents,
            current_spend_cents,
            remaining_cents,
            period_ym: period_ym.to_string(),
            vms,
        }
    }

    /// Reads the Cloud VM monthly budget status and provisioned VM list,
    /// starting the spend over in the file when the UTC month has changed.
    pub fn provision_budget_status(&self) -> Result<ProvisionBudgetView, RunnerError> {
        self.gate_cloud_vms()?;
        let period_ym = self.current_period_ym();
        let file = self.load()?;
        let stale = file
            .provision_budget
            .as_ref()
            .is_some_and(|b| b.period_ym.as_deref() != Some(period_ym.as_str()));
        if !stale {
            return Ok(Self::budget_view(&file, &period_ym));
        }
        let view = self.update(|file| {
            if let Some(budget) = file.provision_budget.as_mut() {
                budget.rollover_if_needed(&period_ym);
            }
            Ok(Self::budget_view(file, &period_ym))
        })?;
        Ok(view)
    }

    fn cloud_vms_config_dir(&self) -> Result<PathBuf, RunnerError> {
        self.deps()
            .state_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .or_else(crate::insights::spend::effective_config_dir)
            .ok_or_else(|| {
                refuse(
                    Code::StateUnusable,
                    "Could not resolve configuration directory for cloud-vms.json.",
                )
                .into()
            })
    }

    /// Reads the BYOK AWS `cloud-vms.json` configuration (no secrets).
    pub fn get_cloud_vms_config(&self) -> Result<provision::CloudVmsConfigView, RunnerError> {
        self.gate_cloud_vms()?;
        let dir = self.cloud_vms_config_dir()?;
        match provision::load_cloud_vms_config_in_dir(&dir) {
            Ok(Some(cfg)) => Ok(provision::CloudVmsConfigView::from(cfg)),
            Ok(None) => Ok(provision::CloudVmsConfigView::default()),
            Err(msg) => Err(refuse(Code::InvalidConfig, msg).into()),
        }
    }

    /// Validates and saves the BYOK AWS `cloud-vms.json` configuration and
    /// syncs the positive monthly budget cap into `runners.json`.
    pub fn save_cloud_vms_config(
        &self,
        input: provision::CloudVmsConfigInput,
    ) -> Result<provision::CloudVmsConfigView, RunnerError> {
        self.gate_cloud_vms()?;
        let dir = self.cloud_vms_config_dir()?;
        let saved = provision::save_cloud_vms_config_in_dir(&dir, &input)
            .map_err(|msg| refuse(Code::InvalidConfig, msg))?;
        let cap = saved.monthly_budget_cap_cents;
        let period_ym = self.current_period_ym();
        self.update(|file| {
            let current_spend_cents = file
                .provision_budget
                .as_ref()
                .map_or(0, |b| b.effective_spend_cents(&period_ym));
            file.provision_budget = Some(provision::BudgetCapConfig {
                monthly_cap_cents: cap,
                current_spend_cents,
                hard_stop: Some(true),
                period_ym: Some(period_ym.clone()),
            });
            Ok(())
        })?;
        Ok(provision::CloudVmsConfigView::from(saved))
    }

    /// Sets an explicit positive monthly Cloud VM budget cap in `runners.json`.
    pub fn set_provision_budget(
        &self,
        monthly_cap_cents: u64,
    ) -> Result<ProvisionBudgetView, RunnerError> {
        self.gate_cloud_vms()?;
        if monthly_cap_cents == 0 {
            return Err(refuse(
                Code::BudgetRequired,
                "Monthly budget cap must be greater than $0.00.",
            )
            .into());
        }
        let period_ym = self.current_period_ym();
        let view = self.update(|file| {
            let current_spend_cents = file
                .provision_budget
                .as_ref()
                .map_or(0, |b| b.effective_spend_cents(&period_ym));
            file.provision_budget = Some(provision::BudgetCapConfig {
                monthly_cap_cents,
                current_spend_cents,
                hard_stop: Some(true),
                period_ym: Some(period_ym.clone()),
            });
            Ok(Self::budget_view(file, &period_ym))
        })?;
        Ok(view)
    }

    /// Provisions a Cloud VM through the configured [`provision::Provisioner`]
    /// after checking an explicit budget cap and an out-of-band pinned host
    /// public key (never TOFU). [`Self::gate_cloud_vms`] is called first and
    /// passes every call: no edition or entitlement gate applies to the person's
    /// own (BYOK) cloud account.
    pub fn provision_vm(
        &self,
        mut req: provision::ProvisionRequest,
    ) -> Result<RunnerView, RunnerError> {
        // A VM made here could never be used (or even registered: its pinned
        // files would be backslash paths), and it would bill until torn down.
        self.gate_platform()?;
        self.gate_cloud_vms()?;
        provision::validate_provision_request(&req)
            .map_err(|msg| refuse(Code::InvalidConfig, msg))?;

        // What the budget counts for one hour of this VM: the adapter's table
        // price for the resolved instance type, never a default.
        let hourly_cents = self
            .provisioner()
            .hourly_cents(&req)
            .map_err(|msg| refuse(Code::InvalidConfig, msg))?;
        // Passed on in the request, so the adapter asks for the same lifetime
        // the budget reserves.
        let max_lifetime_s = self.effective_max_lifetime_s(&req)?;
        req.max_lifetime_s = Some(max_lifetime_s);
        {
            let file = self.load()?;
            if file.runners.iter().any(|r| r.alias == req.alias) {
                return Err(refuse(
                    Code::AlreadyAdded,
                    "A runner with that host alias is already registered.",
                )
                .into());
            }
            if file.runners.len() >= registry::MAX_RUNNERS {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "There are too many runners; remove or teardown one first.",
                )
                .into());
            }
            if let Err(msg) = provision::validate_budget_before_provision(
                file.provision_budget.as_ref(),
                hourly_cents,
                max_lifetime_s,
                &self.current_period_ym(),
            ) {
                let code = if file
                    .provision_budget
                    .as_ref()
                    .is_some_and(|b| b.monthly_cap_cents > 0)
                {
                    Code::BudgetExceeded
                } else {
                    Code::BudgetRequired
                };
                return Err(refuse(code, msg).into());
            }
        }

        let provisioner = self.provisioner();
        let outcome = provisioner
            .provision(&req)
            .map_err(|msg| refuse(Code::ProvisionFailed, msg))?;
        // From here the VM exists and bills: every refusal below destroys it.
        let created = outcome.resource_id.clone();
        let abandon =
            |refusal: RunnerRefusal| Self::abandon_provisioned(&*provisioner, &created, refusal);
        if let Err(msg) = outcome.registration.validate() {
            let code = if outcome.registration.transport.uses_ssh() {
                Code::HostKeyUnknown
            } else {
                Code::InvalidConfig
            };
            return Err(abandon(refuse(code, msg)));
        }

        let id = match random_hex(6) {
            Ok(hex) => format!("r-{hex}"),
            Err(err) => return Err(abandon(err)),
        };
        let (ssh_ref, known_hosts_path, ssh_config_path, target) =
            match &outcome.registration.transport {
                // A container on another host is reached through that host
                // exactly as an SSH runner is: its own pinned known_hosts and
                // ssh_config, written here, never the person's own files.
                RunnerTransport::Ssh | RunnerTransport::OciRemoteExec { .. } => {
                    let (key_type, key_b64) = match provision::validate_host_public_key(
                        &outcome.registration.host_public_key,
                    ) {
                        Ok(key) => key,
                        Err(msg) => return Err(abandon(refuse(Code::HostKeyUnknown, msg))),
                    };
                    let port = outcome.registration.effective_port();
                    let port_str = port.to_string();
                    let known_hosts_path = match self.write_pinned_known_hosts(
                        &id,
                        &super::hostkey::host_key_line(
                            &outcome.registration.host,
                            &port_str,
                            &key_type,
                            &key_b64,
                        ),
                    ) {
                        Ok(path) => path,
                        Err(err) => return Err(abandon(err)),
                    };
                    let ssh_config_path =
                        match self.write_provisioned_ssh_config(&id, &outcome.registration) {
                            Ok(p) => p,
                            Err(err) => {
                                let _ = std::fs::remove_file(&known_hosts_path);
                                return Err(abandon(err));
                            }
                        };
                    let ssh_ref = SshRef {
                        config: None,
                        config_file: ssh_config_path.to_str().map(str::to_string),
                        known_hosts_file: known_hosts_path.to_str().map(str::to_string),
                    };
                    let mut target = format!(
                        "{}@{}:{port}",
                        outcome.registration.user, outcome.registration.host
                    );
                    if let RunnerTransport::OciRemoteExec {
                        runtime, container, ..
                    } = &outcome.registration.transport
                    {
                        target.push_str(&format!(" {runtime}://{container}"));
                    }
                    (
                        ssh_ref,
                        Some(known_hosts_path),
                        Some(ssh_config_path),
                        target,
                    )
                }
                RunnerTransport::OciExec {
                    runtime, container, ..
                } => (
                    SshRef::none(),
                    None,
                    None,
                    format!("{runtime}://{container}"),
                ),
            };

        let now = self.now_ms();
        let period_ym = provision::utc_period_ym_from_ms(now);
        let reserved_cents =
            provision::calculate_reserved_cents(outcome.hourly_cost_cents, max_lifetime_s);
        let runner = Runner {
            id: id.clone(),
            alias: outcome.registration.alias.clone(),
            label: req.label.trim().to_string(),
            added_at: now,
            origin: Origin::Provisioned,
            transport: outcome.registration.transport.clone(),
            ssh: ssh_ref,
            target,
            provisioner: Some(ProvisionerRecord {
                kind: provisioner.kind().to_string(),
                resource_id: outcome.resource_id,
                created_at: now,
                idle_destroy_after_s: req.idle_destroy_after_s,
                hourly_cost_cents: Some(outcome.hourly_cost_cents),
                reserved_cents: Some(reserved_cents),
                region: Some(req.region.trim().to_string()),
                size: Some(req.size.trim().to_string()),
            }),
            last_probe: None,
            tools: None,
            last_used_at: None,
            sessions: Vec::new(),
            unsupported: Vec::new(),
        };
        let view = Self::view(&runner);

        if let Err(err) = self.update(|file| {
            if file.runners.iter().any(|r| r.alias == runner.alias) {
                return Err(refuse(
                    Code::AlreadyAdded,
                    "A runner with that host alias is already registered.",
                ));
            }
            if file.runners.len() >= registry::MAX_RUNNERS {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "There are too many runners; remove or teardown one first.",
                ));
            }
            if let Some(budget) = file.provision_budget.as_mut() {
                budget.rollover_if_needed(&period_ym);
            }
            if let Err(msg) = provision::validate_budget_before_provision(
                file.provision_budget.as_ref(),
                outcome.hourly_cost_cents,
                max_lifetime_s,
                &period_ym,
            ) {
                let code = if file
                    .provision_budget
                    .as_ref()
                    .is_some_and(|b| b.monthly_cap_cents > 0)
                {
                    Code::BudgetExceeded
                } else {
                    Code::BudgetRequired
                };
                return Err(refuse(code, msg));
            }
            if let Some(budget) = file.provision_budget.as_mut() {
                budget.current_spend_cents =
                    budget.current_spend_cents.saturating_add(reserved_cents);
            }
            file.runners.push(runner);
            Ok(())
        }) {
            if let Some(path) = &known_hosts_path {
                let _ = std::fs::remove_file(path);
            }
            if let Some(path) = &ssh_config_path {
                let _ = std::fs::remove_file(path);
            }
            return Err(abandon(err));
        }

        Ok(view)
    }

    /// Tears down a provisioned Cloud VM.
    ///
    /// Refuses with [`Code::SessionRunning`] when `live_sessions > 0` or
    /// `not_brought_back > 0` unless `confirmed == true`. Only removes the
    /// runner from `runners.json` when [`Provisioner::teardown`] succeeds.
    pub fn teardown_vm(
        &self,
        runner_id: &str,
        confirmed: bool,
    ) -> Result<TeardownOutcome, RunnerError> {
        self.gate_cloud_vms()?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        let Some(record) = runner
            .provisioner
            .clone()
            .filter(|_| runner.origin == Origin::Provisioned)
        else {
            return Err(refuse(
                Code::InvalidConfig,
                "That runner is not a provisioned Cloud VM.",
            )
            .into());
        };
        let activity = Self::activity_of(&runner);
        if (activity.live_sessions > 0 || activity.not_brought_back > 0) && !confirmed {
            return Err(refuse(
                Code::SessionRunning,
                format!(
                    "Cloud VM '{}' has {} live session(s) and {} unreturned worktree(s). Bring work back or confirm teardown.",
                    plain(&runner.label, 80),
                    activity.live_sessions,
                    activity.not_brought_back
                ),
            )
            .into());
        }
        if !confirmed {
            let message = format!(
                "Destroy Cloud VM '{}' ({}) and remove it from Waylode?",
                plain(&runner.label, 80),
                plain(&record.resource_id, 64)
            );
            if !(self.deps().confirm)("Teardown Cloud VM?", &message) {
                return Err(
                    refuse(Code::Declined, "You declined, so the Cloud VM was kept.").into(),
                );
            }
        }

        let result = match self.provisioner().teardown(&record.resource_id) {
            provision::Teardown::Destroyed => "destroyed",
            provision::Teardown::AlreadyGone => "already_gone",
            provision::Teardown::Failed(reason) => {
                return Err(refuse(Code::ProvisionFailed, reason).into());
            }
        };

        let now_ms = self.now_ms();
        let period_ym = provision::utc_period_ym_from_ms(now_ms);
        let (known_hosts_to_clean, ssh_config_to_clean, refunded_cents) = self.update(|file| {
            let Some(pos) = file.runners.iter().position(|r| r.id == runner_id) else {
                return Err(refuse(Code::UnknownRunner, "No runner has that id."));
            };
            let removed = file.runners.remove(pos);
            let mut refunded_cents = 0;
            if let Some(budget) = file.provision_budget.as_mut() {
                budget.rollover_if_needed(&period_ym);
                // A reservation made in another month is not in this month's
                // spend, so there is nothing of it to give back.
                if provision::utc_period_ym_from_ms(record.created_at) == period_ym {
                    if let (Some(reserved), Some(hourly)) =
                        (record.reserved_cents, record.hourly_cost_cents)
                    {
                        refunded_cents = provision::calculate_teardown_refund_cents(
                            reserved,
                            hourly,
                            record.created_at,
                            now_ms,
                        );
                        budget.current_spend_cents =
                            budget.current_spend_cents.saturating_sub(refunded_cents);
                    }
                }
            }
            Ok((
                removed.ssh.known_hosts_file,
                removed.ssh.config_file,
                refunded_cents,
            ))
        })?;
        self.forget_approvals(runner_id);
        self.clear_retry_gate(runner_id);
        if let Some(path) = known_hosts_to_clean {
            self.remove_owned_known_hosts(&path);
        }
        if let Some(path) = ssh_config_to_clean {
            self.remove_owned_ssh_config(&path);
        }

        let mut detail = format!("Cloud VM {} is {result}.", plain(&runner.label, 80));
        if refunded_cents > 0 {
            detail.push_str(&format!(
                " Refunded ${:.2} unused reservation to the monthly budget.",
                (refunded_cents as f64) / 100.0
            ));
        }
        Ok(TeardownOutcome {
            runner_id: runner.id,
            resource_id: record.resource_id,
            result: result.to_string(),
            detail,
        })
    }

    /// Registers the host alias `alias` as a runner: probes it, reads where ssh
    /// says it goes, optionally pins an explicit `host_public_key` into
    /// GitPulse-owned `known_hosts` (no TOFU), and asks the person in a native dialog.
    pub fn add(
        &self,
        alias: &str,
        label: Option<&str>,
        host_public_key: Option<&str>,
    ) -> Result<RunnerView, RunnerError> {
        self.add_with_pins(
            alias,
            label,
            AddPins {
                host_public_key,
                host_ca_line: None,
            },
        )
    }

    /// [`Self::add`] with the pins the person supplies. A pasted
    /// `host_public_key` onboards a host a key scan cannot reach (behind a jump
    /// host or proxy); a `host_ca_line` (`@cert-authority <host> <key>`) pins a
    /// host-certificate authority instead of one key. Each is shown with its
    /// fingerprint and confirmed before any connection, and the two are
    /// mutually exclusive. Neither is ever fetched from the network.
    pub fn add_with_pins(
        &self,
        alias: &str,
        label: Option<&str>,
        pins: AddPins<'_>,
    ) -> Result<RunnerView, RunnerError> {
        let AddPins {
            host_public_key,
            host_ca_line,
        } = pins;
        self.gate(false)?;
        if host_public_key.is_some() && host_ca_line.is_some() {
            return Err(refuse(
                Code::InvalidConfig,
                "Give a host key or a host CA, not both.",
            )
            .into());
        }
        ssh::validate_alias(alias)?;
        let label = Self::clean_label(label, alias)?;
        let pinned_key = match host_public_key {
            Some(raw) => Some(super::hostkey::parse_pasted_key(raw)?),
            None => None,
        };
        {
            let file = self.load()?;
            if file.runners.iter().any(|r| r.alias == alias) {
                return Err(refuse(
                    Code::AlreadyAdded,
                    "A runner with that host alias is already registered.",
                )
                .into());
            }
            if file.runners.len() >= registry::MAX_RUNNERS {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "There are too many runners; remove one first.",
                )
                .into());
            }
        }
        let mut env = self.deps().ssh.clone();
        // A shared connection that is already open answers without checking any
        // host key, so it would "verify" a pin nothing looked at. Every
        // connection made here is its own.
        env.control_dir = None;
        let config = ssh::run(
            &env,
            &ssh::config_argv(&env, alias)?,
            None,
            CONFIG_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("Reading the ssh configuration")?;
        let (target, host, port) = resolved_target_parts(&config.stdout)?;
        // The name ssh looks the key up under. One that cannot be written is a
        // refusal only where a pin is asked for.
        let known_name = super::hostkey::known_hosts_name(&config.stdout, &host, &port);

        let host_ca = match host_ca_line {
            Some(line) => {
                let mut names = vec![
                    super::hostkey::host_entry(&host, &port),
                    host.clone(),
                    alias.to_string(),
                ];
                names.extend(known_name.clone().ok());
                Some(super::hostkey::parse_host_ca(line, &names)?)
            }
            None => None,
        };
        // What the person supplied is confirmed with its fingerprint before any
        // connection is made with it.
        if let Some(key) = &pinned_key {
            let name = known_name.clone()?;
            let message = super::hostkey::supplied_key_message(alias, &host, &port, &name, key);
            if !(self.deps().confirm)("Trust this host key?", &message) {
                return Err(refuse(
                    Code::Declined,
                    "You declined the host key, so nothing was pinned and the runner was not added.",
                )
                .into());
            }
        }
        if let Some(ca) = &host_ca {
            let message = super::hostkey::host_ca_message(alias, ca);
            if !(self.deps().confirm)("Trust this host certificate authority?", &message) {
                return Err(refuse(
                    Code::Declined,
                    "You declined the certificate authority, so nothing was pinned and the runner was not added.",
                )
                .into());
            }
        }

        let id = format!("r-{}", random_hex(6)?);
        let pin_line = match (&pinned_key, &host_ca) {
            (Some(key), _) => Some(super::hostkey::named_key_line(
                &known_name.clone()?,
                &key.key_type,
                &key.key_b64,
            )),
            (None, Some(ca)) => Some(super::hostkey::host_ca_line(ca)),
            (None, None) => None,
        };
        let mut pinned_path = match &pin_line {
            Some(line) => {
                let path = self.write_pinned_known_hosts(&id, line)?;
                env.known_hosts_file = Some(path.clone());
                Some(path)
            }
            None => None,
        };
        let cleanup_pinned = |path: &Option<PathBuf>| {
            if let Some(p) = path {
                let _ = std::fs::remove_file(p);
            }
        };

        let mut attempt = self.probe_via(&env, alias);
        // Onboarding: a host whose key is nowhere on record is refused by ssh.
        // Fetch its key, let the person confirm the fingerprint, pin it, and
        // try once more. Never for a key that was pinned explicitly, and never
        // for a changed key (that refusal stands).
        if pinned_path.is_none()
            && matches!(&attempt, Err(refusal) if refusal.code == Code::HostKeyUnknown)
        {
            let name = known_name.clone()?;
            let recorded: Vec<PathBuf> = self
                .load()?
                .runners
                .iter()
                .filter_map(|r| r.ssh.known_hosts_file.as_deref().map(PathBuf::from))
                .collect();
            let key = super::hostkey::offer(
                &env,
                &config.stdout,
                alias,
                &host,
                &port,
                &name,
                &recorded,
                &*self.deps().confirm,
            )?;
            let path = self.write_pinned_known_hosts(
                &id,
                &super::hostkey::named_key_line(&name, &key.key_type, &key.key_b64),
            )?;
            env.known_hosts_file = Some(path.clone());
            pinned_path = Some(path);
            attempt = self.probe_via(&env, alias);
        }
        // ssh knew the host already: pin the key it verified for this runner.
        let mut key_note = String::new();
        if pinned_path.is_none() && attempt.is_ok() {
            let pinned = match &known_name {
                Ok(name) => {
                    self.pin_recorded_key(&env, &config.stdout, alias, &host, &port, name, &id)
                }
                Err(_) => Ok(None),
            };
            match pinned {
                Ok(Some((key, path, evaluated))) => {
                    key_note = format!(
                        "Its host key, from your known_hosts, is pinned for this runner:\n\
                         {}\n{}\n\n",
                        key.key_type, key.fingerprint
                    );
                    pinned_path = Some(path);
                    attempt = Ok(evaluated);
                }
                Ok(None) => {
                    key_note = "Waylode did not find one key for this host in your known_hosts, \
                                so none is pinned for this runner. Sessions work, but approving \
                                the host (and using your Mac's sign-in there) needs a pinned \
                                key: add the runner with its host key pasted for that.\n\n"
                        .to_string();
                }
                Err(refusal) => attempt = Err(refusal),
            }
        }

        // A host that always asks a person (a password, a code, a browser) turns
        // every check down until someone has signed in, which needs the runner
        // to exist. So that one refusal can be kept, unchecked, if the person
        // says so; every other ends the add.
        let mut refused = None;
        let (probe, tools) = match attempt {
            Ok(evaluated) => (Some(evaluated.probe), evaluated.tools),
            Err(err) => {
                let err = Self::with_agent_note(&env, &config.stdout, err);
                if err.code != Code::SshAuthFailed {
                    cleanup_pinned(&pinned_path);
                    return Err(err.into());
                }
                if pinned_path.is_none() {
                    key_note = "No host key is pinned for this runner. Approving the host needs \
                                one: add the runner with its host key pasted for that.\n\n"
                        .to_string();
                }
                refused = Some(err);
                (None, None)
            }
        };

        let verdict = if let Some(err) = &refused {
            format!(
                "Waylode couldn't check this host: it turned the login down.\n{}\n\nIf it always \
                 asks for a password, a code or a browser sign-in, add it and use Sign in on its \
                 row, then probe it. No session starts on it until it passes.",
                plain(&err.message, 600)
            )
        } else if probe.as_ref().is_some_and(|probe| probe.ready) {
            "The runner passed every required check.".to_string()
        } else {
            let problems: Vec<String> = probe
                .iter()
                .flat_map(|probe| &probe.checks)
                .filter(|c| c.required && c.status != super::types::CheckStatus::Pass)
                .map(|c| {
                    let state = match c.status {
                        super::types::CheckStatus::Fail => "failed",
                        _ => "not checked",
                    };
                    format!("- {}: {state}. {}", c.id, plain(&c.detail, 160))
                })
                .collect();
            format!(
                "The runner is NOT ready yet:\n{}\nYou can add it now and fix this later; no \
                 session starts on it until it passes.",
                problems.join("\n")
            )
        };
        let message = format!(
            "Add '{label}' ({alias}) as a runner?\n\nSSH resolves it to {target}.\n\n{key_note}{verdict}\n\n\
             Sessions on a runner run UNGATED: Waylode's command gate, collision guard and \
             notifications do not run on {label}. Only the agent's own permission mode applies. \
             Starting a session copies this repository's unpublished work (checked for secrets \
             first) to {label}.",
            label = plain(&label, 80),
            alias = plain(alias, 64),
            target = target,
        );
        let question = if refused.is_some() {
            "Add it without a check?"
        } else {
            "Add a remote runner?"
        };
        if !(self.deps().confirm)(question, &message) {
            cleanup_pinned(&pinned_path);
            return Err(refused
                .unwrap_or_else(|| {
                    refuse(Code::Declined, "You declined, so the runner was not added.")
                })
                .into());
        }

        let now = self.now_ms();
        let ssh_ref = SshRef {
            config: Some("user".into()),
            config_file: None,
            known_hosts_file: pinned_path
                .as_ref()
                .and_then(|p| p.to_str())
                .map(str::to_string),
        };
        let runner = Runner {
            id,
            alias: alias.to_string(),
            label,
            added_at: now,
            origin: Origin::User,
            transport: RunnerTransport::Ssh,
            ssh: ssh_ref,
            target,
            provisioner: None,
            last_probe: probe,
            tools,
            last_used_at: None,
            sessions: Vec::new(),
            unsupported: Vec::new(),
        };
        let view = Self::view(&runner);
        if let Err(err) = self.update(|file| {
            if file.runners.iter().any(|r| r.alias == runner.alias) {
                return Err(refuse(
                    Code::AlreadyAdded,
                    "A runner with that host alias is already registered.",
                ));
            }
            if file.runners.len() >= registry::MAX_RUNNERS {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "There are too many runners; remove one first.",
                ));
            }
            file.runners.push(runner);
            Ok(())
        }) {
            cleanup_pinned(&pinned_path);
            return Err(err.into());
        }
        Ok(view)
    }

    /// Probes a registered runner again and stores what it found.
    pub fn probe(&self, runner_id: &str) -> Result<RunnerProbe, RunnerError> {
        self.gate_platform()?;
        self.gate_features(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        if runner.transport.uses_ssh() {
            self.gate_ssh()?;
        }
        self.clear_retry_gate(runner_id);
        let evaluated = match self.probe_runner(&runner) {
            Ok(evaluated) => evaluated,
            Err(refusal) => {
                self.note_refusal(runner_id, refusal.code);
                if refusal.code == Code::SshAuthFailed && runner.transport.uses_ssh() {
                    let env = self.env_for(&runner);
                    let config = ssh::config_argv(&env, &runner.alias).and_then(|argv| {
                        ssh::run(&env, &argv, None, LIST_IDENTITY_TIMEOUT, ssh::MAX_OUTPUT)?
                            .check("Reading the ssh configuration")
                    });
                    if let Ok(config) = config {
                        return Err(Self::with_agent_note(&env, &config.stdout, refusal).into());
                    }
                }
                return Err(refusal.into());
            }
        };
        let mut stored = evaluated.probe.clone();
        // Only the answer carries the label: what is stored is what the host
        // said, and the label follows the switch, which can change at any time.
        Self::label_signin(&mut stored, self.signin_state_of(&runner));
        self.update(|file| {
            let runner = file
                .runners
                .iter_mut()
                .find(|r| r.id == runner_id)
                .ok_or_else(|| refuse(Code::UnknownRunner, "No runner has that id."))?;
            // Readiness is `last_probe.ready`, and only `start` reads it. The
            // tool paths are what stop, cleanup, reconnect, bring-back and the
            // kill-switch tick need to reach a session that already runs, so a
            // probe that finds nothing usable (a full disk, a missing agent)
            // keeps the last paths that did resolve: a runner that fails a
            // re-probe must not drop its live sessions out of the kill switch.
            runner.last_probe = Some(evaluated.probe);
            if evaluated.tools.is_some() {
                runner.tools = evaluated.tools;
            }
            Ok(())
        })?;
        Ok(stored)
    }

    /// Asks the runner which tmux sessions it holds and records what that says
    /// about each open session ([`record_miss`], [`record_seen`]). A runner with
    /// no open session is not asked and lists nothing.
    fn refresh_liveness(&self, runner_id: &str) -> Result<Look, RunnerRefusal> {
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        let Some(tools) = runner.tools.clone() else {
            return Ok(Look::NotAsked);
        };
        // An ended session is asked about again only when it was ended by
        // misses (its count says so): a check that wrongly said "gone" is undone
        // when tmux lists it, and one that was stopped is never asked.
        let open = runner
            .sessions
            .iter()
            .any(|s| s.state != SessionState::Ended || ended_by_misses(s));
        if !open {
            return Ok(Look::Listed(LiveSessions::new()));
        }
        let live = match self.list_sessions(&runner, &tools, Asked::Refresh) {
            Ok(live) => live,
            Err(refusal) => return Ok(Look::Failed(refusal)),
        };
        let now = self.now_ms();
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                for session in &mut runner.sessions {
                    let being_started = holds(&self.shared.starting, &session.id);
                    if live.contains_key(&session.id) {
                        let revived = ended_by_misses(session);
                        record_seen(session);
                        if revived {
                            // It was running all along: the misses that ended
                            // it were wrong, so it is open again.
                            session.state = SessionState::Active;
                            session.active_since.get_or_insert(now);
                        }
                        // Listed while no start here is running for it: a
                        // start that died after its tab made the session. The
                        // runner's word is the proof the first tab would give.
                        if session.state == SessionState::Starting && !being_started {
                            session.state = SessionState::Active;
                            session.active_since = Some(now);
                        }
                    } else if session.state != SessionState::StopPending {
                        // A stop-pending session is ended only by the stop path,
                        // once tmux itself says "not running" (`apply_stop`);
                        // a listing that merely lacks it never ends it.
                        record_miss(session, now, being_started);
                    }
                }
            }
            Ok(())
        })?;
        Ok(Look::Listed(live))
    }

    /// Forgets a runner after a native confirmation. Refused while a session of
    /// it is running; the files a session left on it stay (the dialog says so).
    pub fn remove(&self, runner_id: &str) -> Result<(), RunnerError> {
        self.gate_features(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        if runner.origin == Origin::Provisioned {
            return Err(refuse(
                Code::InvalidConfig,
                "Provisioned Cloud VMs must be removed with teardown_vm, not remove.",
            )
            .into());
        }
        let asked = runner.tools.is_some()
            && self.ssh_usable()
            && self.refresh_liveness(runner_id)?.listed().is_some();
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        let open: Vec<&Session> = runner
            .sessions
            .iter()
            .filter(|s| s.state != SessionState::Ended)
            .collect();
        if !open.is_empty() && asked {
            return Err(refuse(
                Code::SessionRunning,
                format!(
                    "{} session(s) are still running on {}. Stop them first.",
                    open.len(),
                    plain(&runner.label, 80)
                ),
            )
            .into());
        }
        let mut message = format!(
            "Remove the runner '{}' ({})?\n\nWaylode forgets it. Files a session left on the \
             runner (under ~/{}) are not deleted; use Clean up on a session first \
             for that.",
            plain(&runner.label, 80),
            plain(&runner.alias, 64),
            wire::RUNNER_DIR
        );
        if !runner.unsupported.is_empty() {
            message.push_str(&format!(
                "\n\n{} session record(s) were written by another build and are not readable \
                 here. Removing the runner forgets them too.",
                runner.unsupported.len()
            ));
        }
        if !open.is_empty() {
            message.push_str(&format!(
                "\n\nWaylode could not reach the runner to check, and it has {} session(s) not \
                 known to be ended. They may still be running, outside Waylode's reach.",
                open.len()
            ));
        }
        if !(self.deps().confirm)("Remove this runner?", &message) {
            return Err(refuse(Code::Declined, "You declined, so the runner was kept.").into());
        }
        let (known_hosts_to_clean, ssh_config_to_clean) = self.update(|file| {
            let Some(pos) = file.runners.iter().position(|r| r.id == runner_id) else {
                return Err(refuse(Code::UnknownRunner, "No runner has that id."));
            };
            if file.runners[pos].origin == Origin::Provisioned {
                return Err(refuse(
                    Code::InvalidConfig,
                    "Provisioned Cloud VMs must be removed with teardown_vm, not remove.",
                ));
            }
            let removed = file.runners.remove(pos);
            Ok((removed.ssh.known_hosts_file, removed.ssh.config_file))
        })?;
        self.forget_approvals(runner_id);
        self.clear_retry_gate(runner_id);
        if let Some(path) = known_hosts_to_clean {
            self.remove_owned_known_hosts(&path);
        }
        if let Some(path) = ssh_config_to_clean {
            self.remove_owned_ssh_config(&path);
        }
        Ok(())
    }

    // ------------------------------------------------------------ start

    /// What `start` needs of a runner before any connection is made.
    fn ready_tools(runner: &Runner, launcher: &str) -> Result<Tools, RunnerRefusal> {
        let not_ready = |why: &str| {
            refuse(
                Code::RunnerNotReady,
                format!(
                    "{} is not ready: {why} Probe it again from Fleet → Machines.",
                    plain(&runner.label, 80)
                ),
            )
        };
        let Some(probe) = &runner.last_probe else {
            return Err(not_ready("it has not been probed."));
        };
        if !probe.ready {
            return Err(not_ready(
                "its last probe did not pass every required check.",
            ));
        }
        let Some(tools) = &runner.tools else {
            return Err(not_ready("no tool paths are recorded for it."));
        };
        if tools.agent(launcher).is_none() {
            return Err(not_ready(&format!("it has no {launcher}.")));
        }
        Self::session_transport(runner, tools)?;
        Ok(tools.clone())
    }

    /// How sessions on `runner` are held: `waylode-ptyd` when it is recorded,
    /// otherwise tmux, but never tmux in a container. A container's `exec -i`
    /// allocates no terminal, so a tmux tab attached through it has no TTY;
    /// container runners use `waylode-ptyd connect`, which needs none.
    fn session_transport<'t>(
        runner: &Runner,
        tools: &'t Tools,
    ) -> Result<SessionTransport<'t>, RunnerRefusal> {
        let transport = ptyd::select_transport(tools)?;
        match (&runner.transport, &transport) {
            (RunnerTransport::Ssh, _) | (_, SessionTransport::WaylodePtyd(_)) => Ok(transport),
            (RunnerTransport::OciExec { .. } | RunnerTransport::OciRemoteExec { .. }, _) => {
                Err(refuse(
                    Code::RunnerNotReady,
                    format!(
                        "Runner '{}' is a container with no waylode-ptyd recorded. Waylode does \
                         not open tmux tabs in a container: its exec gives tmux no terminal. \
                         Use an image that ships waylode-ptyd and probe the runner again.",
                        plain(&runner.label, 80)
                    ),
                ))
            }
        }
    }

    /// The command or stream binding of a terminal tab for the session. The
    /// first tab (`start`) creates the remote session and runs `start.sh` in it;
    /// every later one (`reconnect`) only attaches, so it can never run the
    /// agent again.
    fn tab_for(
        &self,
        runner: &Runner,
        tools: &Tools,
        session: &Session,
        tab: TabKind,
        current: Option<&approval::Current>,
    ) -> Result<TabSpec, RunnerRefusal> {
        if !is_session_id(&session.id) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        // Where the session runs: the host as it is pinned and resolved now, so
        // an identity minted for this tab says which host it was, not which
        // alias it was reached by.
        // `None` is only for a reconnect that could not read it: the tab still
        // opens (the person is reattaching to work already running), with a
        // placement that says it was not checked (an empty digest and key set).
        let (resolved_target_hash, host_key_set) = match current {
            Some(current) => (
                current.resolved_target_hash.clone(),
                current.host_key_set.clone(),
            ),
            None => (String::new(), Vec::new()),
        };
        let placement = Placement::Ssh {
            runner_id: runner.id.clone(),
            host_alias: runner.alias.clone(),
            resolved_target_hash,
            host_key_set,
            remote_dir: format!(
                "{}/{}/{}",
                wire::RUNNER_DIR,
                wire::WORKTREES_DIR,
                session.id
            ),
            workspace: Workspace::Snapshot,
            tmux_session: wire::tmux_session(&session.id),
            runner_session_id: Some(session.id.clone()),
        };
        match Self::session_transport(runner, tools)? {
            SessionTransport::Tmux(_) => {
                let remote = match tab {
                    TabKind::First => ssh::attach_command(&tools.tmux, &session.id)?,
                    TabKind::Later => ssh::reattach_command(&tools.tmux, &session.id)?,
                };
                let mut args: Vec<String> = Vec::new();
                // `env -u` for every GITPULSE_* name the terminal sets and every one the
                // laptop's own environment holds, not a fixed three.
                for name in ssh::scrubbed_env_names() {
                    args.push("-u".into());
                    args.push(name);
                }
                // `session_transport` gives tmux only to an SSH runner.
                let env = self.env_for(runner);
                args.push(env.ssh.to_string_lossy().into_owned());
                args.extend(ssh::tab_argv(&env, &runner.alias, &remote)?);
                Ok(TabSpec {
                    repo_path: session.repo_path.clone(),
                    program: "/usr/bin/env".into(),
                    args,
                    launcher: session.launcher.clone(),
                    mode: session.mode.clone(),
                    runner: runner.alias.clone(),
                    placement,
                    transport: TabTransport::SshPty,
                })
            }
            SessionTransport::WaylodePtyd(ptyd_path) => {
                let client = self.ptyd_client(runner, ptyd_path, Asked::ForPerson)?;
                let (remote_worktree, remote_start_script, create) = match tab {
                    TabKind::First => {
                        let home = self.remote_home(runner)?;
                        (
                            Some(format!(
                                "{home}/{}/{}/{}",
                                wire::RUNNER_DIR,
                                wire::WORKTREES_DIR,
                                session.id
                            )),
                            Some(format!(
                                "{home}/{}/start.sh",
                                wire::session_dir(&session.id)
                            )),
                            true,
                        )
                    }
                    TabKind::Later => (None, None, false),
                };
                Ok(TabSpec {
                    repo_path: session.repo_path.clone(),
                    program: "/bin/sh".into(),
                    args: Vec::new(),
                    launcher: session.launcher.clone(),
                    mode: session.mode.clone(),
                    runner: runner.alias.clone(),
                    placement,
                    transport: TabTransport::RemotePtyd {
                        client,
                        remote_session_id: wire::tmux_session(&session.id),
                        remote_worktree,
                        remote_start_script,
                        create,
                    },
                })
            }
        }
    }

    /// Opens a terminal tab in `repo_path` where ssh asks the person whatever the
    /// host wants to know (a password, a code, a browser sign-in), and leaves the
    /// connection open for the calls Waylode makes afterwards. Only on the
    /// person's click: nothing else opens one. Refused when connections can't be
    /// shared, because the sign-in would then help nothing but itself.
    pub fn interactive_signin(
        &self,
        runner_id: &str,
        repo_path: &str,
        spawner: &dyn TabSpawner,
    ) -> Result<TerminalSpawned, RunnerError> {
        self.gate(false)?;
        let repo = validate_repo(repo_path)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        if !matches!(runner.transport, RunnerTransport::Ssh) {
            return Err(refuse(
                Code::RunnerNotReady,
                "Only a plain SSH runner has a sign-in to do; this one is a container.",
            )
            .into());
        }
        let env = self.env_for(&runner);
        if env.control_dir.is_none() {
            let why = self
                .deps()
                .multiplexing_note
                .as_deref()
                .unwrap_or("connection sharing is off");
            return Err(refuse(
                Code::RunnerNotReady,
                format!(
                    "Waylode can't keep a sign-in open here ({why}), so no tab was opened. Set \
                     up a login that asks for nothing, such as a key in your SSH agent."
                ),
            )
            .into());
        }
        self.person_asked(&runner);
        // Which host this is, for the session's record. The sign-in itself does
        // not depend on it, so one that can't be read is left out.
        let (resolved_target_hash, host_key_set) = self
            .current_identity(&runner)
            .map(|current| (current.resolved_target_hash, current.host_key_set))
            .unwrap_or_default();
        let mut args: Vec<String> = Vec::new();
        for name in ssh::scrubbed_env_names() {
            args.push("-u".into());
            args.push(name);
        }
        args.push(env.ssh.to_string_lossy().into_owned());
        args.extend(ssh::signin_argv(&env, &runner.alias)?);
        let tab = TabSpec {
            repo_path: repo.to_string_lossy().into_owned(),
            program: "/usr/bin/env".into(),
            args,
            launcher: "shell".into(),
            mode: None,
            runner: runner.alias.clone(),
            placement: Placement::Ssh {
                runner_id: runner.id.clone(),
                host_alias: runner.alias.clone(),
                resolved_target_hash,
                host_key_set,
                // It runs `true` in the login folder: no work, no session.
                remote_dir: String::new(),
                workspace: Workspace::Snapshot,
                tmux_session: String::new(),
                runner_session_id: None,
            },
            transport: TabTransport::SshPty,
        };
        Ok(spawner.spawn(&tab)?)
    }

    /// Closes the connection a sign-in to this runner's host left open, so the
    /// next call has to log in again. `false` when none was open.
    pub fn end_signin(&self, runner_id: &str) -> Result<bool, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?;
        Ok(ssh::end_shared(&self.env_for(runner), &runner.alias)?)
    }

    /// What the host is right now: the digest of where `ssh -G` says its alias
    /// goes, and the host keys pinned for it. Reads local configuration only,
    /// and connects to nothing. The folder is not read (`remote` is `None`).
    pub(crate) fn current_identity(
        &self,
        runner: &Runner,
    ) -> Result<approval::Current, RunnerRefusal> {
        self.current_identity_within(runner, CONFIG_TIMEOUT)
    }

    /// [`Self::current_identity`] with its own bound on `ssh -G`.
    fn current_identity_within(
        &self,
        runner: &Runner,
        timeout: Duration,
    ) -> Result<approval::Current, RunnerRefusal> {
        // Every read of who a host is now comes through here: the runners
        // list, the approvals list and the sign-in checks. Off platform the
        // host is never asked, so its approvals stay unverified.
        self.gate_platform()?;
        fn sha256_hex(text: &str) -> String {
            use sha2::Digest as _;
            let mut hex = String::with_capacity(64);
            for b in sha2::Sha256::digest(text.as_bytes()) {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex
        }
        // A container is part of who the runner is: an approval for a
        // container on a host is bound to the host's pinned keys and where its
        // alias resolves, and to the container ID, so neither a different host
        // nor a different container on the same host matches it.
        let container = match &runner.transport {
            RunnerTransport::Ssh => None,
            RunnerTransport::OciExec {
                runtime, container, ..
            } => {
                return Ok(approval::Current {
                    host_key_set: Vec::new(),
                    resolved_target_hash: sha256_hex(&format!("{runtime}://{container}")),
                    remote: None,
                });
            }
            RunnerTransport::OciRemoteExec {
                runtime, container, ..
            } => Some(format!("{runtime}://{container}")),
        };
        let env = self.env_for(runner);
        let config = ssh::run(
            &env,
            &ssh::config_argv(&env, &runner.alias)?,
            None,
            timeout,
            ssh::MAX_OUTPUT,
        )?
        .check("Reading the ssh configuration")?;
        let mut resolved_target_hash = ssh::resolved_target_hash(&config.stdout)?;
        if let Some(container) = container {
            resolved_target_hash = sha256_hex(&format!("{resolved_target_hash}|{container}"));
        }
        let host_key_set = match &runner.ssh.known_hosts_file {
            Some(path) => super::hostkey::pinned_fingerprints(Path::new(path))?,
            None => Vec::new(),
        };
        Ok(approval::Current {
            host_key_set,
            resolved_target_hash,
            remote: None,
        })
    }

    /// What the host says a folder is (its canonical path, inode and birth
    /// time). `None` for the login's home folder.
    fn read_folder(
        &self,
        runner: &Runner,
        path: Option<&str>,
    ) -> Result<approval::RemoteStat, RunnerRefusal> {
        let run = self.run_script(
            runner,
            "Reading the folder's identity",
            FOLDER_IDENTITY,
            &[path.unwrap_or("-")],
            CONFIG_TIMEOUT,
        )?;
        let values = key_values(&run.stdout);
        let reply = || {
            refuse(
                Code::RemoteFailed,
                "The host did not say what that folder is.",
            )
        };
        let path = values
            .get("path")
            .filter(|p| p.starts_with('/'))
            .ok_or_else(reply)?;
        let inode = values
            .get("inode")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(reply)?;
        // Seconds, when the host knows them (0 or nothing means it does not).
        let birth_ns = values
            .get("birth")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .and_then(|seconds| seconds.checked_mul(1_000_000_000));
        Ok(approval::RemoteStat {
            path: path.clone(),
            inode,
            birth_ns,
        })
    }

    // ------------------------------------------------------------ approvals

    /// The approvals kept on this Mac, beside `runners.json`.
    fn approvals(&self) -> Result<approval::Store, RunnerRefusal> {
        approval::Store::beside(self.deps().state_path.as_deref())
            .map_err(|e| refuse(Code::InvalidConfig, e.message()))
    }

    /// Ends every approval of a runner that is gone. A record left behind could
    /// not be matched (a runner's id is never reused), so a failure is logged and
    /// does not stop the removal.
    fn forget_approvals(&self, runner_id: &str) {
        self.evict_ptyd_client(runner_id);
        let forgotten = self
            .approvals()
            .map_err(|refusal| refusal.message)
            .and_then(|store| {
                store
                    .revoke_runner(runner_id)
                    .map_err(|error| error.message().to_owned())
            });
        if let Err(message) = forgotten {
            log::warn!(target: "runner", "the approvals of the removed runner {runner_id} were not deleted: {message}");
        }
    }

    fn approval_refusal(error: approval::ApprovalError) -> RunnerError {
        match error {
            approval::ApprovalError::Declined(message) => refuse(Code::Declined, message).into(),
            approval::ApprovalError::Refused(message) => {
                refuse(Code::InvalidConfig, message).into()
            }
        }
    }

    fn approval_view(
        runner: &Runner,
        record: &approval::RemoteApproval,
        status: &str,
    ) -> ApprovalView {
        let holds = status == "valid";
        ApprovalView {
            id: record.id(),
            runner_id: record.runner_id.clone(),
            runner_label: runner.label.clone(),
            tier: record.tier,
            remote_path: record.remote_path.clone(),
            granted_at: iso(record.granted_at),
            last_used_at: iso(record.last_used_at),
            expires_at: iso(record
                .last_used_at
                .saturating_add(approval::APPROVAL_TTL_MS)),
            status: status.to_string(),
            use_mac_signin: record.use_mac_signin,
            mac_signin_label: (record.use_mac_signin && holds).then(|| {
                match record.mac_signin_account.as_deref() {
                    Some(name) => format!("{} ({name})", mac_signin::LABEL),
                    None => mac_signin::LABEL.to_string(),
                }
            }),
            mac_signin_account: record
                .use_mac_signin
                .then(|| record.mac_signin_account.clone())
                .flatten(),
        }
    }

    /// The approvals of one runner, or of all of them. A runner whose host
    /// cannot be read just now keeps its approvals and says `unverified`: a
    /// check that could not run is never reported as one that passed. A host
    /// that is no longer the approved one has its approvals ended and named in
    /// `ended`.
    pub fn approval_list(&self, runner_id: Option<&str>) -> Result<ApprovalList, RunnerError> {
        self.gate_local()?;
        let file = self.load()?;
        let store = self.approvals()?;
        let now = self.now_ms();
        let mut list = ApprovalList {
            approvals: Vec::new(),
            ended: Vec::new(),
            refused: 0,
            truncated: false,
            mac_signin_token_saved: self.deps().tokens.present(None).ok(),
            signin_accounts: self.signin_accounts(),
        };
        let all = store.list().map_err(Self::approval_refusal)?;
        list.refused = all.refused;
        list.truncated = all.truncated;
        let with_approvals: Vec<&Runner> = file
            .runners
            .iter()
            .filter(|r| runner_id.is_none_or(|id| id == r.id))
            .filter(|r| all.items.iter().any(|record| record.runner_id == r.id))
            .collect();
        let mut identities = self.listing_identities(&with_approvals).into_iter();
        for runner in with_approvals {
            let records: Vec<_> = all
                .items
                .iter()
                .filter(|record| record.runner_id == runner.id)
                .collect();
            let current = identities.next().flatten();
            let ended = match &current {
                Some(current) => store
                    .sweep(&runner.id, now, current)
                    .map_err(Self::approval_refusal)?,
                None => Vec::new(),
            };
            for (record, verdict) in &ended {
                list.ended.push(EndedApproval {
                    id: record.id(),
                    runner_id: record.runner_id.clone(),
                    remote_path: record.remote_path.clone(),
                    reason: match verdict {
                        approval::Verdict::Expired => "expired",
                        approval::Verdict::HostKeyChanged => "host_key_changed",
                        _ => "target_changed",
                    }
                    .to_string(),
                });
            }
            let status = if current.is_some() {
                "valid"
            } else {
                "unverified"
            };
            for record in records {
                if ended.iter().any(|(gone, _)| gone.id() == record.id()) {
                    continue;
                }
                list.approvals
                    .push(Self::approval_view(runner, record, status));
            }
        }
        Ok(list)
    }

    /// Approves a host (`Tier::Host`, plain shells) or one folder on it
    /// (`Tier::Folder`, agents in inspect, ask and edit modes) after the person
    /// confirms it in a native dialog. Reads the host's keys and address from
    /// local configuration and the folder from the host, and refuses when either
    /// cannot be read, so the approval can be checked later.
    pub fn approval_grant(
        &self,
        runner_id: &str,
        tier: Tier,
        remote_path: Option<&str>,
    ) -> Result<ApprovalView, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?;
        let folder = match (tier, remote_path.map(str::trim)) {
            (Tier::Host, _) => None,
            (Tier::Folder, Some(path)) if path.starts_with('/') && !path.is_empty() => Some(path),
            (Tier::Folder, _) => {
                return Err(refuse(
                    Code::InvalidConfig,
                    "A folder approval names an absolute folder on the host.",
                )
                .into())
            }
        };
        let mut current = self.current_identity(runner)?;
        current.remote = Some(self.read_folder(runner, folder)?);
        let display = format!(
            "{} ({})",
            plain(&runner.label, 80),
            plain(&runner.alias, 80)
        );
        let record = self
            .approvals()?
            .grant_confirmed(
                &GrantRequest {
                    runner_id: &runner.id,
                    display: &display,
                    tier,
                },
                &current,
                self.now_ms(),
                &*self.deps().confirm,
            )
            .map_err(Self::approval_refusal)?;
        Ok(Self::approval_view(runner, &record, "valid"))
    }

    /// Takes an approval back. It turns the Mac sign-in off with it.
    pub fn approval_revoke(&self, approval_id: &str) -> Result<(), RunnerError> {
        self.gate_local()?;
        self.approvals()?
            .revoke(approval_id)
            .map(|_| ())
            .map_err(Self::approval_refusal)
    }

    /// The named sign-in accounts and whether each one's token is saved;
    /// `None` when their list could not be read.
    fn signin_accounts(&self) -> Option<Vec<SigninAccountView>> {
        let tokens = &self.deps().tokens;
        match tokens.accounts() {
            Ok(names) => Some(
                names
                    .into_iter()
                    .map(|name| SigninAccountView {
                        saved: tokens.present(Some(&name)).ok(),
                        name,
                    })
                    .collect(),
            ),
            Err(error) => {
                log::warn!(target: "runner", "the sign-in accounts could not be listed: {}", error.message());
                None
            }
        }
    }

    /// Checks a sign-in account name from the page.
    fn signin_account_name(account: Option<&str>) -> Result<Option<&str>, RunnerError> {
        account
            .map(crate::harness::claude_key::validate_signin_account)
            .transpose()
            .map_err(|message| refuse(Code::InvalidConfig, message).into())
    }

    /// Turns "use my Mac's Claude sign-in" on or off for an approved host, with
    /// the sign-in account it hands over (`None`: the unnamed token). Turning it
    /// on needs a native confirmation, a valid approval and that account's
    /// token saved in the Keychain.
    pub fn approval_set_mac_signin(
        &self,
        approval_id: &str,
        enabled: bool,
        account: Option<&str>,
    ) -> Result<ApprovalView, RunnerError> {
        self.gate(false)?;
        let account = Self::signin_account_name(account)?;
        let store = self.approvals()?;
        let file = self.load()?;
        let Some(record) = store
            .list()
            .map_err(Self::approval_refusal)?
            .items
            .into_iter()
            .find(|record| record.id() == approval_id)
        else {
            return Err(refuse(Code::InvalidConfig, "That host is not approved.").into());
        };
        let runner = Self::runner_in(&file, &record.runner_id)?;
        let current = self.current_identity(runner)?;
        if enabled
            && !self
                .deps()
                .tokens
                .present(account)
                .map_err(|e| refuse(Code::RunnerNotReady, e.message()))?
        {
            return Err(refuse(
                Code::RunnerNotReady,
                format!(
                    "No Claude sign-in token is saved on this Mac for {}. Run `claude \
                     setup-token`, save the token under '{}' in the Runners panel, then turn \
                     this on.",
                    mac_signin::account_text(account),
                    mac_signin::TOKEN_CONTROL
                ),
            )
            .into());
        }
        let display = Self::approval_display(runner);
        let updated = store
            .set_mac_signin_confirmed(
                approval_id,
                enabled,
                account,
                self.now_ms(),
                &current,
                &display,
                &*self.deps().confirm,
            )
            .map_err(Self::approval_refusal)?;
        Ok(Self::approval_view(runner, &updated, "valid"))
    }

    /// How a sign-in confirmation names the host.
    fn approval_display(runner: &Runner) -> String {
        format!(
            "{} ({})",
            plain(&runner.label, 80),
            plain(&runner.alias, 80)
        )
    }

    /// The sign-in accounts `holders` hand over, each once, for a message.
    fn confirmed_accounts_text(holders: &[&approval::RemoteApproval]) -> String {
        let mut accounts: Vec<String> = holders
            .iter()
            .map(|record| mac_signin::account_text(record.mac_signin_account.as_deref()))
            .collect();
        accounts.sort();
        accounts.dedup();
        accounts.join(" and ")
    }

    /// The Mac's token for a start on `runner`, when the person opted that host
    /// in and the approval holds right now; `None` when they did not, and
    /// nothing is asked of the host or the Keychain then.
    ///
    /// `requested` is a sign-in account picked for this start; without one the
    /// host's own account (the approval's) is used. Picking one never opts a
    /// host in: on a host whose switch is off, or whose approval does not hold
    /// now, it is a refusal, never a start on the host's own login. An account
    /// the host was confirmed for (one its holding approvals name) asks
    /// nothing; any other is a new grant and asks in the native dialog every
    /// time, so a page (a popout included) cannot send another account's
    /// token to a host on its own.
    ///
    /// Checked in this order and refused at the first miss, before any
    /// connection: the agent is Claude; some approval of the host has the
    /// switch on; the host is still the host that was approved (its keys and
    /// address, read now); the account is confirmed for the host, or the person
    /// confirms it now; with none picked, the host's approvals agree on one;
    /// the account's token is saved. A missing token is a refusal, not an agent
    /// started without it.
    fn mac_signin_for_start(
        &self,
        runner: &Runner,
        launcher: &str,
        requested: Option<&str>,
        current: &approval::Current,
    ) -> Result<Option<(mac_signin::Token, String)>, RunnerError> {
        let requested = Self::signin_account_name(requested)?;
        let not_opted_in = || -> RunnerError {
            refuse(
                Code::RunnerNotReady,
                format!(
                    "{} was picked for this start, but this host does not use your Mac's \
                     sign-in right now. Turn 'Use my Mac's Claude sign-in' on for it first.",
                    mac_signin::account_text(requested)
                ),
            )
            .into()
        };
        // `start_session` refused an account picked for another launcher.
        if launcher != "claude" {
            return Ok(None);
        }
        let store = match self.approvals() {
            Ok(store) => store,
            Err(refusal) => {
                // Nothing can say the switch is on, so nothing is sent.
                log::warn!(target: "runner", "the approvals could not be read, so no Mac sign-in is used: {}", refusal.message);
                if requested.is_some() {
                    return Err(not_opted_in());
                }
                return Ok(None);
            }
        };
        let wanted = store
            .for_runner(&runner.id)
            .map(|listing| listing.items.iter().any(|record| record.use_mac_signin))
            .unwrap_or(false);
        if !wanted {
            if requested.is_some() {
                return Err(not_opted_in());
            }
            return Ok(None);
        }
        let now = self.now_ms();
        store
            .sweep(&runner.id, now, current)
            .map_err(Self::approval_refusal)?;
        let listing = store
            .for_runner(&runner.id)
            .map_err(Self::approval_refusal)?;
        let holders = approval::mac_signin_holders(&listing.items, now, current);
        let Some(first) = holders.first() else {
            if requested.is_some() {
                return Err(not_opted_in());
            }
            return Ok(None);
        };
        // The accounts the person confirmed for this host are the ones its
        // holding approvals name. Any other account is a new grant, asked
        // about every time; with none picked, the host's own account is used,
        // and approvals that disagree on it are not guessed between.
        let (account, holder) = match requested {
            Some(name) => match holders
                .iter()
                .find(|record| record.mac_signin_account.as_deref() == Some(name))
            {
                Some(record) => (Some(name), *record),
                None => {
                    let message = format!(
                        "{}\n\nThis host is confirmed for {} only. Waylode will hand {} to \
                         the Claude agent you are starting now, and asks again the next time.\n\n{}",
                        Self::approval_display(runner),
                        Self::confirmed_accounts_text(&holders),
                        mac_signin::token_text(Some(name)),
                        approval::MAC_SIGNIN_RISK
                    );
                    if !(self.deps().confirm)("Use another Claude account on this host?", &message)
                    {
                        return Err(refuse(
                            Code::Declined,
                            format!(
                                "You declined, so the agent was not started with {}.",
                                mac_signin::account_text(Some(name))
                            ),
                        )
                        .into());
                    }
                    (Some(name), *first)
                }
            },
            None => {
                let account = first.mac_signin_account.as_deref();
                if holders
                    .iter()
                    .any(|record| record.mac_signin_account.as_deref() != account)
                {
                    return Err(refuse(
                        Code::RunnerNotReady,
                        format!(
                            "This host's approvals hand over different sign-in accounts ({}). \
                             Pick one for this start, or set them to the same account.",
                            Self::confirmed_accounts_text(&holders)
                        ),
                    )
                    .into());
                }
                (account, *first)
            }
        };
        match self.deps().tokens.load(account) {
            Ok(Some(token)) => Ok(Some((token, holder.id()))),
            Ok(None) => Err(refuse(
                Code::RunnerNotReady,
                format!(
                    "This host is set to use your Mac's sign-in, but no Claude sign-in token is \
                     saved on this Mac for {}. Save one under '{}' in the Runners panel, pick \
                     another account, or turn 'Use my Mac's Claude sign-in' off for this host.",
                    mac_signin::account_text(account),
                    mac_signin::TOKEN_CONTROL
                ),
            )
            .into()),
            Err(error) => Err(refuse(
                Code::RunnerNotReady,
                format!(
                    "This host is set to use your Mac's sign-in, but the token could not be read \
                     from the Keychain: {}",
                    error.message()
                ),
            )
            .into()),
        }
    }

    /// The remote command that hands bytes to a session's token pipe. The
    /// command line is a constant; the token travels on stdin. `[ -p ]` first,
    /// so a pipe that is missing is a failure and never a regular file that
    /// `cat` would create and fill.
    pub(crate) fn token_pipe_command(sid: &str, write: &str) -> Result<String, RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        let pipe = format!("{}/{}", wire::session_dir(sid), wire::TOKEN_PIPE);
        Ok(format!(
            "/bin/sh -c {}",
            sh_quote(&format!("[ -p {pipe} ] && {write} > {pipe}"))?
        ))
    }

    /// The remote command of the Mac's abort: it creates the abort mark, then
    /// writes an empty line, so `start.sh` refuses whatever it read.
    pub(crate) fn abort_command(sid: &str) -> Result<String, RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        let dir = wire::session_dir(sid);
        let pipe = format!("{dir}/{}", wire::TOKEN_PIPE);
        let mark = format!("{dir}/{}", wire::TOKEN_ABORT_MARK);
        Ok(format!(
            "/bin/sh -c {}",
            sh_quote(&format!("[ -p {pipe} ] && : > {mark} && echo > {pipe}"))?
        ))
    }

    /// Makes the pipe `start.sh` reads the token from, in the session's private folder.
    fn make_token_pipe(&self, runner: &Runner, sid: &str) -> Result<(), RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        let dir = wire::session_dir(sid);
        let shell_body = format!(
            "umask 077 && mkdir -p {dir} && mkfifo {dir}/{}",
            wire::TOKEN_PIPE
        );
        if let Some(via) = self.exec_route(runner)? {
            let spec =
                via.build_pipe_command(&["/bin/sh".to_string(), "-c".to_string(), shell_body])?;
            ssh::run_transport_spec(&spec, None, KILL_TIMEOUT, ssh::MAX_OUTPUT)?
                .check("Preparing the session's sign-in")?;
            return Ok(());
        }
        let env = self.env_for(runner);
        let remote = format!("/bin/sh -c {}", sh_quote(&shell_body)?);
        let argv = ssh::batch_argv(&env, &runner.alias, &remote)?;
        ssh::run(&env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT)?
            .check("Preparing the session's sign-in")?;
        Ok(())
    }

    /// Writes the token to the session's pipe, where `start.sh` is waiting. On
    /// failure the pipe is closed so that `start.sh` stops instead of waiting
    /// for good.
    fn deliver_mac_signin(
        &self,
        runner: &Runner,
        sid: &str,
        token: &mac_signin::Token,
    ) -> Result<(), RunnerRefusal> {
        // Allocated with room for the newline, so the push never reallocates and
        // leaves an unwiped copy behind; the line is wiped when it goes. The
        // bounded runner borrows the slice (Unix) and does not copy it.
        let mut line = zeroize::Zeroizing::new(Vec::with_capacity(token.expose().len() + 1));
        line.extend_from_slice(token.expose().as_bytes());
        line.push(b'\n');
        if let Some(via) = self.exec_route(runner)? {
            let remote = Self::token_pipe_command(sid, "cat")?;
            let spec = via.build_pipe_command(&["/bin/sh".into(), "-c".into(), remote])?;
            let sent = ssh::run_transport_spec(
                &spec,
                Some(&line[..]),
                MAC_SIGNIN_TIMEOUT,
                ssh::MAX_OUTPUT,
            )
            .and_then(|run| run.check("Handing over the Mac's sign-in"));
            if sent.is_err() {
                if let Ok(abort) = Self::abort_command(sid)
                    .and_then(|r| via.build_pipe_command(&["/bin/sh".into(), "-c".into(), r]))
                {
                    let _ =
                        ssh::run_transport_spec(&abort, None, MAC_SIGNIN_TIMEOUT, ssh::MAX_OUTPUT);
                }
            }
            return sent.map(|_| ());
        }
        let env = self.env_for(runner);
        let argv = ssh::batch_argv(&env, &runner.alias, &Self::token_pipe_command(sid, "cat")?)?;
        let sent = ssh::run(
            &env,
            &argv,
            Some(&line[..]),
            MAC_SIGNIN_TIMEOUT,
            ssh::MAX_OUTPUT,
        )
        .and_then(|run| run.check("Handing over the Mac's sign-in"));
        if sent.is_err() {
            // An empty line: `start.sh` reads nothing and exits now, rather
            // than at its own wait bound.
            if let Ok(abort) = Self::abort_command(sid)
                .and_then(|remote| ssh::batch_argv(&env, &runner.alias, &remote))
            {
                let _ = ssh::run(&env, &abort, None, MAC_SIGNIN_TIMEOUT, ssh::MAX_OUTPUT);
            }
        }
        sent.map(|_| ())
    }

    /// Deletes the hidden snapshot refs (`refs/gitpulse/runner/<runner>/<sid>`)
    /// of `repo` that no running session of the registry names and no start in
    /// this process holds: what a crash, or a delete that failed, left behind.
    /// A ref is only ever the snapshot's scaffolding, so removing one loses
    /// nothing; leaving them keeps unpublished objects alive for good.
    fn sweep_stale_hidden_refs(&self, repo: &Path, file: &RunnersFile) {
        const PREFIX: &str = "refs/gitpulse/runner/";
        let listed = match git_out(repo, &["for-each-ref", "--format=%(refname)", PREFIX]) {
            Ok(listed) => listed,
            Err(error) => {
                log::warn!(target: "runner", "could not list hidden snapshot refs: {}", error.into_message());
                return;
            }
        };
        let held = self
            .shared
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for name in listed.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let mut parts = name.strip_prefix(PREFIX).unwrap_or("").split('/');
            let (Some(runner_id), Some(sid), None) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let running = file.runners.iter().any(|r| {
                r.id == runner_id
                    && r.sessions
                        .iter()
                        .any(|s| s.id == sid && s.state != SessionState::Ended)
            });
            if running || held.contains(name) {
                continue;
            }
            if let Err(error) = git_out(repo, &["update-ref", "-d", name]) {
                log::warn!(target: "runner", "could not delete the stale snapshot ref {name}: {}", error.into_message());
            }
        }
    }

    /// Whether a task attempt may be prepared to run on `runner_id`: every
    /// refusal a start would make that is knowable without moving anything.
    /// Returns the runner's label. It judges the mode itself, whatever the
    /// caller believes the page sent.
    pub fn check_target(
        &self,
        runner_id: &str,
        launcher: &str,
        permission_mode: &str,
    ) -> Result<String, RunnerError> {
        self.gate(false)?;
        launch::validate_launcher(launcher)?;
        launch::refuse_mode(Some(permission_mode))?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?;
        Self::ready_tools(runner, launcher)?;
        Ok(runner.label.clone())
    }

    /// Where the session `session_id` stands in `runners.json`, or `None` when
    /// no runner tracks it any more (cleaned up, or its runner removed). Local
    /// state only: it never asks a runner, so a session that is `Active` here
    /// may already be over.
    pub fn session_state(&self, session_id: &str) -> Result<Option<SessionState>, RunnerError> {
        let file = self.load()?;
        Ok(file
            .runners
            .iter()
            .flat_map(|r| r.sessions.iter())
            .find(|s| s.id == session_id)
            .map(|s| s.state))
    }

    /// Moves the repository's work to the runner and starts the agent there.
    /// A start made for a task attempt that does not reach a session ends the
    /// attempt (`AttemptLink::abandon`), so a refusal never leaves it held.
    pub fn start(
        &self,
        request: StartRequest<'_>,
        spawner: &dyn TabSpawner,
    ) -> Result<RunnerStarted, RunnerError> {
        let attempt = request.attempt;
        // One start per attempt at a time. A second is refused before anything
        // and ends nothing: the attempt belongs to the start already running.
        let _attempt = match attempt {
            Some(link) => Some(
                InFlight::claim(&self.shared.attempts, link.run_id()).ok_or_else(|| {
                    refuse(
                        Code::SessionRunning,
                        "This task attempt is already being started on a runner.",
                    )
                })?,
            ),
            None => None,
        };
        let started = self.start_session(request, spawner);
        if let (Err(error), Some(attempt)) = (&started, attempt) {
            attempt.abandon(error.message());
        }
        started
    }

    fn start_session(
        &self,
        request: StartRequest<'_>,
        spawner: &dyn TabSpawner,
    ) -> Result<RunnerStarted, RunnerError> {
        // A sign-in account picked for this start is checked before anything is
        // read or built: its name must be one, and it is for Claude only.
        Self::signin_account_name(request.signin_account)?;
        if request.signin_account.is_some() && request.launcher != "claude" {
            return Err(refuse(
                Code::InvalidConfig,
                "A sign-in account is for Claude agents only.",
            )
            .into());
        }
        self.gate(false)?;
        launch::validate_launcher(request.launcher)?;
        let defaults = crate::tool_config::agent_defaults();
        let flags = launch::agent_flags(
            request.launcher,
            request.permission_mode,
            request.acknowledged,
            Path::new(request.repo_path),
            defaults.model_for(request.launcher),
        )?;
        let prompt = request.prompt.map(str::trim).filter(|p| !p.is_empty());
        if let Some(prompt) = prompt {
            if prompt.len() > MAX_PROMPT_BYTES || prompt.contains('\0') {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "The prompt is too long, or holds a NUL byte.",
                )
                .into());
            }
        }
        let repo = validate_repo(request.repo_path)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, request.runner_id)?.clone();
        let tools = Self::ready_tools(&runner, request.launcher)?;
        self.person_asked(&runner);
        if runner.sessions.len() >= registry::MAX_SESSIONS_PER_RUNNER {
            return Err(refuse(
                Code::RunnerNotReady,
                "This runner tracks too many sessions; clean some up first.",
            )
            .into());
        }
        // The Mac's sign-in, when this host is opted in. Settled before anything
        // is built or sent: a host that is set to use it and has no token to
        // give it is refused here, with nothing left on the runner.
        let head = git_out(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])
            .map_err(|_| refuse(Code::SnapshotRefused, "This repository has no commits yet."))?
            .trim()
            .to_string();
        if !is_hex_oid(&head) {
            return Err(refuse(Code::SnapshotRefused, "git did not name HEAD.").into());
        }
        let holders = git_out(
            &repo,
            &[
                "for-each-ref",
                "--contains",
                &head,
                "--count=1",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
        )
        .map_err(|e| {
            refuse(
                Code::SnapshotRefused,
                format!("git refused: {}", e.into_message()),
            )
        })?;
        if holders.trim().is_empty() {
            return Err(refuse(
                Code::SnapshotRefused,
                format!(
                    "HEAD ({}) is not on any branch, remote branch or tag, so the work could not \
                     be brought back to a place that has it. Run git branch <name> {} first, then \
                     start again.",
                    short(&head),
                    short(&head)
                ),
            )
            .into());
        }
        let repo_key = local_bundle::repo_key(&repo)?;
        let sid = random_hex(8)?;
        let hidden = format!("refs/gitpulse/runner/{}/{sid}", runner.id);
        self.sweep_stale_hidden_refs(&repo, &file);
        let _live_ref = InFlight::enter(&self.shared.in_flight, &hidden);

        // Everything that would be sent is built and checked for secrets before
        // the first ssh call: a refused send has opened no connection.
        let now = self.now_ms();
        let built = local_bundle::build_snapshot_into(
            &repo,
            &hidden,
            u64::try_from(now).unwrap_or(0),
            true,
        )?;
        let session = Session {
            id: sid.clone(),
            repo_path: repo.to_string_lossy().into_owned(),
            repo_key: repo_key.clone(),
            head: head.clone(),
            launcher: request.launcher.to_string(),
            mode: request
                .permission_mode
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            created_at: now,
            state: SessionState::Starting,
            brought_back_tree: None,
            run_id: request.attempt.map(|attempt| attempt.run_id().to_string()),
            active_since: None,
            missed: 0,
            last_missed_at: None,
        };
        // The host as it is now, read once and before anything is sent (the
        // snapshot was already checked, so a refused send still opens nothing):
        // the Mac sign-in check and the session's placement share this one
        // reading, and a host that cannot be read, or one set to use the Mac's
        // sign-in with no token to give it, refuses the start here with
        // nothing left on the runner.
        let settled = self
            .current_identity(&runner)
            .map_err(RunnerError::from)
            .and_then(|current| {
                self.mac_signin_for_start(
                    &runner,
                    request.launcher,
                    request.signin_account,
                    &current,
                )
                .map(|mac| (current, mac))
            });
        let (current, mac) = match settled {
            Ok(settled) => settled,
            Err(error) => {
                if let Err(cleanup) = git_out(&repo, &["update-ref", "-d", &hidden]) {
                    log::warn!(target: "runner", "could not remove the snapshot ref {hidden}: {}", cleanup.into_message());
                }
                return Err(error);
            }
        };
        let sign_in = if mac.is_some() {
            SignIn::MacToken
        } else {
            SignIn::Host
        };
        // No look at the runner counts against this session while it starts.
        let _starting = InFlight::enter(&self.shared.starting, &sid);
        let sent = match self.prepare_local(
            &repo,
            &tools,
            &sid,
            built.as_ref(),
            request.launcher,
            &flags,
            prompt.is_some(),
            sign_in,
        ) {
            // The session is recorded `Starting` and then the attempt claimed,
            // once everything is built and checked and before anything is
            // sent: a claim the store refuses (the task changed, the checkout
            // moved) has opened no connection, and a claimed attempt always
            // has a session on record that reconciliation can see.
            Ok(local) => match self
                .record_starting(&runner.id, &session, now)
                .map_err(RunnerError::from)
                .and_then(|()| match request.attempt {
                    Some(attempt) => attempt.claim(&sid).map_err(RunnerError::from),
                    None => Ok(()),
                }) {
                Err(error) => Err(SendFailure::Local(error)),
                Ok(()) => self
                    .send_work(
                        &local,
                        &repo,
                        &runner,
                        &tools,
                        &sid,
                        &repo_key,
                        &head,
                        built.as_ref(),
                        prompt,
                        sign_in,
                    )
                    .map_err(SendFailure::Remote),
            },
            Err(error) => Err(SendFailure::Local(error)),
        };
        // The snapshot's ref only kept its objects alive while they were built
        // and uploaded; the runner has them now (or the start failed).
        if let Err(error) = git_out(&repo, &["update-ref", "-d", &hidden]) {
            // Not silent: a ref left behind keeps unpublished objects alive.
            // The next start's sweep removes it.
            log::warn!(
                target: "runner",
                "could not delete the hidden snapshot ref {hidden}: {}",
                error.into_message()
            );
        }
        match sent {
            Ok(()) => {}
            // Nothing reached the runner: there is nothing to clean up there,
            // and a cleanup would be a connection the refusal never needed.
            Err(SendFailure::Local(error)) => {
                self.forget_session(&runner.id, &sid);
                return Err(error);
            }
            Err(SendFailure::Remote(error)) => {
                let error = self.after_failed_start(&runner, &tools, &sid, &repo_key, error);
                self.forget_session(&runner.id, &sid);
                return Err(error.into());
            }
        }

        // The final save: the runner and the record must still be there.
        let runner_id = runner.id.clone();
        let recorded = self.update(|file| {
            let runner = file
                .runners
                .iter_mut()
                .find(|r| r.id == runner_id)
                .ok_or_else(|| {
                    refuse(
                        Code::UnknownRunner,
                        "That runner was removed while the session started.",
                    )
                })?;
            let Some(stored) = runner.sessions.iter().find(|s| s.id == sid) else {
                return Err(refuse(
                    Code::UnknownSession,
                    "The session's record was removed while it started.",
                ));
            };
            // A stop while the work was on its way: the agent must never run.
            if stored.state != SessionState::Starting {
                return Err(refuse(
                    Code::UnknownSession,
                    "That session was stopped while it was starting, so its agent was not started.",
                ));
            }
            runner.last_used_at = Some(now);
            Ok(())
        });
        if let Err(error) = recorded {
            // The checkout, the bundle and the start script are on the runner,
            // and nothing here records them: remove them now rather than leave
            // files no session points at.
            let error = self.after_failed_start(&runner, &tools, &sid, &session.repo_key, error);
            self.forget_session(&runner.id, &sid);
            return Err(error.into());
        }

        let tab = self.tab_for(&runner, &tools, &session, TabKind::First, Some(&current))?;
        let terminal = spawner.spawn(&tab).map_err(|error| {
            RunnerError::Refused(refuse(
                Code::RemoteFailed,
                format!(
                    "The session {} was prepared on {}, but its terminal tab did not open: {}. \
                     Clean it up from Runners.",
                    session.id,
                    plain(&runner.label, 80),
                    error.message()
                ),
            ))
        })?;
        // A stop can still land between the check above and the tab.
        if let Some(refusal) = self.stopped_while_opening(&runner, &tools, &sid) {
            return Err(refusal.into());
        }
        // The agent's pane is now waiting on the token pipe: hand the Mac's
        // sign-in over, once, to it alone. A failure closes the pipe (the agent
        // never starts signed out) and says so; the tab it opened shows it.
        if let Some((token, approval_id)) = &mac {
            if let Err(error) = self.deliver_mac_signin(&runner, &sid, token) {
                return Err(refuse(
                    Code::RemoteFailed,
                    format!(
                        "The session {} was prepared on {} and its tab opened, but your Mac's \
                         sign-in could not be handed to it ({}), so the agent did not start. \
                         Clean it up from Runners.",
                        session.id,
                        plain(&runner.label, 80),
                        error.message
                    ),
                )
                .into());
            }
            if let Ok(store) = self.approvals() {
                if let Err(error) = store.touch(approval_id, self.now_ms()) {
                    log::warn!(target: "runner", "the approval's last use was not recorded: {}", error.message());
                }
            }
        }
        // The first tab creates the tmux session: only now is it `Active`.
        let opened = self.now_ms();
        if let Err(error) = self.update(|file| {
            if let Some(stored) = file
                .runners
                .iter_mut()
                .find(|r| r.id == runner_id)
                .and_then(|r| r.sessions.iter_mut().find(|s| s.id == sid))
            {
                if stored.state == SessionState::Starting {
                    stored.state = SessionState::Active;
                    stored.active_since = Some(opened);
                }
            }
            Ok(())
        }) {
            // Not silent: the record stays `Starting`, which the kill switch
            // still stops and which ends only after its misses.
            log::warn!(
                target: "runner",
                "session {sid} started, but its record could not be marked active: {}",
                error.message
            );
        }
        if let Some(refusal) = self.stopped_while_opening(&runner, &tools, &sid) {
            return Err(refusal.into());
        }
        let mut shown = session.clone();
        shown.state = SessionState::Active;
        shown.active_since = Some(opened);
        Ok(RunnerStarted {
            session: Self::session_view(&runner, &shown, "live", None),
            terminal,
        })
    }

    /// Whether the session was stopped while its first tab was opening, as the
    /// refusal to answer the start with. A stop that is still pending is carried
    /// out here and now, before the agent gets anywhere: the tab may not have
    /// made the session yet, so it is tried a few times before it is left to the
    /// tick.
    fn stopped_while_opening(
        &self,
        runner: &Runner,
        tools: &Tools,
        sid: &str,
    ) -> Option<RunnerRefusal> {
        let state = || self.session_state(sid).ok().flatten();
        let mut tries = 0;
        while state() == Some(SessionState::StopPending) && tries < STOP_AFTER_OPEN_TRIES {
            if tries > 0 {
                std::thread::sleep(Duration::from_secs(1));
            }
            tries += 1;
            let found = match self.stop_one(runner, tools, sid) {
                Ok(found) => found,
                Err(error) => {
                    log::warn!(target: "runner", "stopping {sid} as it opened failed: {}", error.message);
                    break;
                }
            };
            let unreachable = matches!(found, StopFound::Unreachable(_));
            if let Err(error) = self.apply_stop(runner, sid, found) {
                log::warn!(target: "runner", "recording the stop of {sid} failed: {}", error.message());
            }
            if unreachable {
                break;
            }
        }
        let rest = match state()? {
            SessionState::Ended => "",
            SessionState::StopPending => {
                " It may still be running; Waylode keeps trying to stop it while it runs."
            }
            SessionState::Starting | SessionState::Active => return None,
        };
        Some(refuse(
            Code::UnknownSession,
            format!(
                "The session {sid} was stopped while it was starting.{rest} Its files are still on \
                 {}; clean it up from Runners.",
                plain(&runner.label, 80)
            ),
        ))
    }

    /// Records `session` as `Starting` on runner `runner_id`, before its
    /// attempt is claimed and anything is sent.
    fn record_starting(
        &self,
        runner_id: &str,
        session: &Session,
        now: i64,
    ) -> Result<(), RunnerRefusal> {
        self.update(|file| {
            let runner = file
                .runners
                .iter_mut()
                .find(|r| r.id == runner_id)
                .ok_or_else(|| {
                    refuse(
                        Code::UnknownRunner,
                        "That runner was removed while the session started.",
                    )
                })?;
            if runner.sessions.len() >= registry::MAX_SESSIONS_PER_RUNNER {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "This runner tracks too many sessions; clean some up first.",
                ));
            }
            runner.sessions.push(session.clone());
            runner.last_used_at = Some(now);
            Ok(())
        })
    }

    /// Drops the record of a start that did not reach a session. Not silent
    /// when it cannot: the record then ends by its misses.
    fn forget_session(&self, runner_id: &str, sid: &str) {
        let forgotten = self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                runner.sessions.retain(|s| s.id != sid);
            }
            Ok(())
        });
        if let Err(error) = forgotten {
            log::warn!(
                target: "runner",
                "the record of the failed start {sid} could not be removed: {}",
                error.message
            );
        }
    }

    /// Everything a start reads and decides on this machine before it opens
    /// the first connection: the bundle's bytes and size, the start script and
    /// whether any history is published. A refusal here has touched nothing on
    /// the runner, so it is returned as it is, with nothing to clean up.
    #[allow(clippy::too_many_arguments)]
    fn prepare_local(
        &self,
        repo: &Path,
        tools: &Tools,
        sid: &str,
        built: Option<&Built>,
        launcher: &str,
        flags: &[String],
        has_prompt: bool,
        sign_in: SignIn,
    ) -> Result<LocalSend, RunnerError> {
        let bundle_bytes = match built {
            Some(built) => {
                let size = std::fs::metadata(&built.bundle)
                    .map_err(|_| refuse(Code::SnapshotRefused, "could not read the bundle"))?
                    .len();
                let limit = self.deps().max_bundle_bytes;
                if size > limit {
                    return Err(refuse(
                        Code::SnapshotRefused,
                        format!(
                            "The unpublished work is {} MiB, over the {} MiB that can be sent. \
                             Push the commits to a remote first; only what is not on a remote is \
                             copied.",
                            size.div_ceil(1024 * 1024),
                            limit / (1024 * 1024)
                        ),
                    )
                    .into());
                }
                Some(
                    std::fs::read(&built.bundle)
                        .map_err(|_| refuse(Code::SnapshotRefused, "could not read the bundle"))?,
                )
            }
            None => None,
        };
        let script = launch::start_script(tools, sid, launcher, flags, has_prompt, sign_in)?;
        let remotes = local_bundle::remote_tips(repo)?;
        Ok(LocalSend {
            bundle: bundle_bytes,
            script,
            has_remotes: !remotes.is_empty(),
        })
    }

    /// The connections of a start, after [`Self::prepare_local`] succeeded. A
    /// failure here may have left files on the runner.
    #[allow(clippy::too_many_arguments)]
    fn send_work(
        &self,
        local: &LocalSend,
        repo: &Path,
        runner: &Runner,
        tools: &Tools,
        sid: &str,
        repo_key: &str,
        head: &str,
        built: Option<&Built>,
        prompt: Option<&str>,
        sign_in: SignIn,
    ) -> Result<(), RunnerRefusal> {
        self.run_script(
            runner,
            "Preparing the mirror",
            ENSURE_MIRROR,
            &[&tools.git, repo_key],
            SCRIPT_TIMEOUT,
        )?;
        if local.has_remotes {
            self.push_remotes(repo, runner, tools, repo_key)?;
        }
        if let Some(bytes) = &local.bundle {
            self.put_session_file(runner, sid, "lane.bundle", bytes)?;
        }
        self.put_session_file(runner, sid, "start.sh", local.script.as_bytes())?;
        if sign_in == SignIn::MacToken {
            self.make_token_pipe(runner, sid)?;
        }
        if let Some(prompt) = prompt {
            self.put_session_file(runner, sid, "prompt.txt", prompt.as_bytes())?;
        }
        let tip = built.map_or("-", |b| b.commit.as_str());
        let done = self.run_script(
            runner,
            "Preparing the checkout",
            PREPARE,
            &[&tools.git, repo_key, sid, head, tip],
            SCRIPT_TIMEOUT,
        )?;
        if key_values(&done.stdout).get("prepared").map(String::as_str) != Some("ok") {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner did not confirm the checkout.",
            ));
        }
        Ok(())
    }

    /// Pushes the published history (`refs/remotes/*`) to the runner's mirror.
    /// Hooks are off and the mirror checks every object it receives.
    fn push_remotes(
        &self,
        repo: &Path,
        runner: &Runner,
        tools: &Tools,
        repo_key: &str,
    ) -> Result<(), RunnerRefusal> {
        let url = wire::mirror_url(&runner.alias, repo_key);
        // Git hands the program to the remote's shell as the command to run,
        // so a path with a space must arrive as one word (and, for a container
        // on another host, behind the runtime's `exec`).
        let (command, variant, program) = self.git_route(runner, &tools.git_receive_pack)?;
        let sshc = format!("core.sshCommand={command}");
        let receive = format!("--receive-pack={program}");
        git_with_timeout(
            repo,
            &hardened(&[
                "-c",
                &sshc,
                "-c",
                variant,
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.ssh.allow=always",
                "push",
                "--no-verify",
                "--no-signed",
                "--quiet",
                &receive,
                &url,
                "+refs/remotes/*:refs/remotes/*",
            ]),
            TRANSFER_TIMEOUT,
        )
        .map_err(|error| classify_git_transport(&error.into_message()))?;
        Ok(())
    }

    /// A start failed after something may have reached the runner: remove what
    /// is there, and say so if that also failed.
    fn after_failed_start(
        &self,
        runner: &Runner,
        tools: &Tools,
        sid: &str,
        repo_key: &str,
        error: RunnerRefusal,
    ) -> RunnerRefusal {
        let cleaned = self.run_script(
            runner,
            "Cleaning up",
            CLEANUP,
            &[&tools.git, repo_key, sid],
            SCRIPT_TIMEOUT,
        );
        match cleaned {
            Ok(_) => error,
            Err(_) => RunnerRefusal::new(
                error.code,
                format!(
                    "{} Files for the failed session {sid} may remain under ~/{} on {}.",
                    error.message,
                    wire::RUNNER_DIR,
                    plain(&runner.label, 80)
                ),
            ),
        }
    }

    // ------------------------------------------------------------ sessions

    /// The tracked sessions (of `repo_path`'s repository when given), with each
    /// runner asked once whether they still run. A runner that cannot be asked
    /// says `unknown`, never `ended`.
    pub fn sessions(&self, repo_path: Option<&str>) -> Result<Vec<RunnerSession>, RunnerError> {
        self.gate_features(false)?;
        let filter: Option<PathBuf> = match repo_path {
            Some(path) => Some(validate_repo(path)?),
            None => None,
        };
        let mut listings: HashMap<String, LiveSessions> = HashMap::new();
        if self.ssh_usable() {
            let ids: Vec<String> = self.load()?.runners.iter().map(|r| r.id.clone()).collect();
            let looks = fan_out(&ids, RUNNER_FANOUT, |id| {
                self.refresh_liveness(id).ok().and_then(Look::listed)
            });
            listings = ids
                .into_iter()
                .zip(looks)
                .filter_map(|(id, listed)| Some((id, listed?)))
                .collect();
        }
        let mut views = Vec::new();
        for runner in &self.load()?.runners {
            let listed = listings.get(&runner.id);
            for session in &runner.sessions {
                if let Some(wanted) = &filter {
                    if Path::new(&session.repo_path) != wanted.as_path() {
                        continue;
                    }
                }
                // What the runner said, never more: a session it did not list
                // is `unknown` until enough misses have recorded it ended.
                let liveness = match listed {
                    Some(live) if live.contains_key(&session.id) => "live",
                    Some(_) if session.state == SessionState::Ended => "ended",
                    Some(_) => "unknown",
                    None => "unknown",
                };
                let attached = listed.and_then(|live| live.get(&session.id).copied().flatten());
                views.push(Self::session_view(runner, session, liveness, attached));
            }
            // Records another build wrote that this one cannot read: shown, so
            // they are not silently lost, and never acted on.
            for record in &runner.unsupported {
                let view = Self::unsupported_view(runner, record);
                if let Some(wanted) = &filter {
                    if Path::new(&view.repo_path) != wanted.as_path() {
                        continue;
                    }
                }
                views.push(view);
            }
        }
        Ok(views)
    }

    /// Attaches a new terminal tab to a session that is still running.
    pub fn reconnect(
        &self,
        session_id: &str,
        spawner: &dyn TabSpawner,
    ) -> Result<TerminalSpawned, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let (runner, session) = Self::session_in(&file, session_id)?;
        let (runner, session) = (runner.clone(), session.clone());
        let tools = runner.tools.clone().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "No tool paths are recorded for this runner; probe it again.",
            )
        })?;
        // A session recorded as ended is refused without asking the runner.
        // One whose stop is still being retried is on its way out: attaching a
        // person to it would race the kill.
        match session.state {
            SessionState::Ended => return Err(ended_session()),
            SessionState::StopPending => {
                return Err(refuse(
                    Code::UnknownSession,
                    "A stop is pending for that session, so it cannot be reconnected to.",
                )
                .into())
            }
            SessionState::Starting => {
                return Err(refuse(
                    Code::UnknownSession,
                    "That session is still starting; its own tab opens when it is ready.",
                )
                .into())
            }
            SessionState::Active => {}
        }
        self.person_asked(&runner);
        // The runner must say the session lives. When it cannot be asked the
        // answer is "unknown", never "go ahead": a tab that attached to nothing
        // would be an error there, but the person is told here, in words.
        let live = self
            .list_sessions(&runner, &tools, Asked::ForPerson)
            .map_err(|error| {
                if error.code == Code::RunnerNotReady {
                    return error;
                }
                refuse(
                    Code::RunnerUnreachable,
                    format!(
                        "Could not check whether that session still runs, so no tab was opened: {}",
                        error.message
                    ),
                )
            })?;
        if !live.contains_key(&session.id) {
            // One miss, counted like any other: the session is ended only once
            // enough of them say so.
            let sid = session.id.clone();
            let now = self.now_ms();
            let ended = self
                .update(|file| {
                    let stored = file
                        .runners
                        .iter_mut()
                        .find(|r| r.id == runner.id)
                        .and_then(|r| r.sessions.iter_mut().find(|s| s.id == sid));
                    Ok(stored.is_some_and(|s| {
                        record_miss(s, now, holds(&self.shared.starting, &sid));
                        s.state == SessionState::Ended
                    }))
                })
                .unwrap_or(false);
            if ended {
                return Err(ended_session());
            }
            return Err(refuse(
                Code::UnknownSession,
                "The runner does not list that session right now, so no tab was opened. If it is \
                 still starting, try again in a moment.",
            )
            .into());
        }
        // `attach-session`, not the first tab's `new-session -A`: it cannot
        // create a session, so it cannot run the agent (or send its prompt) again.
        let current = match self.current_identity(&runner) {
            Ok(current) => Some(current),
            Err(error) => {
                log::warn!(target: "runner", "reconnecting without a fresh host identity: {}", error.message);
                None
            }
        };
        let tab = self.tab_for(&runner, &tools, &session, TabKind::Later, current.as_ref())?;
        let terminal = spawner.spawn(&tab)?;
        Ok(terminal)
    }

    fn record_stop(
        &self,
        runner_id: &str,
        sid: &str,
        state: SessionState,
    ) -> Result<(), RunnerRefusal> {
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                if let Some(session) = runner.sessions.iter_mut().find(|s| s.id == sid) {
                    session.state = state;
                }
            }
            Ok(())
        })
    }

    /// Stops a session's tmux session. Three-valued: a runner that could not be
    /// reached is `unreachable` and the session stays `stop_pending`.
    pub fn stop(&self, session_id: &str) -> Result<StopOutcome, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let (runner, session) = Self::session_in(&file, session_id)?;
        let (runner, session) = (runner.clone(), session.clone());
        let tools = runner.tools.clone().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "No tool paths are recorded for this runner; probe it again.",
            )
        })?;
        self.person_asked(&runner);
        let outcome = self.stop_one(&runner, &tools, &session.id)?;
        self.apply_stop(&runner, &session.id, outcome)
    }

    fn apply_stop(
        &self,
        runner: &Runner,
        sid: &str,
        outcome: StopFound,
    ) -> Result<StopOutcome, RunnerError> {
        match &outcome {
            StopFound::Unreachable(why) => self.note_refusal(&runner.id, why.code),
            StopFound::Stopped | StopFound::NotRunning => self.clear_retry_gate(&runner.id),
        }
        Ok(match outcome {
            StopFound::Stopped => {
                self.record_stop(&runner.id, sid, SessionState::Ended)?;
                StopOutcome {
                    result: "stopped".into(),
                    detail: "The tmux session was stopped.".into(),
                }
            }
            StopFound::NotRunning => {
                // Nothing to kill is not proof that nothing will run: a session
                // whose first tab has not created it yet would start after
                // this. It stays `StopPending`, so the tick kills it once it
                // appears, until its misses show it is over.
                let now = self.now_ms();
                let being_started = holds(&self.shared.starting, sid);
                let ended = self.update(|file| {
                    let stored = file
                        .runners
                        .iter_mut()
                        .find(|r| r.id == runner.id)
                        .and_then(|r| r.sessions.iter_mut().find(|s| s.id == sid));
                    Ok(stored.is_some_and(|s| {
                        record_miss(s, now, being_started);
                        if s.state == SessionState::Ended {
                            // Ended by a stop, not by a listing that lacked it.
                            s.missed = 0;
                        } else {
                            s.state = SessionState::StopPending;
                        }
                        s.state == SessionState::Ended
                    }))
                })?;
                StopOutcome {
                    result: "not_running".into(),
                    detail: if ended {
                        "The session was not running.".into()
                    } else {
                        "The session is not running on the runner now. Waylode checks again \
                         while it runs and stops it if it appears."
                            .into()
                    },
                }
            }
            StopFound::Unreachable(why) => {
                self.record_stop(&runner.id, sid, SessionState::StopPending)?;
                StopOutcome {
                    result: "unreachable".into(),
                    detail: format!(
                        "{} could not be reached, so the session may still be running. Waylode \
                         will retry while it runs. {}",
                        plain(&runner.label, 80),
                        why.message
                    ),
                }
            }
        })
    }

    /// One pass of the kill-switch tick: stops every live session whose laptop
    /// repository is paused by a team kill switch, and retries stops that could
    /// not reach their runner. It acts only while the laptop is awake, GitPulse
    /// is running and the runner is reachable.
    pub fn tick_once(&self) -> TickReport {
        let mut report = TickReport::default();
        let file = match self.load() {
            Ok(file) => file,
            Err(error) => {
                // A tick that could not read the registry has not looked at any
                // session, which is not the same as having found nothing to
                // stop. Say so every tick it happens, and keep it where
                // `cmd_runner_status` shows it.
                log::warn!(
                    target: "runner",
                    "the kill-switch tick could not read runners.json, so no remote session can be stopped from this machine until it is fixed: {}",
                    error.message
                );
                self.set_tick_problem(Some(error.message.clone()));
                report.unusable = Some(error.message);
                return report;
            }
        };
        self.set_tick_problem(None);
        let now = self.now_ms();
        let work: Vec<(&Runner, &Tools)> = file
            .runners
            .iter()
            .filter(|runner| {
                self.has_orphaned_start(runner, now)
                    || runner
                        .sessions
                        .iter()
                        .any(|s| s.state == SessionState::StopPending)
            })
            .filter_map(|runner| Some((runner, runner.tools.as_ref()?)))
            .collect();
        for (stopped, pending) in fan_out(&work, RUNNER_FANOUT, |(runner, tools)| {
            self.tick_runner(runner, tools, now)
        }) {
            report.stopped += stopped;
            report.pending += pending;
        }
        report
    }

    /// Whether `runner` has a start that died (the app quit, a crash): its record
    /// is `Starting` past the grace with no start here to finish it, and its
    /// attempt is held.
    fn has_orphaned_start(&self, runner: &Runner, now: i64) -> bool {
        runner.sessions.iter().any(|s| {
            s.state == SessionState::Starting
                && !holds(&self.shared.starting, &s.id)
                && now.saturating_sub(s.created_at) >= STARTUP_GRACE_MS
        })
    }

    /// The tick's work on one runner: how many sessions it stopped, and how many
    /// stops are still pending. A runner that turned a login down is left alone
    /// until its next try is due, and one that could not be reached is not asked
    /// again for its other sessions in the same pass.
    fn tick_runner(&self, runner: &Runner, tools: &Tools, now: i64) -> (usize, usize) {
        let waiting: Vec<&Session> = runner
            .sessions
            .iter()
            .filter(|s| s.state == SessionState::StopPending)
            .collect();
        if !self.retry_due(&runner.id, now) {
            return (0, waiting.len());
        }
        #[cfg(unix)]
        if let (false, Some(path)) = (waiting.is_empty(), tools.waylode_ptyd.as_deref()) {
            ptyd::forget_old_take_over(&runner.alias, path);
        }
        // Only the runner can say whether a dead start's tab made the session,
        // so the tick asks once the grace is over, and the misses end it.
        if self.has_orphaned_start(runner, now) && self.ssh_usable() {
            match self.refresh_liveness(&runner.id) {
                Ok(Look::Failed(why))
                    if !matches!(why.code, Code::RemoteFailed | Code::RunnerNotReady) =>
                {
                    return (0, waiting.len());
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!(target: "runner", "could not ask {} about a start that did not finish: {}", runner.alias, error.message);
                }
            }
        }
        if runner.transport.uses_ssh() && !self.ssh_usable() {
            return (0, 0);
        }
        let (mut stopped, mut pending) = (0, 0);
        for (at, session) in waiting.iter().enumerate() {
            let outcome = match self.stop_one(runner, tools, &session.id) {
                Ok(outcome) => outcome,
                Err(error) => {
                    log::warn!(target: "runner", "stopping a runner session failed: {}", error.message);
                    pending += 1;
                    continue;
                }
            };
            let unreachable = matches!(outcome, StopFound::Unreachable(_));
            match self.apply_stop(runner, &session.id, outcome) {
                // Stopped only once it is recorded over: an unreachable
                // runner, or a kill that found nothing yet, is pending.
                Ok(_) => match self.session_state(&session.id) {
                    Ok(Some(SessionState::Ended) | None) => stopped += 1,
                    _ => pending += 1,
                },
                Err(error) => {
                    log::warn!(target: "runner", "recording a runner session stop failed: {}", error.message());
                    pending += 1;
                }
            }
            if unreachable {
                pending += waiting.len() - at - 1;
                break;
            }
        }
        (stopped, pending)
    }

    // ------------------------------------------------------------ bring back, clean up

    /// Brings the session's work back into the repository's quarantine, where the
    /// person reviews it and then accepts or discards it. An agent that amended or
    /// rebased the commit the session started from is not refused: the review then
    /// compares with the newest commit both histories have, and says so.
    pub fn bring_back(&self, session_id: &str) -> Result<SnapshotReview, RunnerError> {
        self.gate(true)?;
        let file = self.load()?;
        let (runner, session) = Self::session_in(&file, session_id)?;
        let (runner, session) = (runner.clone(), session.clone());
        let tools = runner.tools.clone().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "No tool paths are recorded for this runner; probe it again.",
            )
        })?;
        let repo = validate_repo(&session.repo_path)?;
        if local_bundle::repo_key(&repo)? != session.repo_key {
            return Err(refuse(
                Code::SnapshotRefused,
                "That repository is not the one the session came from.",
            )
            .into());
        }
        let on_a_ref = git_out(
            &repo,
            &["cat-file", "-e", &format!("{}^{{commit}}", session.head)],
        )
        .is_ok()
            && !git_out(
                &repo,
                &[
                    "for-each-ref",
                    "--contains",
                    &session.head,
                    "--count=1",
                    "--format=%(refname)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ],
            )
            .map(|out| out.trim().is_empty())
            .unwrap_or(true);
        if !on_a_ref {
            return Err(refuse(
                Code::SnapshotRefused,
                format!(
                    "The commit this session started from ({}) is no longer on any branch, remote \
                     branch or tag here, so the work cannot be brought back onto it. Run git \
                     branch <name> {} to keep it, then bring the work back again.",
                    short(&session.head),
                    session.head
                ),
            )
            .into());
        }

        let collected = self.run_script(
            &runner,
            "Collecting the checkout",
            COLLECT,
            &[&tools.git, &session.repo_key, &session.id, "snapshot"],
            SCRIPT_TIMEOUT,
        )?;
        let answer = key_values(&collected.stdout);
        let (Some(tip), Some(tree)) = (answer.get("tip"), answer.get("tree")) else {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner did not say what it collected.",
            )
            .into());
        };
        if !is_hex_oid(tip) || !is_hex_oid(tree) {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner's answer was not a commit and a tree.",
            )
            .into());
        }

        let url = wire::mirror_url(&runner.alias, &session.repo_key);
        // `fetch_into_scratch` always names `ssh.variant=ssh`; the local exec
        // wrapper takes git's last argument under either variant.
        let (git_cmd, _variant, upload_pack) = self.git_route(&runner, &tools.git_upload_pack)?;
        let fetched = local_bundle::fetch_into_scratch(
            &repo,
            &url,
            &git_cmd,
            // Git hands it to the remote's shell as the program.
            &upload_pack,
            &wire::out_ref(&session.id),
            "fetched",
            std::slice::from_ref(&session.head),
        )
        .map_err(|error| classify_git_transport(error.message()))?;
        if &fetched.tip != tip {
            return Err(refuse(
                Code::SnapshotRefused,
                "What was fetched is not what the runner said it collected.",
            )
            .into());
        }
        if fetched.tip == session.head {
            return Err(refuse(
                Code::SnapshotRefused,
                "The runner made no changes, so there is nothing to bring back.",
            )
            .into());
        }
        let bare = fetched
            .bare
            .to_str()
            .ok_or_else(|| refuse(Code::SnapshotRefused, "temp path is not UTF-8"))?
            .to_string();
        // The start itself when the work builds on it. Any other answer is one of
        // its ancestors, so it is on a ref here as the start is.
        let base = git_with_timeout(
            &repo,
            &hardened(&[
                "--git-dir",
                &bare,
                "merge-base",
                &session.head,
                &fetched.tip,
            ]),
            Duration::from_secs(60),
        )
        .ok()
        .map(|out| String::from_utf8_lossy(&out).trim().to_string())
        .filter(|oid| is_hex_oid(oid))
        .ok_or_else(|| {
            refuse(
                Code::SnapshotRefused,
                "No commit was found that what the runner holds shares with the commit the \
                 session started from, so it was not brought back.",
            )
        })?;
        if base == fetched.tip {
            return Err(refuse(
                Code::SnapshotRefused,
                "The runner went back to a commit from before the session and added nothing to \
                 it, so there is nothing to bring back.",
            )
            .into());
        }
        let diverged = base != session.head;
        let lane = format!("runners/{}/{}", runner.alias, session.id);
        let (bundle, _manifest) = local_bundle::bundle_fetched(
            &repo,
            &fetched,
            &lane,
            &base,
            &session.repo_key,
            u64::try_from(self.now_ms()).unwrap_or(0),
        )?;
        let review = local_bundle::import_into_quarantine(&session.repo_path, &bundle, diverged)?;

        let (runner_id, sid, tree) = (runner.id.clone(), session.id.clone(), tree.clone());
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                if let Some(session) = runner.sessions.iter_mut().find(|s| s.id == sid) {
                    session.brought_back_tree = Some(tree);
                }
            }
            Ok(())
        })?;
        Ok(review)
    }

    // These four work on refs of a repository here and reach no runner, so what
    // was brought back stays in reach where ssh or the platform is missing.

    /// The brought-back work in `repo_path` that waits for a review.
    pub fn quarantine_list(
        &self,
        repo_path: &str,
    ) -> Result<Vec<RunnerQuarantineEntry>, RunnerError> {
        Ok(local_bundle::quarantine_list(repo_path)?)
    }

    pub fn quarantine_review(
        &self,
        repo_path: &str,
        id: &str,
    ) -> Result<SnapshotReview, RunnerError> {
        Ok(local_bundle::quarantine_review(repo_path, id)?)
    }

    /// Asks natively, then puts `branch` at the entry's work. `judge` is the
    /// write gate; see [`local_bundle::quarantine_accept`].
    pub fn quarantine_accept<V>(
        &self,
        repo_path: &str,
        id: &str,
        branch: &str,
        judge: &mut dyn FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
    ) -> Result<(Option<V>, RunnerQuarantineAccepted), RunnerError> {
        Ok(local_bundle::quarantine_accept(
            repo_path,
            id,
            branch,
            &*self.deps().confirm,
            judge,
        )?)
    }

    /// Asks natively, then deletes the entry.
    pub fn quarantine_reject(&self, repo_path: &str, id: &str) -> Result<(), RunnerError> {
        Ok(local_bundle::quarantine_reject(
            repo_path,
            id,
            &*self.deps().confirm,
        )?)
    }

    /// Removes a session's files from the runner. Refused while it runs; asks
    /// natively when the runner's checkout holds changes that were not brought back.
    pub fn cleanup(&self, session_id: &str) -> Result<(), RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let (runner, session) = Self::session_in(&file, session_id)?;
        let (runner, session) = (runner.clone(), session.clone());
        let tools = runner.tools.clone().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "No tool paths are recorded for this runner; probe it again.",
            )
        })?;
        if holds(&self.shared.starting, &session.id) {
            return Err(refuse(
                Code::SessionRunning,
                "That session is still starting. Stop it first.",
            )
            .into());
        }
        self.person_asked(&runner);
        // Cannot tell whether it runs: refuse rather than delete under it.
        let live = self.list_sessions(&runner, &tools, Asked::ForPerson)?;
        if live.contains_key(&session.id) {
            return Err(refuse(
                Code::SessionRunning,
                "That session is still running. Stop it first.",
            )
            .into());
        }
        let peek = self.run_script(
            &runner,
            "Checking the checkout",
            COLLECT,
            &[&tools.git, &session.repo_key, &session.id, "peek"],
            SCRIPT_TIMEOUT,
        );
        let unsaved = match peek {
            Ok(run) => {
                let answer = key_values(&run.stdout);
                match answer.get("tree") {
                    Some(tree) => session.brought_back_tree.as_deref() != Some(tree.as_str()),
                    None => {
                        return Err(refuse(
                            Code::RemoteFailed,
                            "The runner did not say what its checkout holds.",
                        )
                        .into())
                    }
                }
            }
            // The checkout is already gone: there is nothing left to lose.
            Err(error) if error.message.contains("checkout is gone") => false,
            Err(error) => return Err(error.into()),
        };
        if unsaved {
            let message = format!(
                "The checkout for this session on {} has changes that were not brought back since \
                 they were made. Removing it deletes them for good.\n\nRemove it anyway?",
                plain(&runner.label, 80)
            );
            if !(self.deps().confirm)("Remove work that was not brought back?", &message) {
                return Err(refuse(
                    Code::Declined,
                    "You declined, so the session's files were kept.",
                )
                .into());
            }
        }
        self.run_script(
            &runner,
            "Cleaning up",
            CLEANUP,
            &[&tools.git, &session.repo_key, &session.id],
            SCRIPT_TIMEOUT,
        )?;
        let (runner_id, sid) = (runner.id.clone(), session.id.clone());
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                runner.sessions.retain(|s| s.id != sid);
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// Whether the tick has anything to look at. A record this build cannot read may
/// be a session that still runs, so its runner is not idle; the tick itself acts
/// only on the records it can read.
pub(crate) fn tick_is_busy(file: &RunnersFile) -> bool {
    file.runners.iter().any(|r| {
        !r.unsupported.is_empty() || r.sessions.iter().any(|s| s.state != SessionState::Ended)
    })
}

/// What `ssh-add -l` said about the agent at `SSH_AUTH_SOCK`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentAnswer {
    Keys(usize),
    NoKeys,
    NoAgent,
    /// `ssh-add` could not be run or did not finish.
    NotAsked,
}

/// One sentence or two on the agent ssh used, from `IdentityAgent` as `ssh -G`
/// printed it, else `SSH_AUTH_SOCK`. Only the agent at `SSH_AUTH_SOCK` is asked
/// (`ask`) what it holds; one named by a path is only looked for, because
/// `ssh-add` would need another environment to reach it.
pub(crate) fn agent_sentence(
    identity_agent: Option<&str>,
    var: &dyn Fn(&str) -> Option<String>,
    ask: &dyn Fn() -> AgentAnswer,
) -> String {
    let setting = identity_agent.map(str::trim).filter(|s| !s.is_empty());
    match setting {
        Some(none) if none.eq_ignore_ascii_case("none") => {
            return "Your ssh configuration sets IdentityAgent none for this host, so ssh asked no \
                    agent."
                .to_string();
        }
        Some(setting) if setting != "SSH_AUTH_SOCK" && setting != "$SSH_AUTH_SOCK" => {
            let shown = plain(setting, 200);
            let path = if let Some(name) = setting.strip_prefix('$') {
                match var(name.trim_start_matches('{').trim_end_matches('}')) {
                    Some(path) => path,
                    None => {
                        return format!(
                            "IdentityAgent in your ssh configuration is {shown}, which is not set \
                             in Waylode's environment. Write the socket's path there instead."
                        );
                    }
                }
            } else if let (Some(rest), Some(home)) = (setting.strip_prefix("~/"), var("HOME")) {
                format!("{home}/{rest}")
            } else {
                setting.to_string()
            };
            // A `%` token is ssh's to expand, so that path is not looked for.
            return if path.contains('%') || Path::new(&path).exists() {
                format!(
                    "ssh uses the agent at IdentityAgent {shown}; check that it is unlocked and \
                     holds this host's key."
                )
            } else {
                format!(
                    "ssh uses the agent at IdentityAgent {shown}, but there is no socket at that \
                     path, so that agent is not running."
                )
            };
        }
        _ => {}
    }
    const LASTING: &str = "If your keys are in another agent, name its socket with IdentityAgent \
                           in ~/.ssh/config.";
    if var("SSH_AUTH_SOCK").is_none() {
        return format!(
            "ssh has no agent to ask: SSH_AUTH_SOCK is not set for Waylode, which does not read \
             your shell's startup files. {LASTING}"
        );
    }
    match ask() {
        AgentAnswer::Keys(1) => format!("The agent at SSH_AUTH_SOCK holds 1 key. {LASTING}"),
        AgentAnswer::Keys(n) => format!("The agent at SSH_AUTH_SOCK holds {n} keys. {LASTING}"),
        AgentAnswer::NoKeys => format!("The agent at SSH_AUTH_SOCK holds no keys. {LASTING}"),
        AgentAnswer::NoAgent => format!("No agent answers at SSH_AUTH_SOCK. {LASTING}"),
        AgentAnswer::NotAsked => {
            format!("The agent at SSH_AUTH_SOCK could not be asked what it holds. {LASTING}")
        }
    }
}

/// Starts the kill-switch tick on a supervised thread: a panicking tick is
/// recorded as a degraded subsystem and the loop carries on. While no session is
/// tracked it reads one small file and nothing else (not even the service is
/// built, so no socket directory is made).
pub fn start_tick() -> std::io::Result<std::thread::JoinHandle<()>> {
    crate::supervisor::spawn_loop("gitpulse-runner-killswitch", TICK_INTERVAL, || {
        let path = registry::default_path();
        let busy = match registry::load(path.as_deref()) {
            Ok(file) => tick_is_busy(&file),
            // An unreadable file is not an idle one: the sessions it holds
            // cannot be named, so they cannot be stopped. The tick runs on the
            // service, which records and logs that.
            Err(_) => true,
        };
        if !busy {
            if let Some(service) = SERVICE.get() {
                service.set_tick_problem(None);
            }
            crate::supervisor::note_recovered(KILL_SWITCH_SUBSYSTEM);
            return;
        }
        let report = RunnerService::global().tick_once();
        match &report.unusable {
            // Listed with the other degraded subsystems, which is what the
            // Health view shows.
            Some(why) => crate::supervisor::note_degraded(KILL_SWITCH_SUBSYSTEM, why),
            None => crate::supervisor::note_recovered(KILL_SWITCH_SUBSYSTEM),
        }
    })
}

/// The name the kill-switch's degraded state is listed under. Not the thread's
/// own name: the loop clears a record of that name after every tick that returns.
const KILL_SWITCH_SUBSYSTEM: &str = "runner kill switch";

const ENSURE_MIRROR: &str = include_str!("scripts/ensure_mirror.v1.sh");
const PREPARE: &str = include_str!("scripts/prepare.v1.sh");
const FOLDER_IDENTITY: &str = include_str!("scripts/folder_identity.v1.sh");
const COLLECT: &str = include_str!("scripts/collect.v1.sh");
const CLEANUP: &str = include_str!("scripts/cleanup.v1.sh");

/// The refusal for a reconnect to a session that is not running any more.
fn ended_session() -> RunnerError {
    refuse(
        Code::UnknownSession,
        "That session has ended. Its work can still be brought back or cleaned up.",
    )
    .into()
}

/// Whether tmux's stderr says there is no tmux server, which is the answer
/// "this runner holds no sessions". tmux also fails with `error connecting to
/// <socket> (<reason>)`: only a socket that is not there (`No such file or
/// directory`) is the same answer. Any other reason (`Permission denied`, a
/// socket that is not a socket) means tmux could not be asked, which says
/// nothing about the sessions and must never be counted as their absence.
fn no_tmux_server(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no server running on")
        || (lower.contains("error connecting to") && lower.contains("(no such file or directory)"))
}

/// A failed git transfer over ssh, mapped to the code that names why.
fn classify_git_transport(message: &str) -> RunnerRefusal {
    let lower = message.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || lower.contains("no matching host key")
        || lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("too many authentication failures")
        || lower.contains("could not resolve hostname")
        || lower.contains("connection timed out")
        || lower.contains("connection refused")
        || lower.contains("no route to host")
    {
        let cleaned = ssh::stderr_tail(message.as_bytes());
        return ssh::classify_failure(&cleaned);
    }
    refuse(
        Code::RemoteFailed,
        format!(
            "The transfer failed: {}",
            ssh::stderr_tail(message.as_bytes())
        ),
    )
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn a_failed_transfer_is_classified_by_what_openssh_said() {
        let cases = [
            (
                "Unable to negotiate with 10.0.0.2 port 22: no matching host key type found.",
                Code::HostKeyAlgorithm,
            ),
            (
                "Received disconnect from 10.0.0.2: Too many authentication failures",
                Code::SshAuthFailed,
            ),
            ("git@host: Authentication failed.", Code::SshAuthFailed),
            (
                "git@host: Permission denied (publickey).",
                Code::SshAuthFailed,
            ),
            ("Host key verification failed.", Code::HostKeyUnknown),
            (
                "ssh: connect to host devbox port 22: Connection refused",
                Code::RunnerUnreachable,
            ),
        ];
        for (stderr, expected) in cases {
            let refusal = classify_git_transport(stderr);
            assert_eq!(refusal.code, expected, "{stderr}: {}", refusal.message);
            assert!(refusal.message.contains(stderr), "{}", refusal.message);
        }
        // What is not ssh's failure stays a failed transfer.
        let other = classify_git_transport("fatal: repository '/tmp/missing' does not exist");
        assert_eq!(other.code, Code::RemoteFailed);
    }
}
