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
    RunnerQuarantineAcceptOutcome, RunnerQuarantineEntry, SnapshotFilePage, SnapshotReview,
};
use super::error::{Code, RunnerError, RunnerRefusal};
use super::launch::{self, SignIn};
use super::mac_signin;
use super::probe;
use super::provision;
use super::registry::{
    self, Origin, ProvisionerRecord, Runner, RunnersFile, Session, SessionState, SshRef, Tools,
};
use super::ssh::{self, sh_quote, Run, SshEnv};
use super::transport::auth_sock::{
    AuthSockBroker, AuthSockCandidate, AuthSockOutcome, AuthSockPolicy,
};
use super::transport::remote_ops::{
    self, BootstrapPlanRequest, BootstrapTool, BootstrapTrigger, LinuxArch,
};
use super::transport::supervisor::{
    MachineConnectionState, MachineStatusSnapshot, MachineSupervisorRegistry, ReconnectDecision,
};
use super::transport::RemotePosture;
use super::types::{
    ApprovalList, ApprovalView, BootstrapOutcome, CloudVmView, DiscoveredHosts, DiscoveredSshHost,
    DiscoveredTailscalePeer, EndedApproval, IncrementalSyncResult, ProvisionBudgetView,
    RunnerAliasPreflight, RunnerProbe, RunnerSession, RunnerStarted, RunnerStatus, RunnerView,
    SigninAccountView, StopOutcome, TeardownOutcome,
};
use super::wire::{self, is_session_id};
#[cfg(feature = "gui")]
use crate::desktop::confirm;
use crate::engine::git_cli::{git_with_timeout, validate_repo};
use crate::ipc_error::CommandError;
use crate::terminal::session_identity::{Placement, Workspace};
use crate::terminal::TerminalSpawned;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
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
/// How many runners `sessions()` polls in parallel.
const SESSIONS_POLL_FANOUT: usize = 4;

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
const MAC_SIGNIN_TIMEOUT: Duration = Duration::from_secs(90);
/// The most a prompt may be.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// A bundle bigger than this is not sent (256 MiB, matching `bundle::MAX_BUNDLE_BYTES`).
pub const MAX_BUNDLE_BYTES: u64 = local_bundle::MAX_BUNDLE_BYTES;
/// Chunk size used when streaming a bundle to a remote host (4 MiB per chunk,
/// keeping memory bounded well below `MAX_OUTPUT_BYTES`).
pub const BUNDLE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Default remote directory where consent-bootstrapped Linux helpers are installed.
pub const DEFAULT_BOOTSTRAP_DIR: &str = "~/.waylode/bin";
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

/// What the tab runs and what the ledger records about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSpec {
    /// The laptop repository.
    pub repo_path: String,
    /// `/usr/bin/env`.
    pub program: String,
    pub args: Vec<String>,
    /// `claude` or `codex`.
    pub launcher: String,
    pub mode: Option<String>,
    /// The runner's host alias, recorded in the session ledger.
    pub runner: String,
    /// Where the session runs: the host, as it is pinned now.
    pub placement: Placement,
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

struct Shared {
    deps: Deps,
    control_plane: Arc<super::control_plane::RemoteControlPlane>,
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
    /// Per-machine reconnect supervisor registry tracking connection state,
    /// heartbeat watchdog, anti-fail2ban backoff timers, and remote posture.
    supervisors: Mutex<MachineSupervisorRegistry>,
    /// Per-machine opt-in `SSH_AUTH_SOCK` brokers (default disabled; refused
    /// on untrusted repositories; `ForwardAgent=no` remains the default).
    auth_sock_brokers: Mutex<BTreeMap<String, AuthSockBroker>>,
    /// A test's stand-in for an OS that does not run remote runners, so the
    /// refusal is exercised on the platforms that do. Shared by every clone of
    /// the service, so a command run off the test's thread sees it too.
    #[cfg(test)]
    platform_forced_off: std::sync::atomic::AtomicBool,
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

/// Request parameters for consent-gated static Linux helper bootstrap.
pub struct BootstrapRequest<'a> {
    pub runner_id: &'a str,
    pub tool: BootstrapTool,
    pub version: &'a str,
    pub expected_sha256: &'a str,
    pub binary_path: &'a Path,
    pub install_dir: Option<&'a str>,
    pub trigger: BootstrapTrigger,
}

/// Pre-checked local bundle metadata for streaming chunked upload without
/// buffering the full bundle in RAM.
struct PreparedBundle {
    path: PathBuf,
    #[allow(dead_code)]
    size: u64,
    sha256_hex: String,
}

/// What a start has ready before its first connection.
struct LocalSend {
    /// The bundle of unpublished work, when there is any (streamed from disk).
    bundle: Option<PreparedBundle>,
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
    Unreachable(String),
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

/// Where an agent-socket failover may look: the leased candidates, the live
/// inherited agent, and the directory holding the stable socket link.
#[derive(Debug, Clone, Copy)]
pub struct AuthSockSources<'a> {
    pub candidates: &'a [AuthSockCandidate],
    pub inherited_sock: Option<&'a Path>,
    pub link_dir: &'a Path,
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
            Self::new_with_control_plane(
                Deps {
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
                },
                Arc::clone(super::control_plane::RemoteControlPlane::global()),
            )
        })
    }

    pub fn new(deps: Deps) -> Self {
        Self::new_with_control_plane(
            deps,
            Arc::new(super::control_plane::RemoteControlPlane::new()),
        )
    }

    pub fn new_with_control_plane(
        deps: Deps,
        control_plane: Arc<super::control_plane::RemoteControlPlane>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                deps,
                control_plane,
                lock: Mutex::new(()),
                tick_problem: Mutex::new(None),
                in_flight: Mutex::new(BTreeSet::new()),
                starting: Mutex::new(BTreeSet::new()),
                attempts: Mutex::new(BTreeSet::new()),
                supervisors: Mutex::new(MachineSupervisorRegistry::new()),
                auth_sock_brokers: Mutex::new(BTreeMap::new()),
                #[cfg(test)]
                platform_forced_off: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// Returns the shared [`super::control_plane::RemoteControlPlane`] used by
    /// this runner service for multiplexed daemon RPC dispatch.
    pub fn control_plane(&self) -> &Arc<super::control_plane::RemoteControlPlane> {
        &self.shared.control_plane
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

    fn supervisor_now_ms(&self) -> u64 {
        u64::try_from(self.now_ms()).unwrap_or(0)
    }

    /// Marks `runner_id` as connected in [`MachineSupervisorRegistry`] and
    /// feeds inbound byte count to its silent-line [`HeartbeatWatchdog`].
    fn record_ssh_connected(&self, runner_id: &str, rx_bytes: u64) {
        let now = self.supervisor_now_ms();
        let mut reg = self
            .shared
            .supervisors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sup = reg.ensure_machine(runner_id, RemotePosture::Ungated, now);
        sup.on_connected(now);
        sup.observe_rx_bytes(rx_bytes, now);
    }

    /// Classifies an SSH failure's stderr + exit code and advances
    /// `runner_id`'s [`MachineSupervisor`] state and backoff ladder.
    pub(crate) fn record_ssh_disconnect(
        &self,
        runner_id: &str,
        stderr: &str,
        exit_code: Option<i32>,
    ) -> ReconnectDecision {
        let now = self.supervisor_now_ms();
        let cause = ssh::classify_disconnect_cause(stderr, exit_code);
        let mut reg = self
            .shared
            .supervisors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sup = reg.ensure_machine(runner_id, RemotePosture::Ungated, now);
        sup.on_disconnect(cause, now)
    }

    /// Whether background liveness polling may contact `runner_id` right now.
    ///
    /// Returns `true` for unseen, `Connecting`, or `Connected` machines (also
    /// polling the silent-line watchdog on `Connected` machines), and delegates
    /// to [`MachineSupervisor::retry_due`] when the machine is in backoff
    /// (`Unreachable`, `NeedsLogin`, `NeedsUpdate`).
    fn can_poll_runner(&self, runner_id: &str) -> bool {
        let now = self.supervisor_now_ms();
        let mut reg = self
            .shared
            .supervisors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(sup) = reg.get_mut(runner_id) else {
            return true;
        };
        match sup.state() {
            MachineConnectionState::Connecting => true,
            MachineConnectionState::Connected => {
                let (_, decision) = sup.poll_heartbeat(now);
                match decision {
                    None => true,
                    Some(_) => sup.retry_due(now),
                }
            }
            MachineConnectionState::Unreachable
            | MachineConnectionState::NeedsLogin
            | MachineConnectionState::NeedsUpdate => sup.retry_due(now),
        }
    }

    /// Returns [`MachineStatusSnapshot`] entries for all tracked runners so the
    /// UI can display accurate connection states, backoff timers, and posture badges.
    pub fn machine_snapshots(&self) -> Vec<MachineStatusSnapshot> {
        let now = self.supervisor_now_ms();
        let mut reg = self
            .shared
            .supervisors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Ok(file) = self.load() {
            for runner in &file.runners {
                reg.ensure_machine(&runner.id, RemotePosture::Ungated, now);
            }
        }
        reg.all_snapshots(now)
    }

    /// Returns the [`MachineStatusSnapshot`] for a single runner, if tracked.
    pub fn machine_snapshot(&self, runner_id: &str) -> Option<MachineStatusSnapshot> {
        let now = self.supervisor_now_ms();
        self.shared
            .supervisors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot(runner_id, now)
    }

    /// Resolves opt-in `SSH_AUTH_SOCK` indirection for `runner_id` via
    /// [`AuthSockBroker`].
    ///
    /// Default-OFF (`opt_in == false`) returns [`AuthSockOutcome::Disabled`]
    /// without probing or symlinking, keeping `ForwardAgent=no` as the default.
    /// When `opt_in == true`, repository trust is verified via
    /// `repository_trust::require` and untrusted repositories fail closed.
    pub fn resolve_auth_sock(
        &self,
        runner_id: &str,
        repo_path: &Path,
        opt_in: bool,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        let policy = if opt_in {
            let repo_trusted = crate::repository_trust::require(repo_path).is_ok();
            AuthSockPolicy::opt_in(repo_trusted)
        } else {
            AuthSockPolicy::disabled()
        };
        let mut brokers = self
            .shared
            .auth_sock_brokers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let broker = brokers.entry(runner_id.to_string()).or_default();
        broker.select_and_swap(policy, candidates, inherited_sock, link_dir)
    }

    /// Marks `failed_lease_id` unhealthy for `runner_id` and fails over to the
    /// next healthy agent socket lease (or live inherited agent) among
    /// `sources`, under the same opt-in and repository-trust policy as
    /// [`Self::resolve_auth_sock`].
    pub fn failover_auth_sock(
        &self,
        runner_id: &str,
        repo_path: &Path,
        opt_in: bool,
        failed_lease_id: &str,
        sources: AuthSockSources<'_>,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        let AuthSockSources {
            candidates,
            inherited_sock,
            link_dir,
        } = sources;
        let policy = if opt_in {
            let repo_trusted = crate::repository_trust::require(repo_path).is_ok();
            AuthSockPolicy::opt_in(repo_trusted)
        } else {
            AuthSockPolicy::disabled()
        };
        let mut brokers = self
            .shared
            .auth_sock_brokers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let broker = brokers.entry(runner_id.to_string()).or_default();
        broker.failover(
            failed_lease_id,
            policy,
            candidates,
            inherited_sock,
            link_dir,
        )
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
                let configured_helper = self
                    .cloud_vms_config_dir()
                    .ok()
                    .and_then(|dir| provision::load_cloud_vms_config_in_dir(&dir).ok().flatten())
                    .and_then(|cfg| cfg.helper_path);
                super::cloud::configured(
                    self.deps().state_path.as_deref(),
                    super::cloud::resolve_helper_here(configured_helper.as_deref()),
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

    // ------------------------------------------------------------ ssh helpers

    /// Runs a fixed script on the runner: the script on stdin to `sh -s -- <args>`.
    fn run_script(
        &self,
        env: &SshEnv,
        alias: &str,
        what: &str,
        script: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Run, RunnerRefusal> {
        let mut remote = String::from("sh -s");
        if !args.is_empty() {
            remote.push_str(" --");
            for arg in args {
                remote.push(' ');
                remote.push_str(&sh_quote(arg)?);
            }
        }
        let argv = ssh::batch_argv(env, alias, &remote)?;
        ssh::run(
            env,
            &argv,
            Some(script.as_bytes()),
            timeout,
            ssh::MAX_OUTPUT,
        )?
        .check(what)
    }

    /// Writes a control file (`start.sh` or `prompt.txt`, <= 16 MiB) to
    /// `~/.waylode-runner/sessions/<sid>/<name>` using `remote_ops::plan_chunked_put`
    /// with `0600` temp staging, SHA-256 verification, FIFO/symlink refusal, and
    /// atomic rename.
    fn put_session_file(
        &self,
        env: &SshEnv,
        alias: &str,
        sid: &str,
        name: &str,
        data: &[u8],
    ) -> Result<(), RunnerRefusal> {
        // `sid` and `name` are fixed alphabets here; check rather than trust.
        if !is_session_id(sid) || !matches!(name, "start.sh" | "prompt.txt") {
            return Err(refuse(Code::UnknownSession, "That is not a session file."));
        }
        let remote_path = format!("~/{}/{name}", wire::session_dir(sid));
        let plan =
            remote_ops::plan_chunked_put(&remote_path, data, remote_ops::DEFAULT_PUT_CHUNK_BYTES)?;
        let mut payload = String::new();
        for chunk in &plan.chunks {
            payload.push_str(&chunk.payload_b64);
            payload.push('\n');
        }
        let argv = ssh::batch_argv(env, alias, &plan.remote_receiver_script)?;
        ssh::run(
            env,
            &argv,
            Some(payload.as_bytes()),
            TRANSFER_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("Uploading to the session folder")?;
        Ok(())
    }

    /// Streams a local bundle file up to `MAX_BUNDLE_BYTES` (256 MiB) to
    /// `~/.waylode-runner/sessions/<sid>/lane.bundle` in bounded memory chunks
    /// (`BUNDLE_CHUNK_BYTES`), staging to a `0600` temp file, refusing
    /// FIFOs/symlinks/sockets/devices/directories, verifying exact SHA-256 on
    /// the remote host, and atomically swapping into place.
    fn put_session_bundle_streaming(
        &self,
        env: &SshEnv,
        alias: &str,
        sid: &str,
        bundle: &PreparedBundle,
    ) -> Result<(), RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session file."));
        }
        let dir = wire::session_dir(sid);
        let short_sha = &bundle.sha256_hex[..12.min(bundle.sha256_hex.len())];
        let dir_shell = format!("$HOME/{dir}");
        let target_shell = format!("$HOME/{dir}/lane.bundle");
        let temp_shell = format!("$HOME/{dir}/.lane.bundle.{short_sha}.tmp");

        // Stage 1: pre-open non-regular target guard and 0600 temp file creation.
        let init_cmd = format!(
            "exec sh -c {}",
            sh_quote(&format!(
                "set -eu; umask 077; \
                 if [ -L \"{target_shell}\" ] || test -p \"{target_shell}\" || [ -S \"{target_shell}\" ] || [ -b \"{target_shell}\" ] || [ -c \"{target_shell}\" ] || [ -d \"{target_shell}\" ]; then \
                   echo 'refusing non-regular bundle target' >&2; exit 2; \
                 fi; \
                 mkdir -p \"{dir_shell}\"; chmod 700 \"{dir_shell}\"; \
                 rm -f \"{temp_shell}\"; : > \"{temp_shell}\"; chmod 600 \"{temp_shell}\""
            ))?
        );
        let init_argv = ssh::batch_argv(env, alias, &init_cmd)?;
        ssh::run(env, &init_argv, None, TRANSFER_TIMEOUT, ssh::MAX_OUTPUT)?
            .check("Staging the bundle on the runner")?;

        // Stage 2: stream local file in bounded chunks without buffering the full bundle.
        let mut file = open_regular_file_checked(&bundle.path)?;
        let mut buf = vec![0u8; BUNDLE_CHUNK_BYTES];
        let mut hasher = Sha256::new();
        let append_cmd = format!(
            "exec sh -c {}",
            sh_quote(&format!(
                "set -eu; umask 077; \
                 if [ -L \"{temp_shell}\" ] || test -p \"{temp_shell}\" || [ ! -f \"{temp_shell}\" ]; then \
                   echo 'refusing unsafe bundle temp file' >&2; exit 2; \
                 fi; \
                 cat >> \"{temp_shell}\""
            ))?
        );
        let cleanup_temp = || {
            if let Ok(rm_cmd) = sh_quote(&format!("rm -f \"{temp_shell}\"")) {
                let cmd = format!("exec sh -c {rm_cmd}");
                if let Ok(argv) = ssh::batch_argv(env, alias, &cmd) {
                    let _ = ssh::run(env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT);
                }
            }
        };

        loop {
            let mut filled = 0usize;
            while filled < buf.len() {
                match file.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        cleanup_temp();
                        return Err(refuse(
                            Code::SnapshotRefused,
                            "Could not read the bundle while streaming.",
                        ));
                    }
                }
            }
            if filled == 0 {
                break;
            }
            hasher.update(&buf[..filled]);
            let append_argv = ssh::batch_argv(env, alias, &append_cmd)?;
            if let Err(err) = ssh::run(
                env,
                &append_argv,
                Some(&buf[..filled]),
                TRANSFER_TIMEOUT,
                ssh::MAX_OUTPUT,
            )
            .and_then(|run| run.check("Streaming bundle chunk to the runner"))
            {
                cleanup_temp();
                return Err(err);
            }
        }

        let streamed_sha = hex_encode(&hasher.finalize());
        if streamed_sha != bundle.sha256_hex {
            cleanup_temp();
            return Err(refuse(
                Code::SnapshotRefused,
                "The local bundle changed while streaming; upload aborted.",
            ));
        }

        // Stage 3: verify exact SHA-256 on the remote host before atomic swap.
        let expected_sha = &bundle.sha256_hex;
        let finalize_cmd = format!(
            "exec sh -c {}",
            sh_quote(&format!(
                "set -eu; umask 077; \
                 if command -v sha256sum >/dev/null 2>&1; then \
                   got=$(sha256sum \"{temp_shell}\" | awk '{{print $1}}'); \
                 elif command -v shasum >/dev/null 2>&1; then \
                   got=$(shasum -a 256 \"{temp_shell}\" | awk '{{print $1}}'); \
                 else \
                   rm -f \"{temp_shell}\"; echo 'no sha256 tool on remote' >&2; exit 3; \
                 fi; \
                 if [ \"$got\" != '{expected_sha}' ]; then \
                   rm -f \"{temp_shell}\"; echo 'bundle sha256 mismatch' >&2; exit 4; \
                 fi; \
                 if [ -L \"{target_shell}\" ] || test -p \"{target_shell}\" || [ -S \"{target_shell}\" ] || [ -b \"{target_shell}\" ] || [ -c \"{target_shell}\" ] || [ -d \"{target_shell}\" ]; then \
                   rm -f \"{temp_shell}\"; echo 'refusing non-regular bundle target' >&2; exit 2; \
                 fi; \
                 chmod 600 \"{temp_shell}\"; \
                 mv -f \"{temp_shell}\" \"{target_shell}\""
            ))?
        );
        let finalize_argv = ssh::batch_argv(env, alias, &finalize_cmd)?;
        ssh::run(env, &finalize_argv, None, TRANSFER_TIMEOUT, ssh::MAX_OUTPUT)?
            .check("Verifying uploaded bundle SHA-256 on the runner")?;
        Ok(())
    }

    /// The tmux session names (`gp-<sid>` without the prefix) the runner holds.
    ///
    /// Uses `ControlMaster=no` + `BatchMode=yes` so stale control sockets cannot
    /// hang background polls, and feeds SSH outcomes into [`MachineSupervisorRegistry`].
    fn list_tmux(
        &self,
        runner_id: &str,
        env: &SshEnv,
        alias: &str,
        tools: &Tools,
    ) -> Result<BTreeSet<String>, RunnerRefusal> {
        let remote = format!(
            "{} -L {} list-sessions",
            sh_quote(&tools.tmux)?,
            wire::TMUX_SOCKET
        );
        let argv = ssh::batch_argv_no_master(env, alias, &remote)?;
        let run = match ssh::run(env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT) {
            Ok(run) => run,
            Err(err) => {
                self.record_ssh_disconnect(runner_id, &err.message, None);
                return Err(err);
            }
        };
        match run.status {
            0 => {
                self.record_ssh_connected(runner_id, run.stdout.len() as u64);
                Ok(String::from_utf8_lossy(&run.stdout)
                    .lines()
                    .filter_map(|line| line.split(':').next())
                    .filter_map(wire::sid_of_tmux_session)
                    .filter(|sid| is_session_id(sid))
                    .map(str::to_string)
                    .collect())
            }
            1 if no_tmux_server(&run.stderr) => {
                self.record_ssh_connected(runner_id, run.stderr.len() as u64);
                Ok(BTreeSet::new())
            }
            255 => {
                self.record_ssh_disconnect(runner_id, &run.stderr, Some(255));
                Err(run.check("Listing tmux sessions").err().unwrap_or_else(|| {
                    refuse(Code::RunnerUnreachable, "Listing tmux sessions failed.")
                }))
            }
            _ => Err(run
                .check("Listing tmux sessions")
                .err()
                .unwrap_or_else(|| refuse(Code::RemoteFailed, "Listing tmux sessions failed."))),
        }
    }

    fn stop_one(
        &self,
        env: &SshEnv,
        alias: &str,
        tools: &Tools,
        sid: &str,
    ) -> Result<StopFound, RunnerRefusal> {
        let remote = format!(
            "{} -L {} kill-session -t {}",
            sh_quote(&tools.tmux)?,
            wire::TMUX_SOCKET,
            sh_quote(&wire::tmux_session(sid))?
        );
        let argv = ssh::batch_argv(env, alias, &remote)?;
        let run = match ssh::run(env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT) {
            Ok(run) => run,
            // ssh could not run or timed out: the runner was not reached.
            Err(error) => return Ok(StopFound::Unreachable(error.message)),
        };
        match run.status {
            0 => Ok(StopFound::Stopped),
            255 => Ok(StopFound::Unreachable(
                ssh::classify_failure(&run.stderr).message,
            )),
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

    /// Discovers selectable SSH config hosts (following OpenSSH `Include`
    /// directives) and read-only Tailscale peers, annotated with whether each
    /// host is already registered as a runner.
    pub fn discover_hosts(&self) -> Result<DiscoveredHosts, RunnerError> {
        let tailscale = super::transport::tailscale::read_status();
        self.discover_hosts_with_tailscale(tailscale)
    }

    /// Injectable variant of [`Self::discover_hosts`] for deterministic tests.
    pub fn discover_hosts_with_tailscale(
        &self,
        tailscale: super::transport::tailscale::TailscaleStatus,
    ) -> Result<DiscoveredHosts, RunnerError> {
        self.gate_features(false)?;
        let file = self.load()?;

        let home_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let parsed_ssh = match self.deps().ssh.config_file.as_deref() {
            Some(path) => {
                super::transport::config_parse::parse_config_file(path, home_dir.as_deref())
            }
            None => match home_dir.as_deref() {
                Some(home) => super::transport::config_parse::parse_config_file(
                    &home.join(".ssh").join("config"),
                    Some(home),
                ),
                None => super::transport::config_parse::ParsedSshConfig::default(),
            },
        };

        let target_host = |target: &str| -> String {
            let after_at = target.rsplit_once('@').map_or(target, |(_, rest)| rest);
            if let Some(bracketed) = after_at.strip_prefix('[') {
                bracketed
                    .split_once(']')
                    .map_or(after_at, |(h, _)| h)
                    .to_ascii_lowercase()
            } else {
                after_at
                    .split_once(':')
                    .map_or(after_at, |(h, _)| h)
                    .to_ascii_lowercase()
            }
        };

        let find_registered = |candidates: &[&str]| -> Option<&Runner> {
            file.runners.iter().find(|r| {
                let r_target_host = target_host(&r.target);
                candidates.iter().any(|c| {
                    !c.is_empty()
                        && (r.alias.eq_ignore_ascii_case(c)
                            || r_target_host.eq_ignore_ascii_case(c))
                })
            })
        };

        let ssh_hosts = parsed_ssh
            .entries
            .into_iter()
            .map(|entry| {
                let mut candidates: Vec<&str> = vec![entry.alias.as_str()];
                if let Some(hn) = entry.hostname.as_deref() {
                    candidates.push(hn);
                }
                let matched = find_registered(&candidates);
                DiscoveredSshHost {
                    alias: entry.alias,
                    hostname: entry.hostname,
                    user: entry.user,
                    port: entry.port,
                    proxy_jump: entry.proxy_jump,
                    registered: matched.is_some(),
                    registered_runner_id: matched.map(|r| r.id.clone()),
                    registered_runner_label: matched.map(|r| r.label.clone()),
                }
            })
            .collect();

        let tailscale_peers = tailscale
            .peers
            .into_iter()
            .map(|peer| {
                let mut candidates: Vec<&str> = vec![peer.alias.as_str(), peer.hostname.as_str()];
                if let Some(dns) = peer.dns_name.as_deref() {
                    candidates.push(dns);
                }
                for ip in &peer.tailscale_ips {
                    candidates.push(ip.as_str());
                }
                let matched = find_registered(&candidates);
                DiscoveredTailscalePeer {
                    alias: peer.alias,
                    hostname: peer.hostname,
                    dns_name: peer.dns_name,
                    tailscale_ips: peer.tailscale_ips,
                    os: peer.os,
                    online: peer.online,
                    registered: matched.is_some(),
                    registered_runner_id: matched.map(|r| r.id.clone()),
                    registered_runner_label: matched.map(|r| r.label.clone()),
                }
            })
            .collect();

        Ok(DiscoveredHosts {
            ssh_hosts,
            ssh_truncated: parsed_ssh.truncated,
            tailscale_available: tailscale.available,
            tailscale_note: tailscale.note,
            tailscale_peers,
        })
    }

    /// Rebuilds an ephemeral [`super::transport::MachineIdentityIndex`] from
    /// existing runners' pinned `known_hosts` files and reconciles `fingerprints`
    /// for `alias`.
    ///
    /// - Refuses any alias presenting a different fingerprint than its recorded
    ///   entry with [`Code::HostKeyChanged`].
    /// - Refuses any duplicate fingerprint matching an already-registered runner
    ///   with [`Code::AlreadyAdded`], citing the existing runner's label and alias.
    fn reconcile_fingerprints(
        runners: &[Runner],
        alias: &str,
        target: Option<&str>,
        fingerprints: &[String],
    ) -> Result<(), RunnerRefusal> {
        let mut index = super::transport::MachineIdentityIndex::new();
        let mut meta_by_alias: BTreeMap<String, (String, String)> = BTreeMap::new();

        for runner in runners {
            meta_by_alias.insert(
                runner.alias.clone(),
                (runner.label.clone(), runner.alias.clone()),
            );
            let Some(path) = runner.ssh.known_hosts_file.as_deref() else {
                continue;
            };
            match super::hostkey::pinned_fingerprints(Path::new(path)) {
                Ok(fps) => {
                    for fp in fps {
                        let _ = index.register_or_merge(&fp, &runner.alias, Some(&runner.target));
                    }
                }
                Err(error) => {
                    log::warn!(
                        target: "runner",
                        "skipping unreadable pinned known_hosts for '{}': {}",
                        runner.alias,
                        error.message
                    );
                }
            }
        }

        for fp in fingerprints {
            match index.register_or_merge(fp, alias, target)? {
                super::transport::MachineMergeOutcome::Registered { .. } => {}
                super::transport::MachineMergeOutcome::Deduplicated {
                    existing_primary, ..
                } => {
                    let (existing_label, existing_alias) = meta_by_alias
                        .get(&existing_primary)
                        .cloned()
                        .unwrap_or_else(|| (existing_primary.clone(), existing_primary.clone()));
                    return Err(refuse(
                        Code::AlreadyAdded,
                        format!(
                            "This machine is already registered as runner '{}' ({}) with the same SSH host key.",
                            plain(&existing_label, 80),
                            plain(&existing_alias, 64),
                        ),
                    ));
                }
            }
        }
        Ok(())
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
            last_probe: runner.last_probe.clone(),
            last_used_at: runner.last_used_at.map(iso),
            sessions: runner
                .sessions
                .iter()
                .filter(|s| s.state != SessionState::Ended)
                .count(),
        }
    }

    fn session_view(runner: &Runner, session: &Session, liveness: &str) -> RunnerSession {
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

    /// Writes `line` (one `known_hosts` line from [`super::hostkey`]: a pinned
    /// key or a host CA) to this runner's own file, mode 0600.
    fn write_pinned_known_hosts(
        &self,
        runner_id: &str,
        line: &str,
    ) -> Result<PathBuf, RunnerRefusal> {
        let base_dir = self
            .deps()
            .state_path
            .as_deref()
            .and_then(Path::parent)
            .ok_or_else(|| {
                refuse(
                    Code::InvalidConfig,
                    "The Waylode configuration folder could not be resolved to store a pinned host key.",
                )
            })?;
        let kh_dir = base_dir.join("runner-known-hosts");
        std::fs::create_dir_all(&kh_dir).map_err(|_| {
            refuse(
                Code::InvalidConfig,
                "Could not create runner-known-hosts folder.",
            )
        })?;
        let path = kh_dir.join(format!("{runner_id}.known_hosts"));
        let path_str = path.to_str().ok_or_else(|| {
            refuse(
                Code::InvalidConfig,
                "Pinned known_hosts path is not valid UTF-8.",
            )
        })?;
        if !ssh::is_recorded_path(path_str) {
            return Err(refuse(
                Code::InvalidConfig,
                "Pinned known_hosts path contains characters Waylode will not pass to ssh.",
            ));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&path).map_err(|_| {
            refuse(
                Code::InvalidConfig,
                "Could not write the pinned known_hosts file.",
            )
        })?;
        handle
            .write_all(line.as_bytes())
            .and_then(|()| handle.sync_all())
            .map_err(|_| {
                let _ = std::fs::remove_file(&path);
                refuse(
                    Code::InvalidConfig,
                    "Could not write the pinned known_hosts file.",
                )
            })?;
        Ok(path)
    }

    fn remove_owned_known_hosts(&self, path_str: &str) {
        let Some(base_dir) = self.deps().state_path.as_deref().and_then(Path::parent) else {
            return;
        };
        let owned_dir = base_dir.join("runner-known-hosts");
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
        let base_dir = self
            .deps()
            .state_path
            .as_deref()
            .and_then(Path::parent)
            .ok_or_else(|| {
                refuse(
                    Code::InvalidConfig,
                    "The Waylode configuration folder could not be resolved to store ssh_config.",
                )
            })?;
        let cfg_dir = base_dir.join("runner-ssh-configs");
        std::fs::create_dir_all(&cfg_dir).map_err(|_| {
            refuse(
                Code::InvalidConfig,
                "Could not create runner-ssh-configs folder.",
            )
        })?;
        let path = cfg_dir.join(format!("{runner_id}.ssh_config"));
        let path_str = path.to_str().ok_or_else(|| {
            refuse(
                Code::InvalidConfig,
                "Provisioned ssh_config path is not valid UTF-8.",
            )
        })?;
        if !ssh::is_recorded_path(path_str) {
            return Err(refuse(
                Code::InvalidConfig,
                "Provisioned ssh_config path contains characters Waylode will not pass to ssh.",
            ));
        }
        let body = format!(
            "Host {alias}\n  HostName {host}\n  User {user}\n  IdentityFile {identity}\n  IdentitiesOnly yes\n",
            alias = reg.alias,
            host = reg.host,
            user = reg.user,
            identity = reg.identity_file,
        );
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&path).map_err(|_| {
            refuse(
                Code::InvalidConfig,
                "Could not write the provisioned ssh_config file.",
            )
        })?;
        handle
            .write_all(body.as_bytes())
            .and_then(|()| handle.sync_all())
            .map_err(|_| {
                let _ = std::fs::remove_file(&path);
                refuse(
                    Code::InvalidConfig,
                    "Could not write the provisioned ssh_config file.",
                )
            })?;
        Ok(path)
    }

    fn remove_owned_ssh_config(&self, path_str: &str) {
        let Some(base_dir) = self.deps().state_path.as_deref().and_then(Path::parent) else {
            return;
        };
        let owned_dir = base_dir.join("runner-ssh-configs");
        let path = Path::new(path_str);
        if path.parent() == Some(owned_dir.as_path()) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn format_hourly_usd(cents: u64) -> String {
        format!("${:.2}/hr", (cents as f64) / 100.0)
    }

    fn budget_view(&self, file: &RunnersFile) -> ProvisionBudgetView {
        let cap = file.provision_budget.as_ref();
        let monthly_cap_cents = cap.map_or(0, |c| c.monthly_cap_cents);
        let current_spend_cents = cap.map_or(0, |c| c.current_spend_cents);
        let remaining_cents = monthly_cap_cents.saturating_sub(current_spend_cents);
        let cap_set = monthly_cap_cents > 0;
        let preflight =
            super::cloud::evaluate_preflight(self.cloud_vms_config_dir().ok().as_deref(), cap_set);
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
            vms,
            preflight,
        }
    }

    /// Reads the Cloud VM monthly budget status and provisioned VM list.
    pub fn provision_budget_status(&self) -> Result<ProvisionBudgetView, RunnerError> {
        self.gate_cloud_vms()?;
        let file = self.load()?;
        Ok(self.budget_view(&file))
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
        self.update(|file| {
            let current_spend_cents = file
                .provision_budget
                .as_ref()
                .map_or(0, |b| b.current_spend_cents);
            file.provision_budget = Some(provision::BudgetCapConfig {
                monthly_cap_cents: cap,
                current_spend_cents,
                hard_stop: Some(true),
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
        let view = self.update(|file| {
            let current_spend_cents = file
                .provision_budget
                .as_ref()
                .map_or(0, |b| b.current_spend_cents);
            file.provision_budget = Some(provision::BudgetCapConfig {
                monthly_cap_cents,
                current_spend_cents,
                hard_stop: Some(true),
            });
            Ok(self.budget_view(file))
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
        req: provision::ProvisionRequest,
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
        let (key_type, key_b64) = match outcome.registration.validate().and_then(|()| {
            provision::validate_host_public_key(&outcome.registration.host_public_key)
        }) {
            Ok(key) => key,
            Err(msg) => return Err(abandon(refuse(Code::HostKeyUnknown, msg))),
        };

        let id = match random_hex(6) {
            Ok(hex) => format!("r-{hex}"),
            Err(err) => return Err(abandon(err)),
        };
        let known_hosts_path = match self.write_pinned_known_hosts(
            &id,
            &super::hostkey::host_key_line(&outcome.registration.host, "22", &key_type, &key_b64),
        ) {
            Ok(path) => path,
            Err(err) => return Err(abandon(err)),
        };
        let ssh_config_path = match self.write_provisioned_ssh_config(&id, &outcome.registration) {
            Ok(p) => p,
            Err(err) => {
                let _ = std::fs::remove_file(&known_hosts_path);
                return Err(abandon(err));
            }
        };

        let now = self.now_ms();
        let runner = Runner {
            id: id.clone(),
            alias: outcome.registration.alias.clone(),
            label: req.label.trim().to_string(),
            added_at: now,
            origin: Origin::Provisioned,
            ssh: SshRef {
                config: None,
                config_file: ssh_config_path.to_str().map(str::to_string),
                known_hosts_file: known_hosts_path.to_str().map(str::to_string),
            },
            target: format!(
                "{}@{}:22",
                outcome.registration.user, outcome.registration.host
            ),
            provisioner: Some(ProvisionerRecord {
                kind: provisioner.kind().to_string(),
                resource_id: outcome.resource_id,
                created_at: now,
                idle_destroy_after_s: req.idle_destroy_after_s,
                hourly_cost_cents: Some(outcome.hourly_cost_cents),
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
            if let Err(msg) = provision::validate_budget_before_provision(
                file.provision_budget.as_ref(),
                outcome.hourly_cost_cents,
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
                budget.current_spend_cents = budget
                    .current_spend_cents
                    .saturating_add(outcome.hourly_cost_cents);
            }
            file.runners.push(runner);
            Ok(())
        }) {
            let _ = std::fs::remove_file(&known_hosts_path);
            let _ = std::fs::remove_file(&ssh_config_path);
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

        let (known_hosts_to_clean, ssh_config_to_clean) = self.update(|file| {
            let Some(pos) = file.runners.iter().position(|r| r.id == runner_id) else {
                return Err(refuse(Code::UnknownRunner, "No runner has that id."));
            };
            let removed = file.runners.remove(pos);
            Ok((removed.ssh.known_hosts_file, removed.ssh.config_file))
        })?;
        self.forget_approvals(runner_id);
        if let Some(path) = known_hosts_to_clean {
            self.remove_owned_known_hosts(&path);
        }
        if let Some(path) = ssh_config_to_clean {
            self.remove_owned_ssh_config(&path);
        }

        Ok(TeardownOutcome {
            runner_id: runner.id,
            resource_id: record.resource_id,
            result: result.to_string(),
            detail: format!("Cloud VM {} is {result}.", plain(&runner.label, 80)),
        })
    }

    /// Local, read-only preflight of an `~/.ssh/config` host alias.
    ///
    /// Runs `ssh -G` to resolve `host` and `port`, checks `ProxyJump` /
    /// `ProxyCommand` via [`super::hostkey::scan_refusal`], and checks local
    /// `known_hosts` via `ssh-keygen -F`. Never initiates a network connection,
    /// runs `ssh-keyscan`, or writes to `known_hosts`. Results are advisory
    /// only; [`Self::add_with_pins`] remains the authoritative check.
    pub fn preflight_alias(&self, alias: &str) -> Result<RunnerAliasPreflight, RunnerError> {
        self.gate(false)?;
        ssh::validate_alias(alias)?;
        let env = self.deps().ssh.clone();
        let config = ssh::run(
            &env,
            &ssh::config_argv(&env, alias)?,
            None,
            CONFIG_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("Reading the ssh configuration")?;
        let (_target, host, port) = resolved_target_parts(&config.stdout)?;
        let scan_blocked_reason = super::hostkey::scan_refusal(&config.stdout);
        let known_hosts_present =
            super::hostkey::known_hosts_has_entry(&env, &config.stdout, &host, &port);
        Ok(RunnerAliasPreflight {
            host,
            port,
            known_hosts_present,
            scan_blocked_reason,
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
        let label = match label.map(str::trim).filter(|l| !l.is_empty()) {
            Some(label) if label.len() <= 80 && !label.chars().any(char::is_control) => {
                label.to_string()
            }
            Some(_) => {
                return Err(refuse(
                    Code::RunnerNotReady,
                    "That label is too long or has control characters.",
                )
                .into())
            }
            None => alias.to_string(),
        };
        let pinned_key = match host_public_key {
            Some(raw) => Some(super::hostkey::parse_pasted_key(raw)?),
            None => None,
        };
        {
            let file = self.load()?;
            if let Some(existing) = file.runners.iter().find(|r| r.alias == alias) {
                if let Some(key) = &pinned_key {
                    Self::reconcile_fingerprints(
                        &file.runners,
                        alias,
                        None,
                        std::slice::from_ref(&key.fingerprint),
                    )?;
                }
                return Err(refuse(
                    Code::AlreadyAdded,
                    format!(
                        "A runner with host alias '{}' is already registered as '{}'.",
                        plain(&existing.alias, 64),
                        plain(&existing.label, 80),
                    ),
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
        let config = ssh::run(
            &env,
            &ssh::config_argv(&env, alias)?,
            None,
            CONFIG_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("Reading the ssh configuration")?;
        let (target, host, port) = resolved_target_parts(&config.stdout)?;

        let host_ca = match host_ca_line {
            Some(line) => {
                let names = [
                    super::hostkey::host_entry(&host, &port),
                    host.clone(),
                    alias.to_string(),
                ];
                Some(super::hostkey::parse_host_ca(line, &names)?)
            }
            None => None,
        };
        // What the person supplied is confirmed with its fingerprint before any
        // connection is made with it.
        if let Some(key) = &pinned_key {
            let message = super::hostkey::supplied_key_message(alias, &host, &port, key);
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
            (Some(key), _) => Some(super::hostkey::host_key_line(
                &host,
                &port,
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
                &recorded,
                &*self.deps().confirm,
            )?;
            let path = self.write_pinned_known_hosts(
                &id,
                &super::hostkey::host_key_line(&host, &port, &key.key_type, &key.key_b64),
            )?;
            env.known_hosts_file = Some(path.clone());
            pinned_path = Some(path);
            attempt = self.probe_via(&env, alias);
        }

        let evaluated = match attempt {
            Ok(eval) => eval,
            Err(err) => {
                cleanup_pinned(&pinned_path);
                return Err(err.into());
            }
        };

        // When the host was already in the user's known_hosts, ssh succeeded
        // without an explicit pin or scan. Copy the matched key lines into
        // Waylode's own pinned file so approvals and future calls stay bound
        // to that host key set (fail closed if no key can be matched).
        if pinned_path.is_none() {
            let lines =
                super::hostkey::lookup_user_known_hosts(&env, &config.stdout, &host, &port)?;
            let path = self.write_pinned_known_hosts(&id, &lines)?;
            env.known_hosts_file = Some(path.clone());
            pinned_path = Some(path);
        }

        // Reconcile the verified host-key fingerprint against an ephemeral
        // MachineIdentityIndex built from existing runners' pinned known_hosts
        // files before confirming or persisting.
        let verified_fps: Vec<String> = if host_ca.is_none() {
            match &pinned_path {
                Some(path) => match super::hostkey::pinned_fingerprints(path) {
                    Ok(fps) => fps,
                    Err(err) => {
                        cleanup_pinned(&pinned_path);
                        return Err(err.into());
                    }
                },
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if !verified_fps.is_empty() {
            let current_file = match self.load() {
                Ok(file) => file,
                Err(err) => {
                    cleanup_pinned(&pinned_path);
                    return Err(err.into());
                }
            };
            if let Err(err) = Self::reconcile_fingerprints(
                &current_file.runners,
                alias,
                Some(&target),
                &verified_fps,
            ) {
                cleanup_pinned(&pinned_path);
                return Err(err.into());
            }
        }

        let verdict = if evaluated.probe.ready {
            "The runner passed every required check.".to_string()
        } else {
            let problems: Vec<String> = evaluated
                .probe
                .checks
                .iter()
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
            "Add '{label}' ({alias}) as a runner?\n\nSSH resolves it to {target}.\n\n{verdict}\n\n\
             Sessions on a runner run UNGATED: Waylode's command gate, collision guard and \
             notifications do not run on {label}. Only the agent's own permission mode applies. \
             Starting a session copies this repository's unpublished work (checked for secrets \
             first) to {label}.",
            label = plain(&label, 80),
            alias = plain(alias, 64),
            target = target,
        );
        if !(self.deps().confirm)("Add a remote runner?", &message) {
            cleanup_pinned(&pinned_path);
            return Err(
                refuse(Code::Declined, "You declined, so the runner was not added.").into(),
            );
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
            ssh: ssh_ref,
            target,
            provisioner: None,
            last_probe: Some(evaluated.probe),
            tools: evaluated.tools,
            last_used_at: None,
            sessions: Vec::new(),
            unsupported: Vec::new(),
        };
        let view = Self::view(&runner);
        if let Err(err) = self.update(|file| {
            if let Some(existing) = file.runners.iter().find(|r| r.alias == runner.alias) {
                if !verified_fps.is_empty() {
                    Self::reconcile_fingerprints(
                        &file.runners,
                        &runner.alias,
                        Some(&runner.target),
                        &verified_fps,
                    )?;
                }
                return Err(refuse(
                    Code::AlreadyAdded,
                    format!(
                        "A runner with host alias '{}' is already registered as '{}'.",
                        plain(&existing.alias, 64),
                        plain(&existing.label, 80),
                    ),
                ));
            }
            if !verified_fps.is_empty() {
                Self::reconcile_fingerprints(
                    &file.runners,
                    &runner.alias,
                    Some(&runner.target),
                    &verified_fps,
                )?;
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

    /// Consent-gated static Linux helper bootstrap (`waylode-ptyd` or `devmap`)
    /// built on `remote_ops::build_bootstrap_plan`. Always refuses
    /// `BootstrapTrigger::BackgroundReconnect` and any unconsented call with
    /// `Code::Declined` while keeping the runner's `tmux` fallback intact.
    pub fn bootstrap_helper(
        &self,
        req: BootstrapRequest<'_>,
    ) -> Result<BootstrapOutcome, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, req.runner_id)?.clone();
        let tools = runner.tools.clone().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "No tool paths are recorded for this runner; probe it again.",
            )
        })?;
        let probe = runner.last_probe.as_ref().ok_or_else(|| {
            refuse(
                Code::RunnerNotReady,
                "Probe this runner before bootstrapping remote helpers.",
            )
        })?;
        if probe.os.as_deref() != Some("Linux") {
            return Err(refuse(
                Code::InvalidConfig,
                "Static helper bootstrap is only supported on Linux runners; keeping tmux fallback.",
            )
            .into());
        }
        let arch = match probe.arch.as_deref() {
            Some("x86_64" | "amd64") => LinuxArch::X86_64,
            Some("aarch64" | "arm64") => LinuxArch::Aarch64,
            _ => {
                return Err(refuse(
                    Code::InvalidConfig,
                    "Unsupported Linux architecture for static helper bootstrap; keeping tmux fallback.",
                )
                .into())
            }
        };
        let install_dir = req.install_dir.unwrap_or(DEFAULT_BOOTSTRAP_DIR);

        // Background reconnect is always refused without showing any prompt or
        // touching the network.
        if req.trigger == BootstrapTrigger::BackgroundReconnect {
            let plan_req = BootstrapPlanRequest {
                tool: req.tool,
                arch,
                version: req.version.to_string(),
                expected_sha256: req.expected_sha256.to_string(),
                install_dir: install_dir.to_string(),
                trigger: BootstrapTrigger::BackgroundReconnect,
                user_consented: false,
                tmux_fallback_path: tools.tmux.clone(),
            };
            remote_ops::build_bootstrap_plan(&plan_req)?;
            unreachable!("BackgroundReconnect is always refused by build_bootstrap_plan");
        }

        let expected_sha = remote_ops::normalize_sha256_hex(req.expected_sha256)?;
        let (_size, actual_sha) = stream_file_sha256(
            req.binary_path,
            crate::engine::process::MAX_OUTPUT_BYTES as u64,
        )?;
        if actual_sha != expected_sha {
            return Err(refuse(
                Code::RemoteFailed,
                format!(
                    "Local helper binary SHA-256 mismatch before upload: expected {expected_sha}, got {actual_sha}."
                ),
            )
            .into());
        }

        let tool_name = req.tool.binary_name();
        let target_triple = arch.target_triple();
        let title = format!("Install {tool_name} on {}", plain(&runner.label, 80));
        let message = format!(
            "Install static Linux binary {tool_name} ({version}, {target_triple}) to {install_dir} \
             on {} ({})?\n\nSHA-256: {expected_sha}\n\nDeclining keeps tmux fallback intact.",
            plain(&runner.label, 80),
            plain(&runner.target, 80),
            version = plain(req.version, 64),
        );
        let consented = (self.deps().confirm)(&title, &message);

        let plan = remote_ops::build_bootstrap_plan(&BootstrapPlanRequest {
            tool: req.tool,
            arch,
            version: req.version.to_string(),
            expected_sha256: expected_sha,
            install_dir: install_dir.to_string(),
            trigger: req.trigger,
            user_consented: consented,
            tmux_fallback_path: tools.tmux.clone(),
        })?;

        let mut binary_bytes = Vec::new();
        let file = open_regular_file_checked(req.binary_path)?;
        file.take((crate::engine::process::MAX_OUTPUT_BYTES as u64) + 1)
            .read_to_end(&mut binary_bytes)
            .map_err(|_| refuse(Code::RemoteFailed, "Failed to read local helper binary."))?;
        if binary_bytes.len() > crate::engine::process::MAX_OUTPUT_BYTES {
            return Err(refuse(
                Code::SnapshotRefused,
                "Helper binary exceeds maximum upload size.",
            )
            .into());
        }
        remote_ops::verify_sha256_bytes(&binary_bytes, &plan.expected_sha256)?;

        let env = self.env_for(&runner);
        let argv = ssh::batch_argv(&env, &runner.alias, &plan.install_script)?;
        ssh::run(
            &env,
            &argv,
            Some(&binary_bytes),
            TRANSFER_TIMEOUT,
            ssh::MAX_OUTPUT,
        )?
        .check("Bootstrapping remote helper")?;

        let runner_id = runner.id.clone();
        let installed_path = plan.remote_binary_path.clone();
        let installed_tool = plan.tool;
        self.update(|file| {
            if let Some(r) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                if let Some(tools) = r.tools.as_mut() {
                    match installed_tool {
                        BootstrapTool::WaylodePtyd => {
                            tools.waylode_ptyd = Some(installed_path.clone());
                        }
                        BootstrapTool::Devmap => {
                            tools.devmap = Some(installed_path.clone());
                        }
                    }
                }
            }
            Ok(())
        })?;

        Ok(BootstrapOutcome {
            tool: plan.tool,
            target_triple: plan.target_triple,
            remote_binary_path: plan.remote_binary_path,
            expected_sha256: plan.expected_sha256,
            fallback: plan.fallback,
        })
    }

    /// Probes a registered runner again and stores what it found.
    pub fn probe(&self, runner_id: &str) -> Result<RunnerProbe, RunnerError> {
        self.gate(false)?;
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        let evaluated = self.probe_via(&self.env_for(&runner), &runner.alias)?;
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
    /// about each open session ([`record_miss`], [`record_seen`]). The listing
    /// when the runner was asked; `None` when it could not be. A runner with no
    /// open session is not asked and lists nothing.
    fn refresh_liveness(&self, runner_id: &str) -> Result<Option<BTreeSet<String>>, RunnerRefusal> {
        let file = self.load()?;
        let runner = Self::runner_in(&file, runner_id)?.clone();
        let Some(tools) = runner.tools.clone() else {
            return Ok(None);
        };
        // An ended session is asked about again only when it was ended by
        // misses (its count says so): a check that wrongly said "gone" is undone
        // when tmux lists it, and one that was stopped is never asked.
        let open = runner
            .sessions
            .iter()
            .any(|s| s.state != SessionState::Ended || ended_by_misses(s));
        if !open {
            return Ok(Some(BTreeSet::new()));
        }
        let live = if let Some(client) = self
            .shared
            .control_plane
            .client_supporting(&runner.id, "runner.tmux_liveness")
            .or_else(|| {
                self.shared
                    .control_plane
                    .client_supporting(&runner.alias, "runner.tmux_liveness")
            }) {
            match client.runner_tmux_liveness(Some(&tools.tmux), Some(wire::TMUX_SOCKET)) {
                Ok(reply) => reply.live_sessions.into_iter().collect(),
                Err(_) if self.ssh_usable() => {
                    match self.list_tmux(&runner.id, &self.env_for(&runner), &runner.alias, &tools)
                    {
                        Ok(live) => live,
                        Err(_) => return Ok(None),
                    }
                }
                Err(_) => return Ok(None),
            }
        } else if self.ssh_usable() {
            match self.list_tmux(&runner.id, &self.env_for(&runner), &runner.alias, &tools) {
                Ok(live) => live,
                Err(_) => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        let now = self.now_ms();
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                for session in &mut runner.sessions {
                    let being_started = holds(&self.shared.starting, &session.id);
                    if live.contains(&session.id) {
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
        Ok(Some(live))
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
            && self.refresh_liveness(runner_id)?.is_some();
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
        Ok(tools.clone())
    }

    /// The command of a terminal tab for the session. The first tab (`start`)
    /// creates the tmux session and runs `start.sh` in it; every later one
    /// (`reconnect`) only attaches, so it can never run the agent again.
    fn tab_for(
        &self,
        runner: &Runner,
        tools: &Tools,
        session: &Session,
        tab: TabKind,
        current: Option<&approval::Current>,
    ) -> Result<TabSpec, RunnerRefusal> {
        let env = self.env_for(runner);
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
        args.push(env.ssh.to_string_lossy().into_owned());
        args.extend(ssh::tab_argv(&env, &runner.alias, &remote)?);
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
        Ok(TabSpec {
            repo_path: session.repo_path.clone(),
            program: "/usr/bin/env".into(),
            args,
            launcher: session.launcher.clone(),
            mode: session.mode.clone(),
            runner: runner.alias.clone(),
            placement,
        })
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
        let env = self.env_for(runner);
        let config = ssh::run(
            &env,
            &ssh::config_argv(&env, &runner.alias)?,
            None,
            timeout,
            ssh::MAX_OUTPUT,
        )?
        .check("Reading the ssh configuration")?;
        let resolved_target_hash = ssh::resolved_target_hash(&config.stdout)?;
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
        let env = self.env_for(runner);
        let run = self.run_script(
            &env,
            &runner.alias,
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
                Code::MacSigninUnavailable,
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
                        Code::MacSigninUnavailable,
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
                Code::MacSigninUnavailable,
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
                Code::MacSigninUnavailable,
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
    fn make_token_pipe(&self, env: &SshEnv, alias: &str, sid: &str) -> Result<(), RunnerRefusal> {
        if !is_session_id(sid) {
            return Err(refuse(Code::UnknownSession, "That is not a session id."));
        }
        let dir = wire::session_dir(sid);
        let remote = format!(
            "/bin/sh -c {}",
            sh_quote(&format!(
                "umask 077 && mkdir -p {dir} && mkfifo {dir}/{}",
                wire::TOKEN_PIPE
            ))?
        );
        let argv = ssh::batch_argv(env, alias, &remote)?;
        ssh::run(env, &argv, None, KILL_TIMEOUT, ssh::MAX_OUTPUT)?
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
        let env = self.env_for(runner);
        let argv = ssh::batch_argv(&env, &runner.alias, &Self::token_pipe_command(sid, "cat")?)?;
        // Allocated with room for the newline, so the push never reallocates and
        // leaves an unwiped copy behind; the line is wiped when it goes. The
        // bounded runner borrows the slice (Unix) and does not copy it.
        let mut line = zeroize::Zeroizing::new(Vec::with_capacity(token.expose().len() + 1));
        line.extend_from_slice(token.expose().as_bytes());
        line.push(b'\n');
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

    /// Human-readable explanation when no valid local approval remains for `runner`.
    fn approval_refusal_message(
        runner: &Runner,
        gone: &[(approval::RemoteApproval, approval::Verdict)],
    ) -> String {
        let label = plain(&runner.label, 80);
        if let Some((_, verdict)) = gone.first() {
            let reason = match verdict {
                approval::Verdict::Expired => "its approval expired after 90 days without use",
                approval::Verdict::HostKeyChanged => "its pinned host key changed",
                approval::Verdict::TargetChanged => "its SSH target changed",
                approval::Verdict::Valid | approval::Verdict::Reask => {
                    "its approval is no longer valid"
                }
            };
            format!(
                "Cannot launch on {label} because {reason}. Approve this host or folder again in \
                 Runners (Approved hosts & Mac sign-in) before starting a session."
            )
        } else {
            format!(
                "Cannot launch on {label} without a valid local approval. Approve this host or \
                 folder in Runners (Approved hosts & Mac sign-in) before starting a session."
            )
        }
    }

    /// Fail-closed local host-approval check: sweeps expired, host-key-changed,
    /// and target-changed approvals immediately, then requires at least one
    /// remaining approval whose `host_verdict` is `Verdict::Valid`.
    fn check_host_approvals(
        &self,
        runner: &Runner,
        now: i64,
        current: &approval::Current,
    ) -> Result<Vec<approval::RemoteApproval>, RunnerError> {
        let store = self.approvals()?;
        let gone = store
            .sweep(&runner.id, now, current)
            .map_err(Self::approval_refusal)?;
        let listing = store
            .for_runner(&runner.id)
            .map_err(Self::approval_refusal)?;
        let mut valid: Vec<approval::RemoteApproval> = listing
            .items
            .into_iter()
            .filter(|record| record.host_verdict(now, current) == approval::Verdict::Valid)
            .collect();
        if valid.is_empty() {
            return Err(refuse(
                Code::ApprovalRequired,
                Self::approval_refusal_message(runner, &gone),
            )
            .into());
        }
        // Check folder-tier approvals before host-tier approvals, preserving id order within each.
        valid.sort_by_key(|record| {
            let rank = match record.tier {
                Tier::Folder => 0u8,
                Tier::Host => 1u8,
            };
            (rank, record.id())
        });
        Ok(valid)
    }

    /// Probes the remote folder identity via `read_folder` (`folder_identity.v1.sh`),
    /// populates `Current::remote`, and evaluates `RemoteApproval::verdict`.
    /// Fails closed with `Code::ApprovalReask` unless a candidate returns `Verdict::Valid`.
    fn verify_folder_approval(
        &self,
        runner: &Runner,
        now: i64,
        current: &approval::Current,
        candidates: &[approval::RemoteApproval],
    ) -> Result<(approval::Current, String), RunnerError> {
        let mut cache: std::collections::BTreeMap<
            Option<String>,
            Result<approval::RemoteStat, String>,
        > = std::collections::BTreeMap::new();
        let mut last_probe_error: Option<String> = None;

        for record in candidates {
            let key = match record.tier {
                Tier::Host => None,
                Tier::Folder => Some(record.remote_path.clone()),
            };
            let probe = cache.entry(key.clone()).or_insert_with(|| {
                self.read_folder(runner, key.as_deref())
                    .map_err(|err| err.message)
            });
            let mut probed = current.clone();
            match probe {
                Ok(stat) => {
                    probed.remote = Some(stat.clone());
                }
                Err(message) => {
                    probed.remote = None;
                    last_probe_error = Some(message.clone());
                }
            }
            if record.verdict(now, &probed) == approval::Verdict::Valid {
                return Ok((probed, record.id()));
            }
        }

        let label = plain(&runner.label, 80);
        let detail = match last_probe_error {
            Some(reason) => format!(
                "The approved folder on {label} could not be verified ({reason}). Re-approve \
                 this host or folder in Runners (Approved hosts & Mac sign-in) before launching."
            ),
            None => format!(
                "The approved folder on {label} changed (path, inode, or birth time no longer \
                 matches). Re-approve this host or folder in Runners (Approved hosts & Mac \
                 sign-in) before launching."
            ),
        };
        Err(refuse(Code::ApprovalReask, detail).into())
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
        let current = self.current_identity(runner)?;
        self.check_host_approvals(runner, self.now_ms(), &current)?;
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
        let built = local_bundle::build_snapshot_into(&repo, &hidden, true)?;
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
                let candidates = self.check_host_approvals(&runner, now, &current)?;
                let mac = self.mac_signin_for_start(
                    &runner,
                    request.launcher,
                    request.signin_account,
                    &current,
                )?;
                Ok((current, candidates, mac))
            });
        let (current, candidates, mac) = match settled {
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
        let mut probed_current = current;
        let mut matched_approval_id = String::new();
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
            // The folder verdict is checked before anything is recorded, claimed,
            // or sent; then the session is recorded `Starting` and the attempt
            // claimed before anything is sent: a refusal here opens no snapshot
            // transfer and creates no remote tmux session.
            Ok(local) => match self
                .record_starting(&runner.id, &session, now)
                .map_err(RunnerError::from)
                .and_then(|()| match request.attempt {
                    Some(attempt) => attempt.claim(&sid).map_err(RunnerError::from),
                    None => Ok(()),
                })
                .and_then(|()| {
                    self.verify_folder_approval(&runner, now, &probed_current, &candidates)
                        .map(|(verified_current, approval_id)| {
                            probed_current = verified_current;
                            matched_approval_id = approval_id;
                        })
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
        let current = probed_current;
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
            if !runner.sessions.iter().any(|s| s.id == sid) {
                return Err(refuse(
                    Code::UnknownSession,
                    "The session's record was removed while it started.",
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
        // The agent's pane is now waiting on the token pipe: hand the Mac's
        // sign-in over, once, to it alone. A failure closes the pipe (the agent
        // never starts signed out) and says so; the tab it opened shows it.
        if let Some((token, _)) = &mac {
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
        }
        // Refresh `last_used_at` on the matched approval after every successful
        // session start (not only for Mac sign-in launches).
        if let Ok(store) = self.approvals() {
            let touched_at = self.now_ms();
            if let Err(error) = store.touch(&matched_approval_id, touched_at) {
                log::warn!(target: "runner", "the approval's last use was not recorded: {}", error.message());
            }
            if let Some((_, mac_approval_id)) = &mac {
                if mac_approval_id != &matched_approval_id {
                    if let Err(error) = store.touch(mac_approval_id, touched_at) {
                        log::warn!(target: "runner", "the sign-in approval's last use was not recorded: {}", error.message());
                    }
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
        let mut shown = session.clone();
        shown.state = SessionState::Active;
        shown.active_since = Some(opened);
        Ok(RunnerStarted {
            session: Self::session_view(&runner, &shown, "live"),
            terminal,
        })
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
        let bundle = match built {
            Some(built) => {
                let limit = self.deps().max_bundle_bytes;
                let (size, sha256_hex) = stream_file_sha256(&built.bundle, limit)?;
                Some(PreparedBundle {
                    path: built.bundle.clone(),
                    size,
                    sha256_hex,
                })
            }
            None => None,
        };
        let script = launch::start_script(tools, sid, launcher, flags, has_prompt, sign_in)?;
        let remotes = local_bundle::remote_tips(repo)?;
        Ok(LocalSend {
            bundle,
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
        let env = self.env_for(runner);
        let alias = runner.alias.as_str();
        self.run_script(
            &env,
            alias,
            "Preparing the mirror",
            ENSURE_MIRROR,
            &[&tools.git, repo_key],
            SCRIPT_TIMEOUT,
        )?;
        if local.has_remotes {
            self.push_remotes(repo, &env, alias, tools, repo_key)?;
        }
        if let Some(bundle) = &local.bundle {
            self.put_session_bundle_streaming(&env, alias, sid, bundle)?;
        }
        self.put_session_file(&env, alias, sid, "start.sh", local.script.as_bytes())?;
        if sign_in == SignIn::MacToken {
            self.make_token_pipe(&env, alias, sid)?;
        }
        if let Some(prompt) = prompt {
            self.put_session_file(&env, alias, sid, "prompt.txt", prompt.as_bytes())?;
        }
        let tip = built.map_or("-", |b| b.commit.as_str());
        let done = self.run_script(
            &env,
            alias,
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
        env: &SshEnv,
        alias: &str,
        tools: &Tools,
        repo_key: &str,
    ) -> Result<(), RunnerRefusal> {
        let url = wire::mirror_url(alias, repo_key);
        let sshc = format!("core.sshCommand={}", ssh::git_ssh_command(env)?);
        // Git hands this string to the remote's shell as the program to run,
        // so a path with a space must arrive as one word.
        let receive = format!("--receive-pack={}", sh_quote(&tools.git_receive_pack)?);
        git_with_timeout(
            repo,
            &hardened(&[
                "-c",
                &sshc,
                "-c",
                "ssh.variant=ssh",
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
        let env = self.env_for(runner);
        let cleaned = self.run_script(
            &env,
            &runner.alias,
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
        let mut views = Vec::new();
        let runners_meta: Vec<(String, String)> = self
            .load()?
            .runners
            .iter()
            .map(|r| (r.id.clone(), r.alias.clone()))
            .collect();
        let ids: Vec<String> = runners_meta.iter().map(|(id, _)| id.clone()).collect();
        let ssh_usable = self.ssh_usable();
        // Query runners concurrently through a bounded work-stealing pool:
        // daemon-capable hosts multiplex over their open RemoteWorkspaceClient
        // stream; daemon-less hosts fall back to strict `runner::ssh`
        // `list_tmux`, gated by the per-machine reconnect supervisor.
        let listed_by_id: BTreeMap<String, Option<BTreeSet<String>>> = if runners_meta.is_empty() {
            BTreeMap::new()
        } else {
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let worker_count = runners_meta.len().min(SESSIONS_POLL_FANOUT);
            let results: Mutex<BTreeMap<String, Option<BTreeSet<String>>>> =
                Mutex::new(BTreeMap::new());
            std::thread::scope(|scope| {
                for _ in 0..worker_count {
                    scope.spawn(|| loop {
                        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((id, alias)) = runners_meta.get(idx) else {
                            break;
                        };
                        let has_daemon = self
                            .shared
                            .control_plane
                            .client_supporting(id, "runner.tmux_liveness")
                            .or_else(|| {
                                self.shared
                                    .control_plane
                                    .client_supporting(alias, "runner.tmux_liveness")
                            })
                            .is_some();
                        let listed = if has_daemon || (ssh_usable && self.can_poll_runner(id)) {
                            self.refresh_liveness(id).unwrap_or(None)
                        } else {
                            None
                        };
                        results
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(id.clone(), listed);
                    });
                }
            });
            results.into_inner().unwrap_or_else(PoisonError::into_inner)
        };

        let file = self.load()?;
        for id in ids {
            let listed = listed_by_id.get(&id).and_then(Clone::clone);
            let Ok(runner) = Self::runner_in(&file, &id) else {
                continue;
            };
            for session in &runner.sessions {
                if let Some(wanted) = &filter {
                    if Path::new(&session.repo_path) != wanted.as_path() {
                        continue;
                    }
                }
                // What the runner said, never more: a session it did not list
                // is `unknown` until enough misses have recorded it ended.
                let liveness = match &listed {
                    Some(live) if live.contains(&session.id) => "live",
                    Some(_) if session.state == SessionState::Ended => "ended",
                    Some(_) => "unknown",
                    None => "unknown",
                };
                views.push(Self::session_view(runner, session, liveness));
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
        // The runner must say the session lives. When it cannot be asked the
        // answer is "unknown", never "go ahead": a tab that attached to nothing
        // would be an error there, but the person is told here, in words.
        let live = self
            .list_tmux(&runner.id, &self.env_for(&runner), &runner.alias, &tools)
            .map_err(|error| {
                refuse(
                    Code::RunnerUnreachable,
                    format!(
                        "Could not check whether that session still runs, so no tab was opened: {}",
                        error.message
                    ),
                )
            })?;
        if !live.contains(&session.id) {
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
        let outcome = self.stop_one(&self.env_for(&runner), &runner.alias, &tools, &session.id)?;
        self.apply_stop(&runner, &session.id, outcome)
    }

    fn apply_stop(
        &self,
        runner: &Runner,
        sid: &str,
        outcome: StopFound,
    ) -> Result<StopOutcome, RunnerError> {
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
                         will retry while it runs. {why}",
                        plain(&runner.label, 80)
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
        for runner in &file.runners {
            let Some(tools) = &runner.tools else {
                continue;
            };
            // A start that died (the app quit, a crash) leaves its record
            // `Starting` with no start here to finish it, and its attempt held.
            // Only the runner can say whether its tab made the session, so the
            // tick asks once the grace is over, and the misses end it.
            let orphaned = runner.sessions.iter().any(|s| {
                s.state == SessionState::Starting
                    && !holds(&self.shared.starting, &s.id)
                    && now.saturating_sub(s.created_at) >= STARTUP_GRACE_MS
            });
            if orphaned && self.ssh_usable() {
                if let Err(error) = self.refresh_liveness(&runner.id) {
                    log::warn!(target: "runner", "could not ask {} about a start that did not finish: {}", runner.alias, error.message);
                }
            }
            let env = self.env_for(runner);
            for session in &runner.sessions {
                let wanted = matches!(session.state, SessionState::StopPending);
                if !wanted || !self.ssh_usable() {
                    continue;
                }
                let outcome = match self.stop_one(&env, &runner.alias, tools, &session.id) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        log::warn!(target: "runner", "stopping a runner session failed: {}", error.message);
                        report.pending += 1;
                        continue;
                    }
                };
                match self.apply_stop(runner, &session.id, outcome) {
                    // Stopped only once it is recorded over: an unreachable
                    // runner, or a kill that found nothing yet, is pending.
                    Ok(_) => match self.session_state(&session.id) {
                        Ok(Some(SessionState::Ended) | None) => report.stopped += 1,
                        _ => report.pending += 1,
                    },
                    Err(error) => {
                        log::warn!(target: "runner", "recording a runner session stop failed: {}", error.message());
                        report.pending += 1;
                    }
                }
            }
        }
        report
    }

    // ------------------------------------------------------------ bring back, clean up

    /// Brings the session's work back into the repository's runner quarantine,
    /// to be reviewed, scanned for secrets, and accepted or discarded locally.
    pub fn bring_back(&self, session_id: &str) -> Result<SnapshotReview, RunnerError> {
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

        let env = self.env_for(&runner);
        let collected = self.run_script(
            &env,
            &runner.alias,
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
        let fetched = local_bundle::fetch_into_scratch(
            &repo,
            &url,
            &ssh::git_ssh_command(&env)?,
            // One shell word: git hands it to the remote's shell as the program.
            &sh_quote(&tools.git_upload_pack)?,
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
        let review = self.import_fetched_session_work(&repo, &runner, &session, &fetched, &bare)?;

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

    /// Imports fetched remote commits into `refs/gitpulse/quarantine-runner/`, computing
    /// the actual `merge-base` when `session.head` is no longer an ancestor
    /// (e.g. after a remote rebase) and flagging the resulting `SnapshotReview`
    /// as diverged instead of refusing.
    fn import_fetched_session_work(
        &self,
        repo: &Path,
        runner: &Runner,
        session: &Session,
        fetched: &local_bundle::Fetched,
        bare: &str,
    ) -> Result<SnapshotReview, RunnerError> {
        let is_ancestor = git_with_timeout(
            repo,
            &hardened(&[
                "--git-dir",
                bare,
                "merge-base",
                "--is-ancestor",
                &session.head,
                &fetched.tip,
            ]),
            Duration::from_secs(60),
        )
        .is_ok();

        let (base, diverged, divergence_note) = if is_ancestor {
            (session.head.clone(), false, None)
        } else {
            let mb = git_out(
                repo,
                &["--git-dir", bare, "merge-base", &session.head, &fetched.tip],
            )
            .map(|out| out.trim().to_string())
            .ok()
            .filter(|oid| is_hex_oid(oid));
            let Some(merge_base) = mb else {
                return Err(refuse(
                    Code::SnapshotRefused,
                    "What the runner holds shares no common commit history with this repository, \
                     so it was not brought back.",
                )
                .into());
            };
            // The merge base becomes the reviewed base commit, so it must be
            // something the laptop already holds on a branch, remote branch or tag.
            let mb_on_local_ref = git_out(
                repo,
                &["cat-file", "-e", &format!("{merge_base}^{{commit}}")],
            )
            .is_ok()
                && !git_out(
                    repo,
                    &[
                        "for-each-ref",
                        "--contains",
                        &merge_base,
                        "--count=1",
                        "--format=%(refname)",
                        "refs/heads",
                        "refs/remotes",
                        "refs/tags",
                    ],
                )
                .map(|out| out.trim().is_empty())
                .unwrap_or(true);
            if !mb_on_local_ref {
                return Err(refuse(
                    Code::SnapshotRefused,
                    format!(
                        "The remote history diverged and its common ancestor ({}) is not reachable \
                         from any local branch, remote branch or tag here, so it was not brought back.",
                        short(&merge_base)
                    ),
                )
                .into());
            }
            if fetched.tip == merge_base {
                return Err(refuse(
                    Code::SnapshotRefused,
                    "The runner's tip is an ancestor of the session's starting commit with no new \
                     commits to bring back.",
                )
                .into());
            }
            let note = format!(
                "Remote session history diverged or was rebased from {} (common ancestor {}). \
                 Review carefully before accepting.",
                short(&session.head),
                short(&merge_base),
            );
            (merge_base, true, Some(note))
        };

        let lane = format!("runners/{}/{}", runner.alias, session.id);
        let (bundle, _manifest) = local_bundle::bundle_fetched(
            repo,
            fetched,
            &lane,
            &base,
            &session.repo_key,
            u64::try_from(self.now_ms()).unwrap_or(0),
        )?;
        let review = local_bundle::import_into_quarantine_with_divergence(
            &session.repo_path,
            &bundle,
            diverged,
            divergence_note,
        )?;
        Ok(review)
    }

    /// Mid-session incremental sync: uses `collect.v1.sh` `peek` mode to inspect
    /// live remote changes without touching the remote worktree, and when
    /// `pull_checkpoint` is true and changes exist, snapshots and incrementally
    /// fetches `refs/waylode/out/<sid>` into `refs/gitpulse/quarantine-runner/`.
    pub fn sync_incremental(
        &self,
        session_id: &str,
        pull_checkpoint: bool,
    ) -> Result<IncrementalSyncResult, RunnerError> {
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

        let env = self.env_for(&runner);
        let peeked = self.run_script(
            &env,
            &runner.alias,
            "Peeking at the remote checkout",
            COLLECT,
            &[&tools.git, &session.repo_key, &session.id, "peek"],
            SCRIPT_TIMEOUT,
        )?;
        let answer = key_values(&peeked.stdout);
        let (Some(tree), Some(head)) = (answer.get("tree"), answer.get("head")) else {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner did not report its current tree and head.",
            )
            .into());
        };
        if !is_hex_oid(tree) || !is_hex_oid(head) {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner's peek answer was not a valid tree and commit.",
            )
            .into());
        }

        let head_tree = git_out(
            &repo,
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{tree}}", session.head),
            ],
        )
        .ok()
        .map(|s| s.trim().to_string());
        let unchanged_since_start =
            head == &session.head && head_tree.as_deref() == Some(tree.as_str());
        let unchanged_since_last_sync = session.brought_back_tree.as_deref() == Some(tree.as_str());
        let changed = !unchanged_since_start && !unchanged_since_last_sync;

        if !pull_checkpoint || !changed {
            return Ok(IncrementalSyncResult {
                session_id: session.id,
                head: head.clone(),
                tree: tree.clone(),
                changed,
                checkpoint_ref: None,
                review: None,
            });
        }

        let collected = self.run_script(
            &env,
            &runner.alias,
            "Collecting incremental checkpoint",
            COLLECT,
            &[&tools.git, &session.repo_key, &session.id, "snapshot"],
            SCRIPT_TIMEOUT,
        )?;
        let snap = key_values(&collected.stdout);
        let (Some(tip), Some(snap_tree)) = (snap.get("tip"), snap.get("tree")) else {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner did not say what it collected.",
            )
            .into());
        };
        if !is_hex_oid(tip) || !is_hex_oid(snap_tree) {
            return Err(refuse(
                Code::RemoteFailed,
                "The runner's snapshot answer was not a valid commit and tree.",
            )
            .into());
        }

        // Seed git fetch negotiation with session.head and any prior quarantine
        // ref for this session so only the incremental delta transfers.
        // Runner quarantine refs are `refs/gitpulse/quarantine-runner/<id>/<lane>`,
        // so match every prior entry whose lane is this session's.
        let mut known = vec![session.head.clone()];
        let lane_suffix = format!("/runners/{}/{}", runner.alias, session.id);
        if let Ok(listed) = git_out(
            &repo,
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                local_bundle::QUARANTINE_PREFIX,
            ],
        ) {
            for line in listed.lines() {
                let Some((oid, name)) = line.split_once(' ') else {
                    continue;
                };
                if name.ends_with(&lane_suffix)
                    && is_hex_oid(oid)
                    && !known.iter().any(|k| k == oid)
                {
                    known.push(oid.to_string());
                }
            }
        }

        let url = wire::mirror_url(&runner.alias, &session.repo_key);
        let fetched = local_bundle::fetch_into_scratch(
            &repo,
            &url,
            &ssh::git_ssh_command(&env)?,
            &sh_quote(&tools.git_upload_pack)?,
            &wire::out_ref(&session.id),
            "fetched",
            &known,
        )
        .map_err(|error| classify_git_transport(error.message()))?;
        if &fetched.tip != tip {
            return Err(refuse(
                Code::SnapshotRefused,
                "What was fetched is not what the runner said it collected.",
            )
            .into());
        }
        let bare = fetched
            .bare
            .to_str()
            .ok_or_else(|| refuse(Code::SnapshotRefused, "temp path is not UTF-8"))?
            .to_string();
        let review = self.import_fetched_session_work(&repo, &runner, &session, &fetched, &bare)?;
        let checkpoint_ref = review.quarantine_ref.clone();

        let (runner_id, sid, recorded_tree) =
            (runner.id.clone(), session.id.clone(), snap_tree.clone());
        self.update(|file| {
            if let Some(runner) = file.runners.iter_mut().find(|r| r.id == runner_id) {
                if let Some(session) = runner.sessions.iter_mut().find(|s| s.id == sid) {
                    session.brought_back_tree = Some(recorded_tree);
                }
            }
            Ok(())
        })?;

        Ok(IncrementalSyncResult {
            session_id: session.id,
            head: head.clone(),
            tree: snap_tree.clone(),
            changed: true,
            checkpoint_ref: Some(checkpoint_ref),
            review: Some(review),
        })
    }

    /// Returns a page of changed files from a quarantine ref for paginated review
    /// past 500 changed files.
    pub fn review_files_page(
        &self,
        repo_path: &str,
        quarantine_ref: &str,
        merge_base: &str,
        offset: usize,
        limit: usize,
    ) -> Result<SnapshotFilePage, RunnerError> {
        self.gate(true)?;
        Ok(local_bundle::list_quarantine_files(
            repo_path,
            quarantine_ref,
            merge_base,
            offset,
            limit,
        )?)
    }

    /// Lists persisted runner quarantine entries in `repo_path`.
    pub fn quarantine_list(
        &self,
        repo_path: &str,
    ) -> Result<Vec<RunnerQuarantineEntry>, RunnerError> {
        self.gate(false)?;
        Ok(local_bundle::quarantine_list(repo_path)?)
    }

    /// Loads the review for a persisted runner quarantine entry.
    pub fn quarantine_review(
        &self,
        repo_path: &str,
        id: &str,
    ) -> Result<SnapshotReview, RunnerError> {
        self.gate(false)?;
        Ok(local_bundle::quarantine_review(repo_path, id)?)
    }

    /// Accepts a runner quarantine entry onto `branch` after a native OS confirmation.
    pub fn quarantine_accept(
        &self,
        repo_path: &str,
        id: &str,
        branch: &str,
    ) -> Result<RunnerQuarantineAcceptOutcome, RunnerError> {
        self.gate(false)?;
        let confirm = self.deps().confirm.clone();
        Ok(local_bundle::quarantine_accept(
            repo_path, id, branch, &*confirm,
        )?)
    }

    /// Discards a runner quarantine entry, removing all three quarantine refs.
    pub fn quarantine_reject(&self, repo_path: &str, id: &str) -> Result<(), RunnerError> {
        self.gate(false)?;
        Ok(local_bundle::quarantine_reject(repo_path, id)?)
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
        let env = self.env_for(&runner);
        if holds(&self.shared.starting, &session.id) {
            return Err(refuse(
                Code::SessionRunning,
                "That session is still starting. Stop it first.",
            )
            .into());
        }
        // Cannot tell whether it runs: refuse rather than delete under it.
        let live = self.list_tmux(&runner.id, &env, &runner.alias, &tools)?;
        if live.contains(&session.id) {
            return Err(refuse(
                Code::SessionRunning,
                "That session is still running. Stop it first.",
            )
            .into());
        }
        let peek = self.run_script(
            &env,
            &runner.alias,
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
            &env,
            &runner.alias,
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

/// Starts the kill-switch and remote control-plane heartbeat tick on a
/// supervised thread: a panicking tick is recorded as a degraded subsystem and
/// the loop carries on. While no session or remote daemon tunnel is tracked it
/// reads one small file and nothing else (not even the service is built, so no
/// socket directory is made).
pub fn start_tick() -> std::io::Result<std::thread::JoinHandle<()>> {
    crate::supervisor::spawn_loop("gitpulse-runner-killswitch", TICK_INTERVAL, || {
        // 1. Run concurrent `daemon.ping` heartbeats and `MachineSupervisor::poll_heartbeat`
        //    across all tracked remote machines in the shared control plane.
        let control_plane = super::control_plane::RemoteControlPlane::global();
        let mut degraded_reasons: Vec<String> = Vec::new();
        if control_plane.tracked_client_count() > 0 {
            let sweep = control_plane.heartbeat_sweep(super::control_plane::now_unix_ms());
            if sweep.needs_update > 0 {
                degraded_reasons.push(format!(
                    "{} remote host(s) require a waylode daemon update",
                    sweep.needs_update
                ));
            }
            if sweep.pings_failed > 0 && sweep.pings_ok == 0 && sweep.reconnects_succeeded == 0 {
                degraded_reasons.push(format!(
                    "remote daemon heartbeat failed on {} host(s)",
                    sweep.pings_failed
                ));
            }
        }

        // 2. Run the kill-switch sweep when any non-ended session is tracked
        //    (or the registry cannot be read).
        let path = registry::default_path();
        let busy = match registry::load(path.as_deref()) {
            Ok(file) => !file
                .runners
                .iter()
                .all(|r| r.sessions.iter().all(|s| s.state == SessionState::Ended)),
            // An unreadable file is not an idle one: the sessions it holds
            // cannot be named, so they cannot be stopped. The tick runs on the
            // service, which records and logs that.
            Err(_) => true,
        };
        if !busy {
            if let Some(service) = SERVICE.get() {
                service.set_tick_problem(None);
            }
        } else {
            let report = RunnerService::global().tick_once();
            if let Some(why) = report.unusable {
                degraded_reasons.push(why);
            }
        }

        if degraded_reasons.is_empty() {
            crate::supervisor::note_recovered(KILL_SWITCH_SUBSYSTEM);
        } else {
            // Listed with the other degraded subsystems, which is what the
            // Health view shows.
            crate::supervisor::note_degraded(KILL_SWITCH_SUBSYSTEM, &degraded_reasons.join("; "));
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
    let cleaned = ssh::stderr_tail(message.as_bytes());
    if let Some(refusal) = ssh::classify_ssh_stderr(&cleaned) {
        return refusal;
    }
    refuse(
        Code::RemoteFailed,
        format!("The transfer failed: {cleaned}"),
    )
}

/// Pre-open `lstat` check that refuses symlinks, FIFOs, sockets, devices, and
/// directories before opening a local file, then verifies via `fstat` that the
/// opened descriptor is the same regular file (TOCTOU guard).
fn open_regular_file_checked(path: &Path) -> Result<std::fs::File, RunnerRefusal> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| {
        refuse(
            Code::InvalidConfig,
            "Could not inspect the local file before upload.",
        )
    })?;
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_file() {
        return Err(refuse(
            Code::InvalidConfig,
            "Refusing to read a non-regular file (symlink, FIFO, device, socket, or directory).",
        ));
    }
    let file = std::fs::File::open(path).map_err(|_| {
        refuse(
            Code::InvalidConfig,
            "Could not open the local file for streaming upload.",
        )
    })?;
    let fmeta = file.metadata().map_err(|_| {
        refuse(
            Code::InvalidConfig,
            "Could not verify the opened file metadata.",
        )
    })?;
    if !fmeta.file_type().is_file() {
        return Err(refuse(
            Code::InvalidConfig,
            "Opened path is no longer a regular file.",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != fmeta.dev() || meta.ino() != fmeta.ino() {
            return Err(refuse(
                Code::InvalidConfig,
                "Local file changed between pre-open check and open.",
            ));
        }
    }
    Ok(file)
}

/// Streams a regular local file in 64 KiB chunks to compute its exact byte
/// length and lowercase hex SHA-256 without loading the file into RAM.
fn stream_file_sha256(path: &Path, max_bytes: u64) -> Result<(u64, String), RunnerRefusal> {
    let mut file = open_regular_file_checked(path)?;
    let declared_len = file
        .metadata()
        .map_err(|_| refuse(Code::InvalidConfig, "Could not stat the local file."))?
        .len();
    if declared_len > max_bytes {
        return Err(refuse(
            Code::SnapshotRefused,
            format!(
                "The file is {} MiB, over the {} MiB streaming limit.",
                declared_len / (1024 * 1024),
                max_bytes / (1024 * 1024)
            ),
        ));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|_| {
            refuse(
                Code::RemoteFailed,
                "Failed while reading the local file for SHA-256 verification.",
            )
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(refuse(
                Code::SnapshotRefused,
                format!(
                    "The file exceeded the {} MiB streaming limit while reading.",
                    max_bytes / (1024 * 1024)
                ),
            ));
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((total, hex))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn classify_git_transport_maps_openssh_patterns_to_typed_codes() {
        let cases = [
            (
                "Unable to negotiate with 10.0.0.2 port 22: no matching host key type found.",
                Code::HostKeyAlgorithm,
            ),
            (
                "Unable to negotiate: no matching host key",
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
            (
                "No ED25519 host key is known and you have requested strict checking.",
                Code::HostKeyUnknown,
            ),
            ("Host key for devbox is not known.", Code::HostKeyUnknown),
            (
                "Offending ED25519 key in /Users/dev/.ssh/known_hosts:4",
                Code::HostKeyChanged,
            ),
            (
                "ssh: connect to host devbox port 22: Connection refused",
                Code::RunnerUnreachable,
            ),
        ];
        for (stderr, expected) in cases {
            let refusal = classify_git_transport(stderr);
            assert_eq!(
                refusal.code, expected,
                "stderr={stderr:?} got {:?}: {}",
                refusal.code, refusal.message
            );
            assert!(
                refusal.message.contains(stderr),
                "expected stderr in message: {}",
                refusal.message
            );
        }

        let non_ssh = classify_git_transport("fatal: repository '/tmp/missing' does not exist");
        assert_eq!(non_ssh.code, Code::RemoteFailed);
    }

    #[test]
    fn mac_signin_timeout_is_strictly_less_than_remote_watchdog_wait() {
        assert_eq!(MAC_SIGNIN_TIMEOUT, Duration::from_secs(90));
        assert!(
            MAC_SIGNIN_TIMEOUT.as_secs() < u64::from(launch::MAC_SIGNIN_WAIT_SECS),
            "MAC_SIGNIN_TIMEOUT ({:?}) must fire before MAC_SIGNIN_WAIT_SECS ({}s)",
            MAC_SIGNIN_TIMEOUT,
            launch::MAC_SIGNIN_WAIT_SECS
        );
    }

    #[test]
    fn abort_command_marks_abort_and_unblocks_pipe() {
        let cmd = RunnerService::abort_command("0123456789abcdef").unwrap();
        assert!(cmd.contains(wire::TOKEN_PIPE), "{cmd}");
        assert!(cmd.contains(wire::TOKEN_ABORT_MARK), "{cmd}");
        assert!(cmd.contains("echo >"), "{cmd}");
    }
}
