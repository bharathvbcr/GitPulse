//! Native profile adapter. Manvi owns every schema, query and transaction.
//! Data reads never start a model, watcher or execution lease holder. Resuming
//! saved automatic work uses an explicit, bounded wake request to the Go host.

use crate::ipc_error::CommandError;
use dc_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
#[cfg(feature = "gui")]
use tauri::{Emitter, State};

pub(crate) mod agent_models;
#[doc(hidden)]
pub mod agent_worktree;
pub(crate) mod agy_plugin;
#[doc(hidden)]
pub(crate) mod ci_watch;
pub(crate) mod claude_hook;
pub mod conversation;
#[doc(hidden)]
#[cfg(feature = "gui")]
pub mod external_changes;
#[cfg(not(feature = "gui"))]
#[path = "workbench/external_changes_headless.rs"]
pub mod external_changes;
mod github_sync;
mod in_flight;
pub(crate) mod intake;
mod lineage;
pub(crate) mod managed_run;
#[cfg(feature = "gui")]
pub(crate) mod notifications;
#[cfg(not(feature = "gui"))]
#[path = "workbench/notifications_headless.rs"]
pub(crate) mod notifications;
mod organize;
pub(crate) mod process_birth;
mod queue_driver;
pub(crate) mod rate_governor;
mod receipts;
mod reconcile;
pub(crate) mod retention;
pub mod review;
mod send_to_agent;
pub(crate) mod store_probe;
mod suggest;
pub mod terminal_command;
mod terminal_launch;
#[cfg(feature = "gui")]
pub(crate) mod terminal_run;
pub(crate) mod verification_driver;
pub(crate) mod verification_gate;
pub(crate) mod verify_status;

const MAX_IN_FLIGHT: usize = 8;
/// Requests that may wait for one of the [`MAX_IN_FLIGHT`] slots. Each waits
/// on a blocking-pool thread, so this bounds the threads a burst can hold.
const MAX_QUEUED: usize = 32;
/// How long a request waits for a slot before it is answered `busy`. One
/// change makes every open surface re-read together; a short queue absorbs
/// that burst, where refusing on the spot showed "Task storage is busy".
const ADMIT_WAIT: Duration = Duration::from_secs(3);
const MAX_INPUT: usize = 1024 * 1024;
const MAX_MODEL_BASE_URL: usize = 512;
const MAX_MODEL_ID: usize = 128;

/// The workbench schema the vendored dc-store opens, and so the only one a
/// `dcstore` Manvi runs against this profile may open: an older one refuses
/// the profile, a newer one would migrate it past what GitPulse can read.
pub(crate) use dc_store::workbench::WORKBENCH_SCHEMA;

/// Identity of the Manvi child environment. Changing it retires the worker.
type WorkerFingerprint = Option<crate::harness::sidecar::ModelSelection>;
/// An open-file scan of a directory: `Ok` only when nothing is open in it.
#[cfg(test)]
type OpenFiles = fn(&std::path::Path) -> Result<(), String>;

/// Longest identifier the host accepts from the renderer.
pub(crate) const MAX_RECORD_ID_BYTES: usize = 128;

/// Whether `id` is a plain record identifier: non-empty, at most `max_len`
/// bytes, ASCII letters, digits, `_` and `-` only.
///
/// The single owner of the identifier shape every workbench request validates
/// before it reaches a query or a path.
pub(crate) fn is_record_id_within(id: &str, max_len: usize) -> bool {
    !id.is_empty()
        && id.len() <= max_len
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// [`is_record_id_within`] at the standard [`MAX_RECORD_ID_BYTES`].
pub(crate) fn is_record_id(id: &str) -> bool {
    is_record_id_within(id, MAX_RECORD_ID_BYTES)
}

#[derive(Debug, Serialize)]
pub struct WorkbenchError {
    pub code: String,
    pub message: String,
}

impl WorkbenchError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<dc_store::workbench::Error> for WorkbenchError {
    fn from(error: dc_store::workbench::Error) -> Self {
        Self::new(error.code, error.message)
    }
}

#[derive(Default)]
struct Inner {
    store: Mutex<Option<Store>>,
    closed: AtomicBool,
    admission: Mutex<Admission>,
    /// Signalled when a slot frees, and on shutdown.
    admitted: Condvar,
    // Only tests supply a path. IPC cannot select a repository lease database.
    path: Option<PathBuf>,
    notifications: OnceLock<notifications::Coordinator>,
    // Arc so callers release the slot lock before a long generate round-trip.
    worker: Mutex<
        Option<(
            WorkerFingerprint,
            Arc<crate::harness::sidecar::ProfileConnection>,
        )>,
    >,
    /// Attempts whose launch is in flight, per lane (see `in_flight.rs`).
    managed_launches: in_flight::Attempts,
    terminal_launches: in_flight::Attempts,
    /// Attempts whose preparation is in flight: held across building a task
    /// worktree, whose `post_create` hook may run for many minutes, and
    /// across cancelling one. Its own set, because a launch waits on its
    /// lane's place (30s) and would otherwise queue behind a whole setup.
    preparations: in_flight::Attempts,
    /// Stands in for the open-file scan when a test needs a verdict that
    /// does not depend on `lsof` being installed.
    #[cfg(test)]
    open_files: Option<OpenFiles>,
    /// How many attempts may be live at once. Only tests supply one; the app
    /// reads the user's setting at each launch, so a change applies to the
    /// next launch without a restart.
    live_runs: Option<u32>,
    /// The PTY registry, attached at startup. Run reconciliation reads it to
    /// leave alone any run whose terminal this process still holds.
    terminals: OnceLock<crate::terminal::TerminalSessions>,
}

#[derive(Clone, Default)]
pub struct WorkbenchState(Arc<Inner>);

/// Store requests running, and waiting to run.
#[derive(Default)]
struct Admission {
    in_flight: usize,
    queued: usize,
}

struct Reservation(Arc<Inner>);
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut slots = self
            .0
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slots.in_flight = slots.in_flight.saturating_sub(1);
        drop(slots);
        self.0.admitted.notify_one();
    }
}

impl WorkbenchState {
    /// Gives run reconciliation the PTY registry. Set once at startup.
    pub(crate) fn attach_terminals(&self, terminals: crate::terminal::TerminalSessions) {
        let _ = self.0.terminals.set(terminals);
    }

    fn terminals(&self) -> Option<&crate::terminal::TerminalSessions> {
        self.0.terminals.get()
    }

    /// Whether anything has a file or working directory open under a path,
    /// before GitPulse removes a worktree there on its own initiative.
    fn open_files(&self, path: &std::path::Path) -> Result<(), CommandError> {
        #[cfg(test)]
        if let Some(check) = self.0.open_files {
            return check(path).map_err(CommandError::from);
        }
        crate::storage::hygiene::open_files_under(path)
    }

    /// Refuses to tear down `worktree_path` while anything is working in it:
    /// a task run (see [`Self::refuse_if_run_working_in`]) or any process at
    /// all whose working directory is inside it. Run rows know only the
    /// attempts GitPulse launched; an agent typed into a dock tab, a dev
    /// server, a shell sitting in the directory has no row, and with no
    /// workbench profile there are no rows to read. A process table that
    /// cannot be read refuses: it is not "nobody is there".
    ///
    /// The MCP teardowns (`gitpulse_worktree_prune`, the merge teardown) ask
    /// the same process scan, `procscan::processes_using`, through
    /// `engine::worktree::live_process_refusal`, and additionally refuse a lane
    /// claim and an attributed live session (`engine::worktree::agent_hold`).
    /// This path does not: the person's remove dialog is the confirmation an
    /// MCP call has no channel for, and a stale claim must not make the app
    /// unable to remove a worktree.
    pub(crate) fn refuse_if_in_use(&self, worktree_path: &str) -> Result<(), String> {
        self.refuse_if_run_working_in(worktree_path)?;
        let target = std::path::Path::new(worktree_path);
        let target = target
            .canonicalize()
            .unwrap_or_else(|_| target.to_path_buf());
        // Working directory, executable, arguments and environment: a build
        // run with `--target-dir` inside the worktree from elsewhere has no
        // process "working in" it. A process of the user's that cannot be read
        // refuses, as an unreadable table does.
        match crate::sysload::procscan::processes_using(&target) {
            Ok(pids) if pids.is_empty() => Ok(()),
            Ok(pids) => Err(format!(
                "{} still using this worktree ({}). Close {} before removing the worktree.",
                if pids.len() == 1 { "A process is" } else { "Processes are" },
                crate::terminal::foreground::describe_pids(&pids),
                if pids.len() == 1 { "it" } else { "them" },
            )),
            Err(error) => Err(format!(
                "Could not check whether a process is still working in this worktree, so it was left alone: {error}"
            )),
        }
    }

    /// Refuses to tear down `worktree_path` while a task run is working in
    /// it, naming the run and its task. "Working" is what run reconciliation
    /// would keep: a held run that is not provably over. A profile that does
    /// not exist yet has no runs, and is not created by asking.
    pub(crate) fn refuse_if_run_working_in(&self, worktree_path: &str) -> Result<(), String> {
        let exists = self
            .profile_path()
            .map_err(|e| {
                format!(
                    "Could not check for task runs in this worktree: {}",
                    e.message
                )
            })?
            .exists();
        if !exists {
            return Ok(());
        }
        let target = std::path::Path::new(worktree_path);
        let target = target
            .canonicalize()
            .unwrap_or_else(|_| target.to_path_buf());
        match reconcile::working_in(self, &target) {
            Ok(None) => Ok(()),
            Ok(Some((run, why))) => Err(format!(
                "Task run {} for \"{}\" is still working in this worktree ({}). Stop it, or wait for it to finish, before removing the worktree.",
                run["id"].as_str().unwrap_or("?"),
                run["task_title"].as_str().unwrap_or("an untitled task"),
                why.trim_end_matches('.'),
            )),
            Err(error) => Err(format!(
                "Could not check whether a task run is still working in this worktree, so it was left alone: {}",
                error.message
            )),
        }
    }

    /// The limit the next preparation passes to the store.
    ///
    /// A state with a test-supplied profile and no test-supplied limit uses
    /// the store's default rather than the machine's `tools.json`: tests run
    /// in parallel, and one that saves a limit of 1 would otherwise refuse
    /// another test's second attempt.
    pub(crate) fn live_runs(&self) -> u32 {
        match (self.0.live_runs, &self.0.path) {
            (Some(limit), _) => limit,
            (None, Some(_)) => crate::tool_config::DEFAULT_LIVE_RUNS,
            (None, None) => crate::tool_config::agent_defaults().live_runs(),
        }
    }

    /// Releases every run whose owner and process are provably gone, and
    /// removes the brief files a crashed owner left behind.
    ///
    /// Runs at startup, which is when a crash's stranded attempts are first
    /// visible. Does nothing to a profile that does not exist yet: a sweep is
    /// a read first, and reads never create task storage.
    pub(crate) fn reconcile_stale_runs(&self) -> Result<usize, WorkbenchError> {
        reconcile::sweep_briefs();
        if !self.profile_path()?.exists() {
            return Ok(0);
        }
        let released = reconcile::sweep(self).map(|swept| swept.released);
        // Startup only, not every capacity sweep: each candidate costs an
        // open-file scan, and a launch must not wait on that.
        reconcile::reclaim_expired(self);
        github_sync::sweep_delivering_on_startup(self);
        queue_driver::sweep_expired_queues(self);
        released
    }

    fn check_open(&self) -> Result<(), WorkbenchError> {
        if self.0.closed.load(Ordering::Acquire) {
            return Err(WorkbenchError::new(
                "closed",
                "The task host is shutting down.",
            ));
        }
        Ok(())
    }
    /// The profile this host owns, for naming it in a record, without creating
    /// anything on disk.
    fn profile_label(&self) -> PathBuf {
        self.0
            .path
            .clone()
            .or_else(|| intake::default_profile_path().ok())
            .unwrap_or_default()
    }
    fn profile_path(&self) -> Result<PathBuf, WorkbenchError> {
        let path = match &self.0.path {
            Some(path) => path.clone(),
            None => intake::default_profile_path()?,
        };
        if !path.is_absolute() {
            return Err(WorkbenchError::new(
                "store_error",
                "The profile database path must be absolute.",
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| WorkbenchError::new("store_error", "Invalid profile database path."))?;
        // The default profile lives in the Waylode config root: that directory
        // is made (and kept) private, so the database and its -wal/-shm files
        // are unreachable to other users whatever the umask. An explicit
        // override names a directory the caller owns, which is only created.
        if self.0.path.is_none() {
            crate::fs_entry::ensure_private_dir(parent)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
        } else {
            std::fs::create_dir_all(parent)
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        }
        Ok(path)
    }

    /// Stops a worker that was spawned with the Claude key, so the next call
    /// spawns one with whatever key is saved now. A worker on a local model
    /// holds no key and is left alone.
    pub(crate) fn retire_claude_worker(&self) {
        let previous = {
            let mut guard = crate::supervisor::lock_or_recover(&self.0.worker);
            match guard.as_ref() {
                Some((Some(crate::harness::sidecar::ModelSelection::Claude { .. }), _)) => {
                    guard.take()
                }
                _ => None,
            }
        };
        if let Some((_, worker)) = previous {
            if !worker.retire() {
                log::warn!(target: "workbench", "Claude worker retire could not acquire the active request; it stops when that request ends");
            }
        }
    }

    /// Resolves a board task for `waylode_kickoff_agent(spawn: "managed")` by
    /// either its external `gp-*` key (hashed via `intake::item_id`) or its raw
    /// board item id (`ft-*` / UUID), returning `(item_id, item_revision, repo_id, repo_revision)`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn resolve_task_for_kickoff(
        &self,
        repo_path: &str,
        task_ref: &str,
    ) -> Result<(String, u64, String, u64), WorkbenchError> {
        self.with_store(|store| {
            let (item_id, task_item) = match intake::get_task(store, repo_path, task_ref) {
                Ok(found) => {
                    let id = found["item_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            WorkbenchError::new("not_found", "resolved task has no item_id")
                        })?
                        .to_string();
                    (id, found["task"].clone())
                }
                Err(_) => {
                    // Fallback to direct board item id lookup if the task belongs to
                    // another linked repo or was specified by raw UUID.
                    let raw = query(store, "items.get", &json!({ "id": task_ref }).to_string())?;
                    let id = raw["item"]["id"].as_str().unwrap_or(task_ref).to_string();
                    (id, raw["item"].clone())
                }
            };
            let source_revision = task_item["revision"]
                .as_u64()
                .ok_or_else(|| WorkbenchError::new("invalid_state", "task item has no revision"))?;
            let repo_id = task_item["primary_repository_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    WorkbenchError::new("invalid_state", "task item has no primary_repository_id")
                })?
                .to_string();
            let repo_row = query(
                store,
                "repositories.get",
                &json!({ "id": repo_id }).to_string(),
            )?;
            let repo_revision = repo_row["item"]["revision"].as_u64().ok_or_else(|| {
                WorkbenchError::new("invalid_state", "repository has no revision")
            })?;
            Ok((item_id, source_revision, repo_id, repo_revision))
        })
    }

    pub(crate) fn shutdown(&self) {
        let repeat = self.0.closed.swap(true, Ordering::AcqRel);
        // The external-changes loop may be waiting out a hidden window.
        external_changes::wake();
        // Waiting requests are refused now rather than at their deadline.
        // Taking the lock orders this wake after any waiter's check of `closed`.
        drop(
            self.0
                .admission
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.0.admitted.notify_all();
        if let Some(notifications) = self.0.notifications.get() {
            notifications.wake();
        }
        // Not under the worker lock: with a hosted Manvi and "stop" chosen,
        // closing the worker waits for its runs to end, and every other
        // `current_worker` caller would queue behind that wait.
        let worker = {
            let guard = crate::supervisor::lock_or_recover(&self.0.worker);
            guard.as_ref().map(|(_, worker)| Arc::clone(worker))
        };
        match worker {
            Some(worker) => {
                if !worker.shutdown() {
                    log::warn!(target: "workbench", "profile worker shutdown could not acquire the active request; generation outcome may remain unresolved");
                }
            }
            // No worker was ever made this launch, so nothing is connected to
            // a hosted Manvi that an earlier launch left holding runs. A quit
            // that chose to stop them still has to reach them: a worker that
            // is built only to be closed does that (it dials, adopting only,
            // and stops). Only the app's own profile hosts, and only once.
            None if !repeat
                && self.0.path.is_none()
                && crate::harness::hosted::exit_choice()
                    == crate::harness::hosted::ExitChoice::Stop =>
            {
                self.stop_unconnected_hosted_runs();
            }
            None => {}
        }
    }

    /// [`Self::shutdown`] for a quit that chose to stop a hosted server's runs
    /// when this launch never made a worker.
    fn stop_unconnected_hosted_runs(&self) {
        let Some(plan) = crate::harness::hosted::HostPlan::from_settings() else {
            return;
        };
        let path = match self.profile_path() {
            Ok(path) => path,
            Err(error) => {
                log::warn!(target: "workbench", "could not stop the hosted managed runs before quitting: {}", error.message);
                return;
            }
        };
        match crate::harness::sidecar::ProfileConnection::new_hosting(path, None, Some(plan)) {
            Ok(connection) => {
                connection.shutdown();
            }
            Err(error) => {
                log::warn!(target: "workbench", "could not stop the hosted managed runs before quitting: {}", error.message());
            }
        }
    }
    /// A slot now, or `busy`.
    #[cfg(test)]
    fn reserve(&self) -> Result<Reservation, WorkbenchError> {
        self.reserve_within(Duration::ZERO)
    }

    /// A slot, waiting at most `limit` for one to free. Blocks: call it on a
    /// blocking-pool thread ([`Self::admit`]). Refused at once when
    /// [`MAX_QUEUED`] requests are already waiting, and on shutdown.
    fn reserve_within(&self, limit: Duration) -> Result<Reservation, WorkbenchError> {
        let busy = || WorkbenchError::new("busy", "Task storage is busy. Try again shortly.");
        let deadline = Instant::now() + limit;
        let mut slots = self
            .0
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.check_open()?;
        if slots.in_flight >= MAX_IN_FLIGHT {
            if limit.is_zero() || slots.queued >= MAX_QUEUED {
                return Err(busy());
            }
            slots.queued += 1;
            while slots.in_flight >= MAX_IN_FLIGHT && self.check_open().is_ok() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                slots = self
                    .0
                    .admitted
                    .wait_timeout(slots, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            slots.queued -= 1;
            // Shutdown woke every waiter, so none is owed this wake-up.
            self.check_open()?;
            if slots.in_flight >= MAX_IN_FLIGHT {
                return Err(busy());
            }
        }
        slots.in_flight += 1;
        Ok(Reservation(Arc::clone(&self.0)))
    }

    /// [`Self::reserve_within`] off the async runtime: a queued request holds
    /// a blocking-pool thread, never an async worker.
    #[cfg(feature = "gui")]
    async fn admit(&self) -> Result<Reservation, WorkbenchError> {
        // A free slot, or a closed host, is answered here: only a request that
        // must wait costs a blocking-pool thread.
        match self.reserve_within(Duration::ZERO) {
            Err(error) if error.code == "busy" => {}
            done => return done,
        }
        let state = self.clone();
        tauri::async_runtime::spawn_blocking(move || state.reserve_within(ADMIT_WAIT))
            .await
            .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))?
    }

    fn with_store<T>(
        &self,
        body: impl FnOnce(&Store) -> Result<T, WorkbenchError>,
    ) -> Result<T, WorkbenchError> {
        let mut guard = crate::supervisor::lock_or_recover(&self.0.store);
        self.check_open()?;
        if guard.is_none() {
            let path = self.profile_path()?;
            let store = Store::open(&path)
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
            // The desktop app owns the profile: it alone moves the schema
            // forward, once, with the store's own backup first, and before the
            // first read (a read never upgrades). A handle is cached only
            // after that succeeds, so a failure is reported by every request
            // until it is fixed rather than leaving reads against an old schema.
            upgrade_owned_profile(&store, &path)?;
            *guard = Some(store);
        }
        body(
            guard
                .as_ref()
                .ok_or_else(|| WorkbenchError::new("store_error", "Task storage did not open."))?,
        )
    }

    /// Runs the desktop host's single backed-up schema upgrade gate when the
    /// profile already exists on disk. Never creates a new profile file.
    pub(crate) fn ensure_existing_profile_upgraded(&self) -> Result<bool, WorkbenchError> {
        self.check_open()?;
        let path = self.profile_path()?;
        if !path.exists() {
            return Ok(false);
        }
        self.with_store(|_| Ok(()))?;
        Ok(true)
    }

    /// Opens an independent read-write handle to an existing profile after
    /// ensuring the host's single backed-up upgrade gate has run. The returned
    /// handle refuses workbench schema upgrades so background threads can never
    /// race or bypass [`upgrade_owned_profile`]. Returns `Ok(None)` when no
    /// profile file exists yet.
    pub(crate) fn open_existing_upgraded(&self) -> Result<Option<Store>, WorkbenchError> {
        if !self.ensure_existing_profile_upgraded()? {
            return Ok(None);
        }
        let path = self.profile_path()?;
        let mut store = Store::open_existing(&path)
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        store.refuse_workbench_upgrades();
        Ok(Some(store))
    }

    /// Opens an independent read-only handle after running the upgrade gate if
    /// the profile already exists, preventing first-launch `schema_upgrade_required`
    /// races on read-only IPC surfaces (`verifications.board`, `items.lineage`,
    /// `verifications.status`).
    pub(crate) fn open_readonly_upgraded(&self) -> Result<Store, WorkbenchError> {
        self.ensure_existing_profile_upgraded()?;
        let path = self.profile_path()?;
        Store::open_readonly(&path).map_err(|e| WorkbenchError::new("store_error", e.to_string()))
    }

    /// Opens an independent writable handle after running the single backed-up
    /// upgrade gate (creating the profile if absent). The returned handle
    /// refuses workbench schema upgrades.
    pub(crate) fn open_writable_upgraded(&self) -> Result<Store, WorkbenchError> {
        self.with_store(|_| Ok(()))?;
        let path = self.profile_path()?;
        let mut store = Store::open_existing(&path)
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        store.refuse_workbench_upgrades();
        Ok(store)
    }

    /// Only the native observer of an already claimed process uses this path.
    /// Shutdown refuses new requests, but must retain that process's receipts.
    /// Never lazily creates profile state or accepts an IPC method here.
    fn with_run_receipt<T>(
        &self,
        body: impl FnOnce(&Store) -> Result<T, WorkbenchError>,
    ) -> Result<T, WorkbenchError> {
        let guard = crate::supervisor::lock_or_recover(&self.0.store);
        let store = guard.as_ref().ok_or_else(|| {
            WorkbenchError::new("store_error", "No open task store owns this process.")
        })?;
        body(store)
    }

    /// Best-effort, non-blocking idle trim of the already-open workbench SQLite
    /// connection (`PRAGMA shrink_memory; PRAGMA wal_checkpoint(PASSIVE);`).
    pub(crate) fn trim_idle(&self) -> bool {
        let Ok(guard) = self.0.store.try_lock() else {
            return false;
        };
        let Some(store) = guard.as_ref() else {
            return false;
        };
        store
            .connection()
            .execute_batch("PRAGMA shrink_memory; PRAGMA wal_checkpoint(PASSIVE);")
            .is_ok()
    }

    pub(crate) fn request(&self, method: &str, input: &str) -> Result<Value, WorkbenchError> {
        self.check_open()?;
        if input.len() > MAX_INPUT || method.len() > 64 {
            return Err(WorkbenchError::new(
                "invalid_input",
                "Task request exceeds the size limit.",
            ));
        }
        if method.starts_with("notifications.native.") {
            return notifications::native_request(self, method, input);
        }
        if matches!(
            method,
            "notifications.claim"
                | "notifications.finish"
                | "notifications.activate"
                | "decisions.create"
                | "decisions.claim"
                | "decisions.resolve"
                // A CI result is the host watcher's observation of GitHub
                // (`ci_watch`) or of a local CI run (`ci_local`). Through
                // this path a renderer could write a "your branch passed CI"
                // notice that GitHub never sent, and have it delivered
                // natively as if GitPulse had checked.
                | "signals.record"
                // Preparation goes through `runs.prepare_terminal` /
                // `runs.prepare_managed`, which observe the checkout and name
                // the user's limit. The raw method would take a renderer's
                // word for both.
                | "runs.prepare"
                | "runs.started"
                | "runs.finish"
                | "runs.reconcile"
                | "runs.protocol"
                | "runs.bind_thread"
                | "runs.managed.prepare"
                | "runs.managed.activate"
                // A relink names a checkout the host resolves itself, through
                // `cmd_workbench_relink_repository`. The raw method would take
                // a renderer's word for which directory a repository is.
                | "repositories.relink"
                | "queue.enqueue"
                | "queue.verify"
                | "github_sync.observe"
                | "outbox.claim"
                | "outbox.sweep_restart"
                | "outbox.mark_unknown"
                | "outbox.preflight"
                | "outbox.complete"
                | "outbox.fail"
        ) {
            return Err(WorkbenchError::new(
                "host_only",
                "Delivery and provider callback records are owned by their host coordinators.",
            ));
        }
        if method == "runs.prepare_terminal" {
            return terminal_launch::prepare(self, input);
        }
        if method == "queue.enqueue_host" {
            return queue_driver::enqueue_host(self, input);
        }
        if method == "queue.verify_combined" {
            return queue_driver::verify_combined(self, input);
        }
        if method == "github_sync.poll" {
            return github_sync::poll(self, input);
        }
        if method == "outbox.deliver" {
            return github_sync::deliver(self, input);
        }
        if method == "runs.prepare_managed" {
            return terminal_launch::prepare_managed(self, input);
        }
        if method == "runs.launch_managed" {
            return managed_run::launch(self, input);
        }
        if method == "runs.stop_managed" {
            return managed_run::stop(self, input);
        }
        if method == "runs.claim" {
            return terminal_launch::claim(self, input);
        }
        if method == "runs.bind_terminal_thread" {
            return terminal_launch::bind_terminal_thread(self, input);
        }
        if method == "runs.cancel" {
            return terminal_launch::cancel(self, input);
        }
        if method == "runs.release" {
            return reconcile::release(self, input);
        }
        if method == "runs.checkout_identity" {
            return terminal_launch::checkout_identity(input);
        }
        if method == "runs.conversation" {
            return conversation::find(self, input);
        }
        // A person's confirmed message to the agent behind an attempt. The
        // preview and the send are one method so the route a send takes is
        // decided in one place (`send_to_agent`), never re-derived by a caller.
        if method == "runs.send_to_agent" {
            return send_to_agent::send(self, input);
        }
        // The board's Merge: the merge `gitpulse_merge_tasks` runs, not a
        // second implementation of it. It is a sequence of store writes, so
        // it is a host method rather than a raw store one.
        if method == "items.merge" {
            return self.with_store(|store| intake::merge_request(store, input));
        }
        // Verification is Manvi's: these only name the work to judge and read
        // the verdict back. Completing a task never needs them (the gate reads
        // the stored record), so a down sidecar cannot block or fake a verdict.
        if method == "verifications.start" {
            let params = verification_gate::start_params(input)?;
            return self.worker_call_current("work.verify.task", params);
        }
        if method == "verifications.get" {
            let params = verification_gate::get_params(input)?;
            return self.worker_call_current("work.verify.get", params);
        }
        // What the card shows (read from the store, so it works with the
        // sidecar down) and its Verify action. Both use a connection of their
        // own: Verify waits on the sidecar and must not hold the board's.
        if method == "verifications.board" {
            let parsed: Value = serde_json::from_str(input)
                .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
            let ids: Vec<String> = parsed["ids"]
                .as_array()
                .ok_or_else(|| WorkbenchError::new("invalid_input", "ids is required."))?
                .iter()
                .map(|id| id.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| WorkbenchError::new("invalid_input", "ids are strings."))?;
            // Read-only: a view the board takes on every refresh runs no DDL
            // and can never contend for the profile's write lock, after the
            // single backed-up upgrade gate has run if the profile exists.
            let store = self.open_readonly_upgraded()?;
            return verification_driver::status_batch(
                &store,
                &verification_driver::HostBackend(self.clone()),
                &ids,
            );
        }
        // Each card's parent and subtask progress. The card list omits links,
        // so this is the one read over them; like the verdict read above it
        // opens read-only, so a view the board takes on every refresh commits
        // nothing and cannot contend for the profile's write lock.
        if method == "items.lineage" {
            let store = self.open_readonly_upgraded()?;
            return lineage::read(&store, input);
        }
        if method == "verifications.status" || method == "verifications.run" {
            let parsed: Value = serde_json::from_str(input)
                .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
            let id = parsed["id"].as_str().unwrap_or_default();
            if id.is_empty() || id.len() > 128 {
                return Err(WorkbenchError::new(
                    "invalid_input",
                    "A task id is required.",
                ));
            }
            // The status read is polled while a verification runs. A
            // read-write open commits (it re-applies the schema), and each
            // commit woke every open surface as a change, so it reads only.
            let store = if method == "verifications.status" {
                self.open_readonly_upgraded()?
            } else {
                self.open_writable_upgraded()?
            };
            let backend = verification_driver::HostBackend(self.clone());
            return if method == "verifications.status" {
                verification_driver::status(&store, &backend, id)
            } else {
                let base = match &parsed["base"] {
                    Value::Null => None,
                    Value::String(base) => Some(base.as_str()),
                    _ => {
                        return Err(WorkbenchError::new(
                            "invalid_input",
                            "A verification base must be a commit id.",
                        ))
                    }
                };
                verification_driver::run_now(&store, &backend, id, base)
            };
        }
        // Manvi proposes; these only start, read or stop a scan, and file or
        // apply what a person accepted. A sidecar that is down is the caller's
        // error to see, never an empty scan.
        if method == "scans.start" {
            let params = intake::scan_start_params(input)?;
            return self.worker_call_current("work.scan.gaps", params);
        }
        if method == "scans.get" {
            let params = intake::scan_ref_params(input)?;
            return self.worker_call_current("work.scan.get", params);
        }
        if method == "scans.cancel" {
            let params = intake::scan_ref_params(input)?;
            return self.worker_call_current("work.scan.cancel", params);
        }
        if method == "proposals.file" {
            return self.with_store(|store| intake::file_proposal(store, input));
        }
        if method == "proposals.apply" {
            return self.with_store(|store| intake::apply_refinement(store, input));
        }
        // Refinement is grounded in the repository's code index, so Manvi is
        // told which root: the host's resolution of the open repository, never
        // the sidecar's working directory.
        if method == "enhancements.refine" {
            let (root, rest) = intake::refine_split(input)?;
            let HostControl {
                mut params,
                selection,
            } = generation_input(method, &rest)?;
            params["repo_root"] = json!(root);
            return self.worker_call("work.enhancements.refine", params, selection);
        }
        // Which tasks to start next is Manvi's ranking of the open board; this
        // only names the ask. It reads and never writes the board.
        if method == "tasks.suggest" {
            let params = suggest::params(input)?;
            return self.worker_call_current("work.tasks.suggest", params);
        }
        // A reviewable priority proposal. Manvi reads the board and returns
        // the diff; this does not write. Accepted rows go through items.put.
        if method == "tasks.organize" {
            let params = organize::params(input)?;
            return self.worker_call_current("work.tasks.organize", params);
        }
        if matches!(
            method,
            "enhancements.generate"
                | "enhancements.configuration"
                | "enhancements.wake"
                | "enhancements.worker"
        ) {
            let HostControl { params, selection } = generation_input(method, input)?;
            // On-device generation does not come through here. The Apple engine
            // runs the model on the calling thread via
            // `cmd_apple_intelligence_draft` and publishes the result with
            // `enhancements.complete`, so an Apple proposal never reaches
            // `enhancements.generate` — that transition hands a proposal to an
            // external worker and takes a lease against it, and there is no
            // external worker for the on-device path. Everything that arrives
            // here is genuinely destined for the sidecar.
            return self.worker_call(&format!("work.{method}"), params, selection);
        }
        let result = if method == "items.put" {
            self.with_store(|store| put_item_with_provenance(store, input))
        } else {
            self.with_store(|store| query(store, method, input))
        };
        // When `runs.get` or `runs.list` observes a managed run that Manvi has
        // moved to `ready` with a `provider_thread_id`, refresh `peers.json` so
        // A2A callers learn its real `provider_session_id` without waiting.
        if let Ok(ref payload) = result {
            if method == "runs.get" {
                let item = &payload["item"];
                if item["kind"] == "managed"
                    && matches!(item["state"].as_str(), Some("starting" | "running"))
                    && item["provider_thread_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                {
                    let _ = managed_run::sync_peer_from_run_item(item, None, None);
                }
            } else if method == "runs.list" {
                if let Some(items) = payload["items"].as_array() {
                    for item in items {
                        if item["kind"] == "managed"
                            && matches!(item["state"].as_str(), Some("starting" | "running"))
                            && item["provider_thread_id"]
                                .as_str()
                                .is_some_and(|s| !s.is_empty())
                        {
                            let _ = managed_run::sync_peer_from_run_item(item, None, None);
                        }
                    }
                }
            }
        }
        // An inbox read, dismiss or snooze, or answering the agent's request in
        // the inspector, may resolve a banner still on screen; the wake lets
        // the coordinator withdraw it now rather than on its next timer, which
        // a disabled profile does not have.
        if result.is_ok()
            && matches!(
                method,
                "notifications.settings.put" | "attention.update" | "decisions.decide"
            )
        {
            if let Some(notifications) = self.0.notifications.get() {
                notifications.wake();
            }
        }
        result
    }

    /// Asks the native notification coordinator to look for new notices now
    /// instead of on its next five-second pass. For host writers that go
    /// around [`Self::request`], which does this for the inbox writes it makes.
    pub(crate) fn wake_notifications(&self) {
        if let Some(notifications) = self.0.notifications.get() {
            notifications.wake();
        }
    }

    /// A call that names a model selection (or the default one): the worker is
    /// rebuilt when the selection's fingerprint differs from the live one.
    fn worker_call(
        &self,
        method: &str,
        params: Value,
        selection: Option<crate::harness::sidecar::ModelSelection>,
    ) -> Result<Value, WorkbenchError> {
        let worker = self.worker(selection)?;
        self.call_worker(worker, method, params)
    }

    /// The Manvi route for GitPulse's own AI features: `work.assist.complete`
    /// on the SAME profile worker (and fingerprint) task enhancements use for
    /// this selection, so explaining a commit never retires a live enhancement
    /// worker. Manvi serves the op on a lane of its own. The selection is
    /// Manvi's own choice (`manvi use`), cloud or local.
    pub(crate) fn assist_route(
        &self,
        selection: crate::harness::sidecar::ModelSelection,
    ) -> crate::ai::ManviRoute {
        use crate::harness::sidecar::ModelSelection;
        let (model, provider, destination) = match &selection {
            ModelSelection::Claude { model } => (
                model.clone(),
                "anthropic",
                "Claude API via Manvi".to_string(),
            ),
            ModelSelection::Local { base_url, model } => (
                model.clone(),
                "local",
                format!("Local model via Manvi ({base_url})"),
            ),
        };
        let state = self.clone();
        crate::ai::ManviRoute {
            model,
            provider,
            destination,
            complete: std::sync::Arc::new(move |params| {
                let answer = state.worker(Some(selection.clone())).and_then(|worker| {
                    let answer = state.call_worker(
                        Arc::clone(&worker),
                        crate::ai::OP_ASSIST_COMPLETE,
                        params,
                    );
                    if let Err(error) = &answer {
                        state.on_assist_failure(&worker, &error.code);
                    }
                    answer
                });
                answer.map_err(|e| crate::ai::ManviError {
                    code: e.code,
                    message: e.message,
                })
            }),
        }
    }

    /// A Claude worker got its key at spawn and keeps it, so once Anthropic
    /// refuses that key (`E_PROVIDER_AUTH`) every later call through it would
    /// be refused too, even after the person fixed their account in
    /// `~/.anthropic-accounts`, which nothing in GitPulse hears about. The
    /// worker is stopped, and the next call starts one with the credential as
    /// it is then.
    ///
    /// Only the worker that was refused, and only while it is still the live
    /// Claude worker: one started since (after a key save) is not this call's
    /// to stop, and a local model's refusal is not about the Claude key. A
    /// worker hosting a managed run is kept, because a stdio child takes its
    /// runs with it and a run never had this key (Manvi withholds it from what
    /// it starts); the first refusal after the runs end stops it. A worker too
    /// busy to say what it hosts is kept for the same reason.
    fn on_assist_failure(
        &self,
        refused_by: &Arc<crate::harness::sidecar::ProfileConnection>,
        code: &str,
    ) {
        if code != crate::ai::MANVI_PROVIDER_AUTH {
            return;
        }
        let refused = {
            let mut guard = crate::supervisor::lock_or_recover(&self.0.worker);
            let live_and_claude = matches!(
                guard.as_ref(),
                Some((Some(crate::harness::sidecar::ModelSelection::Claude { .. }), live))
                    if Arc::ptr_eq(live, refused_by)
            );
            // The slot is taken while `refused_by` is checked, as `worker()`
            // retires a previous worker under the same lock.
            if live_and_claude && refused_by.hosted_runs().is_some_and(|runs| runs.is_empty()) {
                guard.take()
            } else {
                None
            }
        };
        if let Some((_, worker)) = refused {
            if !worker.retire() {
                log::warn!(target: "workbench", "refused Claude worker retire could not acquire the active request; it stops when that request ends");
            }
        }
    }

    /// Whether the worker for `selection` serves `work.assist.complete`
    /// (its handshake lists the op). Builds that worker, which is the one the
    /// call would use anyway. An error is the worker not starting (Manvi not
    /// installed, a credential problem), never "the op is missing".
    pub(crate) fn assist_served(
        &self,
        selection: &crate::harness::sidecar::ModelSelection,
    ) -> Result<bool, WorkbenchError> {
        let worker = self.worker(Some(selection.clone()))?;
        let (_, hello) = worker
            .handshake()
            .map_err(|error| worker_error(&self.profile_label(), error))?;
        Ok(crate::harness::sidecar::serves(
            &hello,
            crate::ai::OP_ASSIST_COMPLETE,
        ))
    }

    /// Stops the live profile worker whatever it was spawned with, so the next
    /// call spawns one for Manvi's choice as it is now. Called after the model
    /// choice is written.
    pub(crate) fn retire_worker(&self) {
        let previous = crate::supervisor::lock_or_recover(&self.0.worker).take();
        if let Some((_, worker)) = previous {
            if !worker.retire() {
                log::warn!(target: "workbench", "profile worker retire could not acquire the active request; it stops when that request ends");
            }
        }
    }

    /// A call that has no model of its own (verify, scan, suggest, managed run
    /// control): it uses whatever worker is live, whatever its fingerprint, and
    /// builds the default one only when none is. Going through [`Self::worker`]
    /// with `None` instead would retire a model-selected enhancement worker
    /// mid-run just to ask a question that does not use the model.
    fn worker_call_current(&self, method: &str, params: Value) -> Result<Value, WorkbenchError> {
        let worker = self.current_worker()?;
        self.call_worker(worker, method, params)
    }

    fn current_worker(
        &self,
    ) -> Result<Arc<crate::harness::sidecar::ProfileConnection>, WorkbenchError> {
        self.check_open()?;
        let live = {
            let guard = crate::supervisor::lock_or_recover(&self.0.worker);
            guard.as_ref().map(|(_, worker)| Arc::clone(worker))
        };
        match live {
            Some(worker) => Ok(worker),
            None => self.worker(None),
        }
    }

    fn call_worker(
        &self,
        worker: Arc<crate::harness::sidecar::ProfileConnection>,
        method: &str,
        params: Value,
    ) -> Result<Value, WorkbenchError> {
        // Initialization is lazy and can overlap shutdown; never spawn after it.
        if let Err(error) = self.check_open() {
            worker.shutdown();
            return Err(error);
        }
        worker
            .call(method, params)
            .map_err(|error| worker_error(&self.profile_label(), error))
    }

    /// What the profile worker's harness declared at handshake.
    ///
    /// Spawns it if none is running, which a managed launch was about to do
    /// anyway. Used to decide whether this build can drive a provider *before*
    /// an attempt is stored and the repository's run capacity is taken.
    ///
    /// Reuses a live worker whatever its model fingerprint. A handshake
    /// describes the *binary* — its protocol, ops and adapter set — and none of
    /// that moves with a model selection, so going through [`Self::worker`]
    /// with `None` would retire a perfectly good enhancement worker mid-flight
    /// to learn something it had already told us.
    fn worker_handshake(&self) -> Result<crate::harness::protocol::HelloResult, WorkbenchError> {
        let worker = self.current_worker()?;
        if let Err(error) = self.check_open() {
            worker.shutdown();
            return Err(error);
        }
        worker
            .handshake()
            .map(|(_, hello)| hello)
            .map_err(|error| worker_error(&self.profile_label(), error))
    }

    /// Resolves (building if needed) the profile worker for a model selection.
    /// One owner for the fingerprint-and-rebuild dance, so a second caller
    /// cannot grow a slightly different copy of it.
    fn worker(
        &self,
        selection: Option<crate::harness::sidecar::ModelSelection>,
    ) -> Result<Arc<crate::harness::sidecar::ProfileConnection>, WorkbenchError> {
        self.check_open()?;
        let path = self.profile_path()?;
        let fingerprint: WorkerFingerprint = selection.clone();
        let worker = {
            let mut guard = crate::supervisor::lock_or_recover(&self.0.worker);
            let rebuild = match guard.as_ref() {
                Some((fp, _)) => *fp != fingerprint,
                None => true,
            };
            if rebuild {
                if let Some((_, previous)) = guard.take() {
                    if !previous.retire() {
                        log::warn!(target: "workbench", "profile worker retire could not acquire the active request; prior generation may remain unresolved");
                    }
                }
                // Only the app's own profile hosts its agent runtime outside
                // this process (and only when the person chose that); a state
                // with a test-supplied profile never reads the machine's
                // settings, like its run limit.
                let hosting = if self.0.path.is_none() {
                    crate::harness::hosted::HostPlan::from_settings()
                } else {
                    None
                };
                let connection = crate::harness::sidecar::ProfileConnection::new_hosting(
                    path.clone(),
                    selection,
                    hosting,
                )
                .map_err(|error| worker_error(&path, error))?;
                let connection = Arc::new(connection);
                reconcile::watch_lost_runs(self, &connection);
                *guard = Some((fingerprint, connection));
            }
            Arc::clone(&guard.as_ref().expect("worker slot just ensured").1)
        };
        Ok(worker)
    }

    fn register(
        &self,
        repo_path: &str,
        id: &str,
        request_id: &str,
    ) -> Result<Value, WorkbenchError> {
        self.check_open()?;
        let local = intake::resolve(repo_path)?;
        self.with_store(|store| intake::register(store, &local, id, request_id))
    }

    fn relink(
        &self,
        repository_id: &str,
        expected_revision: i64,
        repo_path: &str,
        request_id: &str,
    ) -> Result<Value, WorkbenchError> {
        self.check_open()?;
        let local = intake::resolve(repo_path)?;
        self.with_store(|store| {
            intake::relink(store, &local, repository_id, expected_revision, request_id)
        })
    }
}

/// The board's own read path, for tests in other modules that must prove a
/// task reached what the board renders rather than merely that a write passed.
#[cfg(test)]
impl WorkbenchState {
    pub(crate) fn for_profile(path: &std::path::Path) -> Self {
        Self(Arc::new(Inner {
            path: Some(path.to_path_buf()),
            ..Inner::default()
        }))
    }
    pub(crate) fn board_register(
        &self,
        repo_path: &str,
        id: &str,
        request_id: &str,
    ) -> Result<Value, WorkbenchError> {
        self.register(repo_path, id, request_id)
    }
    pub(crate) fn board_request(&self, method: &str, input: &str) -> Result<Value, WorkbenchError> {
        self.request(method, input)
    }
}

/// `provider` absent means a local server, which is every selection written
/// before Claude could be chosen.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelSelectionInput {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    model: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationInput {
    id: String,
    request_id: String,
    expected_revision: u64,
    #[serde(default)]
    model: Option<ModelSelectionInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigurationInput {
    #[serde(default)]
    model: Option<ModelSelectionInput>,
}

#[derive(Debug)]
struct HostControl {
    params: Value,
    selection: Option<crate::harness::sidecar::ModelSelection>,
}

fn parse_model_selection(
    input: Option<ModelSelectionInput>,
) -> Result<Option<crate::harness::sidecar::ModelSelection>, WorkbenchError> {
    let Some(input) = input else {
        return Ok(None);
    };
    let invalid = |message: &str| WorkbenchError::new("invalid_input", message);
    if input.model.is_empty() || input.model.len() > MAX_MODEL_ID {
        return Err(invalid("Model id is empty or exceeds the size limit."));
    }
    if input
        .model
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || b >= 0x80)
    {
        return Err(invalid("Model id contains spaces or control characters."));
    }
    match input.provider.as_deref() {
        None | Some("local") => {
            let base_url = input.base_url.unwrap_or_default();
            if base_url.is_empty() || base_url.len() > MAX_MODEL_BASE_URL {
                return Err(invalid(
                    "A local model selection requires a base_url within the size limit.",
                ));
            }
            let endpoint = crate::ai::http::parse_base_url(&base_url)
                .map_err(|e| WorkbenchError::new("invalid_input", e))?;
            Ok(Some(crate::harness::sidecar::ModelSelection::Local {
                base_url: endpoint.base_url(),
                model: input.model,
            }))
        }
        // Claude goes only to Anthropic's own endpoint: a base_url here would be
        // a way to send the saved key somewhere else.
        Some("anthropic") => {
            if input.base_url.is_some() {
                return Err(invalid("A Claude selection takes no base_url."));
            }
            if !input.model.starts_with("claude-") {
                return Err(invalid("A Claude model id starts with `claude-`."));
            }
            Ok(Some(crate::harness::sidecar::ModelSelection::Claude {
                model: input.model,
            }))
        }
        Some(_) => Err(invalid("Model provider must be `local` or `anthropic`.")),
    }
}

fn generation_input(method: &str, input: &str) -> Result<HostControl, WorkbenchError> {
    let invalid = |e: serde_json::Error| WorkbenchError::new("invalid_input", e.to_string());
    if input.len() > 4096 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Generation request exceeds its 4 KiB limit.",
        ));
    }
    // Serde can deserialize a struct from a positional JSON array. Host control
    // requests are objects only; refuse arrays before any profile or process I/O.
    if !input.trim_start().starts_with('{') {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Host control requests must be JSON objects.",
        ));
    }
    if matches!(
        method,
        "enhancements.configuration" | "enhancements.wake" | "enhancements.worker"
    ) {
        let parsed: ConfigurationInput = serde_json::from_str(input).map_err(invalid)?;
        let selection = parse_model_selection(parsed.model)?;
        return Ok(HostControl {
            // Manvi's host methods take an empty object; selection is spawn-only.
            params: json!({}),
            selection,
        });
    }
    let parsed: GenerationInput = serde_json::from_str(input).map_err(invalid)?;
    if !is_record_id(&parsed.id)
        || !is_record_id(&parsed.request_id)
        || parsed.expected_revision == 0
        || parsed.expected_revision > 9_007_199_254_740_991
    {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Generation requires valid task identities and a positive exact revision.",
        ));
    }
    let selection = parse_model_selection(parsed.model)?;
    Ok(HostControl {
        params: json!({
            "id": parsed.id,
            "request_id": parsed.request_id,
            "expected_revision": parsed.expected_revision,
        }),
        selection,
    })
}

/// The Diagnostics name of one profile's upgrade. Per profile, because the
/// record is process-global: a profile that opened cleanly must not clear the
/// failure of another that did not.
fn profile_upgrade_subsystem(profile: &Path) -> String {
    format!("workbench profile upgrade ({})", profile.display())
}

/// Brings the profile this host owns to the current schema, and says so
/// loudly when it cannot: the error goes to the caller, the log and the
/// Diagnostics list, never into a silent fallback to a profile of the wrong
/// shape.
fn upgrade_owned_profile(store: &Store, profile: &Path) -> Result<(), WorkbenchError> {
    let subsystem = profile_upgrade_subsystem(profile);
    match store.upgrade_workbench_profile() {
        Ok(report) => {
            crate::supervisor::note_recovered(&subsystem);
            if let Some(backup) = report.backup {
                log::info!(target: "workbench", "profile upgraded from schema {} to {}; backup at {backup}", report.from, report.to);
            }
            Ok(())
        }
        Err(error) => {
            let reason = format!("{}: {}", error.code, error.message);
            log::error!(target: "workbench", "profile upgrade failed: {reason}");
            crate::supervisor::note_degraded(&subsystem, &reason);
            Err(error.into())
        }
    }
}

/// What a person is told when Manvi's worker refuses because the profile has
/// not been upgraded: the host owns that step, so the way out is to let it.
const SCHEMA_UPGRADE_REQUIRED: &str = "The task profile is on an older schema and Manvi's worker does not upgrade a shared profile. Waylode upgrades it, after a backup, the first time it opens the profile: restart Waylode, and see Diagnostics if it reports the upgrade failed.";

fn worker_error(profile: &Path, error: crate::harness::HarnessError) -> WorkbenchError {
    match error {
        crate::harness::HarnessError::Refused(error) if error.code == "schema_upgrade_required" => {
            crate::supervisor::note_degraded(
                &profile_upgrade_subsystem(profile),
                &format!("the profile worker refused: {}", error.message),
            );
            WorkbenchError::new(
                "schema_upgrade_required",
                format!("{SCHEMA_UPGRADE_REQUIRED} ({})", error.message),
            )
        }
        crate::harness::HarnessError::Refused(error) => {
            WorkbenchError::new(&error.code, error.message)
        }
        crate::harness::HarnessError::Busy(message) => WorkbenchError::new("busy", message),
        crate::harness::HarnessError::NotInstalled(message) => {
            WorkbenchError::new("not_installed", message)
        }
        crate::harness::HarnessError::Timeout(message) => WorkbenchError::new("timeout", message),
        crate::harness::HarnessError::Unavailable(message) => {
            WorkbenchError::new("unavailable", message)
        }
        crate::harness::HarnessError::Protocol(message) => {
            WorkbenchError::new("protocol_error", message)
        }
    }
}

pub(super) fn query(store: &Store, method: &str, input: &str) -> Result<Value, WorkbenchError> {
    let response = store.workbench_request(method, input)?;
    serde_json::from_str(&response)
        .map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))
}

const EXTERNAL_PROVENANCE_KEYS: [&str; 4] = [
    "source_tracker",
    "external_key",
    "external_id",
    "external_url",
];

fn validate_provenance_field(key: &str, raw: &str) -> Result<String, WorkbenchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} must be a non-empty string or null."),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} must not contain control characters."),
        ));
    }
    if key == "external_url" {
        return crate::task_source::validate_safe_https_url(trimmed)
            .map_err(|e| WorkbenchError::new("invalid_input", format!("external_url: {e}")));
    }
    let max_chars = match key {
        "source_tracker" => 64,
        _ => 128,
    };
    if trimmed.chars().count() > max_chars {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} exceeds maximum length of {max_chars} characters."),
        ));
    }
    Ok(trimmed.to_owned())
}

fn read_item_provenance(store: &Store, id: &str) -> Result<[Option<String>; 4], WorkbenchError> {
    use rusqlite::OptionalExtension;
    let body: Option<String> = store
        .connection()
        .query_row("SELECT body FROM work_items WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    let mut prior: [Option<String>; 4] = Default::default();
    let Some(body) = body else {
        return Ok(prior);
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&body) else {
        return Ok(prior);
    };
    for (idx, key) in EXTERNAL_PROVENANCE_KEYS.iter().enumerate() {
        if let Some(val) = map.get(*key).and_then(Value::as_str) {
            prior[idx] = Some(val.to_owned());
        }
    }
    Ok(prior)
}

/// Runs `items.put` against `dc-store` while preserving and persisting optional
/// structured external provenance (`source_tracker`, `external_key`,
/// `external_id`, `external_url`) in `work_items.body`.
///
/// `dc-store` validates `items.put` keys strictly and rejects unknown keys, so
/// provenance fields are validated and stripped before forwarding to `dc-store`,
/// then merged into `work_items.body` via SQLite `json_patch`. Omitted keys
/// preserve existing provenance on updates; explicit `null` clears a key.
pub(super) fn put_item_with_provenance(
    store: &Store,
    input: &str,
) -> Result<Value, WorkbenchError> {
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(input) else {
        return query(store, "items.put", input);
    };
    let mut updates: [Option<Option<String>>; 4] = Default::default();
    let mut saw_explicit = false;
    for (idx, key) in EXTERNAL_PROVENANCE_KEYS.iter().enumerate() {
        if let Some(val) = obj.remove(*key) {
            saw_explicit = true;
            match val {
                Value::Null => updates[idx] = Some(None),
                Value::String(s) => {
                    updates[idx] = Some(Some(validate_provenance_field(key, &s)?));
                }
                _ => {
                    return Err(WorkbenchError::new(
                        "invalid_input",
                        format!("{key} must be a string or null."),
                    ));
                }
            }
        }
    }

    let prior = match obj.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => read_item_provenance(store, id)?,
        _ => Default::default(),
    };

    let stripped = Value::Object(obj).to_string();
    let mut result = query(store, "items.put", &stripped)?;

    let mut merged: [Option<String>; 4] = Default::default();
    for idx in 0..EXTERNAL_PROVENANCE_KEYS.len() {
        merged[idx] = match &updates[idx] {
            Some(explicit) => explicit.clone(),
            None => prior[idx].clone(),
        };
    }

    let has_any_provenance = merged.iter().any(Option::is_some);
    let had_prior = prior.iter().any(Option::is_some);
    if has_any_provenance || (saw_explicit && had_prior) {
        if let Some(item_id) = result["item"]["id"].as_str().map(str::to_owned) {
            let mut patch = serde_json::Map::new();
            for (idx, key) in EXTERNAL_PROVENANCE_KEYS.iter().enumerate() {
                let value = match &merged[idx] {
                    Some(v) => Value::String(v.clone()),
                    None => Value::Null,
                };
                patch.insert((*key).to_owned(), value);
            }
            let patch_json = Value::Object(patch).to_string();
            store
                .connection()
                .execute(
                    "UPDATE work_items SET body = json_patch(body, ?2) WHERE id = ?1",
                    rusqlite::params![item_id, patch_json],
                )
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

            if let Some(item_obj) = result.get_mut("item").and_then(Value::as_object_mut) {
                for (idx, key) in EXTERNAL_PROVENANCE_KEYS.iter().enumerate() {
                    match &merged[idx] {
                        Some(v) => {
                            item_obj.insert((*key).to_owned(), Value::String(v.clone()));
                        }
                        None => {
                            item_obj.remove(*key);
                        }
                    }
                }
            }
        }
    }

    Ok(result)
}

#[cfg(feature = "gui")]
fn announce<R: tauri::Runtime>(app: &tauri::AppHandle<R>, response: &Value) {
    if let Some(sequence) = response["sequence"].as_u64() {
        // The durable event is already committed. A lost wake-up is repaired by
        // reload/focus; returning a write failure here would invite duplication.
        if let Err(error) = app.emit("workbench-changed", json!({"sequence":sequence})) {
            log::warn!(target: "workbench", "change notification failed: {error}");
        }
    }
}

#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_workbench_launch_terminal(
    state: State<'_, WorkbenchState>,
    terminals: State<'_, crate::terminal::TerminalSessions>,
    app: tauri::AppHandle,
    input: String,
    on_output: crate::terminal::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, WorkbenchError> {
    let launch = terminal_run::parse(&input)?;
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let terminals = terminals.inner().clone();
    let output = crate::terminal::OutputSink::channel(on_output);
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        terminal_run::spawn(&app, &terminals, &state, launch, output)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))?
}

#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_workbench_request(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    method: String,
    input: String,
) -> Result<String, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.request(&method, &input)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce(&app, &response);
    Ok(response.to_string())
}

#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_workbench_register_repository(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repo_path: String,
    id: String,
    request_id: String,
) -> Result<String, WorkbenchError> {
    if repo_path.len() > 16_384 || id.len() > 128 || request_id.len() > 128 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Repository request exceeds the size limit.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.register(&repo_path, &id, &request_id)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce(&app, &response);
    Ok(response.to_string())
}

/// Point a registered repository at the checkout it now lives in, after a
/// move or a re-clone. The host resolves `repo_path` to its git identity; the
/// store keeps the repository's id, so its tasks and their history stay put.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_workbench_relink_repository(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repository_id: String,
    expected_revision: i64,
    repo_path: String,
    request_id: String,
) -> Result<String, WorkbenchError> {
    if repo_path.len() > 16_384 || repository_id.len() > 128 || request_id.len() > 128 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Repository request exceeds the size limit.",
        ));
    }
    if expected_revision < 1 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Only a registered repository can be relinked.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.relink(&repository_id, expected_revision, &repo_path, &request_id)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce(&app, &response);
    Ok(response.to_string())
}

#[derive(Debug, Serialize)]
pub struct InboxDecomposeSubtask {
    pub item_id: String,
    pub title: String,
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct InboxDecomposeReceipt {
    pub ok: bool,
    pub item_id: String,
    pub thread_key: String,
    pub subtasks: Vec<InboxDecomposeSubtask>,
    pub inbox_message: crate::engine::agent_bus::AgentBusMessage,
}

#[cfg(feature = "gui")]
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_inbox_decompose_task(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repo_path: String,
    title: String,
    description: Option<String>,
    subtasks: Vec<String>,
    assign_agent: Option<String>,
    branch: Option<String>,
) -> Result<InboxDecomposeReceipt, WorkbenchError> {
    if repo_path.len() > 16_384 || title.trim().is_empty() || subtasks.len() > 32 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Task decomposition request is empty or exceeds bounds.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let (parent_res, receipt) = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.with_store(|store| {
            let now_suffix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                % 100_000;
            let base_slug = crate::tasks::file_tasks::slugify(&title);
            let key = format!("gp-{base_slug}-{now_suffix}");
            let parent_task = intake::ExternalTask {
                key: key.clone(),
                title: title.clone(),
                description: description.clone().unwrap_or_default(),
                status: Some("in_progress".to_string()),
                priority: Some(2),
                severity: None,
                kind: Some("task".to_string()),
                owner: assign_agent.clone(),
                due: None,
                labels: Vec::new(),
                acceptance_criteria: Vec::new(),
                planned_files: Vec::new(),
                repositories: Vec::new(),
                logs: None,
                parent: None,
            };
            let parent_res = intake::add_task(store, &repo_path, parent_task, false, &[])?;
            let parent_id = parent_res
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or(&key)
                .to_string();

            let mut created_subtasks = Vec::new();
            let mut sibling_ids = Vec::new();
            let clean_subs: Vec<String> = subtasks
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            for (idx, sub_title) in clean_subs.iter().enumerate() {
                let sub_key = format!("{key}-sub-{}", idx + 1);
                let sub_task = intake::ExternalTask {
                    key: sub_key.clone(),
                    title: sub_title.clone(),
                    description: String::new(),
                    status: Some("ready".to_string()),
                    priority: Some(2),
                    severity: None,
                    kind: Some("subtask".to_string()),
                    owner: assign_agent.clone(),
                    due: None,
                    labels: Vec::new(),
                    acceptance_criteria: Vec::new(),
                    planned_files: Vec::new(),
                    repositories: Vec::new(),
                    logs: None,
                    parent: Some(parent_id.clone()),
                };
                let sub_res = intake::add_task(store, &repo_path, sub_task, false, &sibling_ids)?;
                let sub_item_id = sub_res
                    .get("item_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&sub_key)
                    .to_string();
                sibling_ids.push(sub_item_id.clone());
                created_subtasks.push(InboxDecomposeSubtask {
                    item_id: sub_item_id,
                    title: sub_title.clone(),
                    status: sub_res
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("ready")
                        .to_string(),
                });
            }

            let thread_key = format!("task-{parent_id}");
            let handoff_payload = json!({
                "ask_type": "do",
                "title": format!("Task Breakdown: {title}"),
                "task_id": parent_id,
                "steps": clean_subs,
                "summary": description.unwrap_or_default(),
            });
            let bus_msg = crate::engine::agent_bus::post_thread_message(
                &repo_path,
                crate::engine::agent_bus::MessageOrigin::Person,
                "developer",
                assign_agent.as_deref(),
                Some(&thread_key),
                "ask",
                &handoff_payload.to_string(),
                branch.as_deref(),
            )
            .map_err(|e| WorkbenchError::new("bus_error", e.into_message()))?;

            let receipt = InboxDecomposeReceipt {
                ok: true,
                item_id: parent_id,
                thread_key,
                subtasks: created_subtasks,
                inbox_message: bus_msg,
            };
            Ok((parent_res, receipt))
        })
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce(&app, &parent_res);
    Ok(receipt)
}

#[cfg(test)]
#[path = "workbench/profile_owner_tests.rs"]
mod profile_owner_tests;

#[cfg(test)]
mod tests {
    use super::{generation_input, worker_error, Inner, WorkbenchState, MAX_IN_FLIGHT, MAX_QUEUED};

    /// The default profile's directory is the Waylode config root; resolving
    /// the path makes it `0700` even when it already exists with the umask's
    /// mode, so the database inside is unreachable to other users.
    #[cfg(unix)]
    #[test]
    fn the_default_profile_directory_is_private() {
        use crate::test_support::env::{bind_env, env_serial};
        use std::os::unix::fs::PermissionsExt;
        let serial = env_serial();
        let home = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial)
            .set("HOME", home.path())
            .remove("XDG_CONFIG_HOME")
            .remove("XDG_CACHE_HOME");
        let config = crate::tool_config::default_config_dir().expect("config dir");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = WorkbenchState(std::sync::Arc::new(Inner::default()));
        let path = state.profile_path().expect("profile path");
        assert_eq!(path.parent(), Some(config.as_path()));
        assert_eq!(
            std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn record_ids_are_plain_tokens_within_their_length_cap() {
        use super::{is_record_id, is_record_id_within, MAX_RECORD_ID_BYTES};
        assert!(is_record_id("run_1-A"));
        assert!(is_record_id(&"a".repeat(MAX_RECORD_ID_BYTES)));
        assert!(!is_record_id(&"a".repeat(MAX_RECORD_ID_BYTES + 1)));
        assert!(!is_record_id(""));
        assert!(!is_record_id("a/b"));
        assert!(!is_record_id("a b"));
        assert!(!is_record_id("é"));
        assert!(is_record_id_within("abc", 3));
        assert!(!is_record_id_within("abcd", 3));
    }
    use crate::procguard::LockedSpawn;
    use serde_json::json;
    use std::sync::Arc;

    fn worker_absent(host: &WorkbenchState) -> bool {
        host.0.worker.lock().unwrap().is_none()
    }

    /// A worker keeps the key it was spawned with, so once Anthropic refuses it
    /// the worker must go: the next call then starts with the credential as it
    /// is now (the live proof is `harness::steward::live_key_tests`).
    ///
    /// Driven through [`WorkbenchState::assist_route`], the path every AI
    /// feature takes, with a registry account (`~/.anthropic-accounts` and a
    /// stand-in `anthropic-account`) so no Keychain is read. The stand-in
    /// Manvi answers each assist call with the code in `answer`, or succeeds
    /// when it is empty, and counts its spawns.
    #[cfg(unix)]
    #[test]
    fn only_a_claude_worker_whose_key_anthropic_refused_is_stopped() {
        use crate::harness::sidecar::{bind_test_binary, test_serial, ModelSelection};
        use crate::test_support::env::{bind_env, env_serial};
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            home.join(crate::harness::anthropic_account::REGISTRY),
            "main\n",
        )
        .unwrap();
        let executable = |path: &std::path::Path, body: &str| {
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        executable(
            &bin.join(crate::harness::anthropic_account::PROGRAM),
            r#"#!/bin/sh
case "$1" in
  which) printf '{"account":"main","source":"default","registry":"r","fallback":null,"workspace":"wrkspc_01Test"}\n' ;;
  exec) while [ "$1" != "--" ]; do shift; done; shift; exec "$@" ;;
  *) exit 2 ;;
esac
"#,
        );
        let answer = dir.path().join("answer");
        let spawns = dir.path().join("spawns");
        let manvi = dir.path().join("manvi");
        executable(
            &manvi,
            &format!(
                r#"#!/bin/sh
promise='"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"],"accepts_credential_fd":1'
if [ "$1" = version ]; then printf '{{%s}}\n' "$promise"; exit 0; fi
echo spawn >> '{spawns}'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) printf '{{"id":"%s","ok":true,"result":{{"protocol":1,"ops":["hello","work.assist.complete","work.runs.managed.prepare","work.runs.managed.stop"],"posture":"host",%s}}}}\n' "$id" "$promise" ;;
    *) code=$(cat '{answer}' 2>/dev/null)
       if [ -n "$code" ]; then printf '{{"id":"%s","ok":false,"error":{{"code":"%s","message":"refused","retryable":false}}}}\n' "$id" "$code"
       else printf '{{"id":"%s","ok":true,"result":{{"ok":true,"provider":"anthropic","model":"m","text":"ok"}}}}\n' "$id"; fi ;;
  esac
done
"#,
                spawns = spawns.display(),
                answer = answer.display(),
            ),
        );
        let _binary = bind_test_binary(&serial, manvi.to_str().unwrap());
        let env = env_serial();
        // The stand-in comes first on PATH, ahead of any real
        // `anthropic-account`, which would read the machine's Keychain.
        let mut path = std::ffi::OsString::from(&bin);
        path.push(":/usr/bin:/bin");
        let _home = bind_env(&env).set("HOME", &home).set("PATH", &path);
        let host = WorkbenchState::for_profile(&dir.path().join("profile.sqlite"));
        let spawned = || {
            std::fs::read_to_string(&spawns)
                .unwrap_or_default()
                .lines()
                .count()
        };
        let call = |selection: &ModelSelection, code: &str| {
            std::fs::write(&answer, code).unwrap();
            (host.assist_route(selection.clone()).complete)(json!({ "user": "u" }))
        };
        let claude = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let local = ModelSelection::Local {
            base_url: "http://127.0.0.1:8000/v1".into(),
            model: "m".into(),
        };

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outage = call(&claude, "E_DEPENDENCY").unwrap_err();
            assert_eq!(outage.code, "E_DEPENDENCY", "{}", outage.message);
            assert!(!worker_absent(&host), "an outage is not a refused key");
            assert_eq!(spawned(), 1);

            // A worker hosting a managed run keeps it: stopping the child
            // would end the run, which never had the key.
            let managed = |op: &str| {
                std::fs::write(&answer, "").unwrap();
                host.worker_call(op, json!({ "id": "run-1" }), Some(claude.clone()))
                    .unwrap_or_else(|e| panic!("{op}: {} {}", e.code, e.message));
            };
            managed("work.runs.managed.prepare");
            call(&claude, crate::ai::MANVI_PROVIDER_AUTH).unwrap_err();
            assert!(
                !worker_absent(&host),
                "a refused key stopped the worker hosting a run"
            );
            managed("work.runs.managed.stop");
            assert_eq!(spawned(), 1);

            let refused = call(&claude, crate::ai::MANVI_PROVIDER_AUTH).unwrap_err();
            assert_eq!(refused.code, crate::ai::MANVI_PROVIDER_AUTH);
            assert!(
                worker_absent(&host),
                "the worker holding the refused key still serves"
            );
            // The person fixes their account: the next call starts a worker
            // with the credential as it is now, and is answered.
            call(&claude, "").expect("a fresh worker answers");
            assert_eq!(spawned(), 2, "the refused worker was reused");

            // A refusal answered by a worker that has since been replaced
            // (a key save started a new one) does not stop the new one.
            let replaced = Arc::new(
                crate::harness::sidecar::ProfileConnection::new(
                    dir.path().join("profile.sqlite"),
                    Some(claude.clone()),
                )
                .unwrap(),
            );
            host.on_assist_failure(&replaced, crate::ai::MANVI_PROVIDER_AUTH);
            assert!(
                !worker_absent(&host),
                "a stale refusal stopped the worker that replaced it"
            );

            call(&local, crate::ai::MANVI_PROVIDER_AUTH).unwrap_err();
            assert!(
                !worker_absent(&host),
                "a local model's refusal is not about the Claude key"
            );
            assert_eq!(spawned(), 3);
            host.shutdown();
        }));
        if let Err(panic) = outcome {
            host.shutdown();
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn automatic_controls_accept_only_empty_objects_before_starting_a_host() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let host = state(&path);
        for method in ["enhancements.wake", "enhancements.worker"] {
            let parsed = generation_input(method, "{}").unwrap();
            assert_eq!(parsed.params, json!({}));
            assert!(parsed.selection.is_none());
            for input in [
                "null",
                "[]",
                "{",
                r#"{"skip_permissions":true}"#,
                r#"{"model":"unrequested"}"#,
            ] {
                assert_eq!(
                    host.request(method, input).unwrap_err().code,
                    "invalid_input"
                );
            }
        }
        assert!(!path.parent().unwrap().exists());
        assert!(worker_absent(&host));
    }

    fn state(path: &std::path::Path) -> WorkbenchState {
        WorkbenchState(Arc::new(Inner {
            path: Some(path.to_path_buf()),
            ..Inner::default()
        }))
    }

    #[test]
    fn host_control_accepts_loopback_model_selection_and_strips_it_from_params() {
        let parsed = generation_input(
            "enhancements.configuration",
            r#"{"model":{"base_url":"http://127.0.0.1:11434/v1","model":"qwen3.8:27b-mlx"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.params, json!({}));
        assert_eq!(
            parsed.selection,
            Some(crate::harness::sidecar::ModelSelection::Local {
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "qwen3.8:27b-mlx".into(),
            })
        );

        let generate = generation_input(
            "enhancements.generate",
            r#"{"id":"e","request_id":"r","expected_revision":1,"model":{"base_url":"http://localhost:11434/v1","model":"gemma4:31b-mlx"}}"#,
        )
        .unwrap();
        assert_eq!(
            generate.params,
            json!({"id":"e","request_id":"r","expected_revision":1})
        );
        assert!(matches!(
            generate.selection,
            Some(crate::harness::sidecar::ModelSelection::Local { ref model, .. }) if model == "gemma4:31b-mlx"
        ));

        for input in [
            r#"{"model":{"base_url":"https://127.0.0.1:11434/v1","model":"x"}}"#,
            r#"{"model":{"base_url":"http://example.com/v1","model":"x"}}"#,
            r#"{"model":{"base_url":"http://127.0.0.1:11434/v1","model":""}}"#,
            &format!(
                r#"{{"model":{{"base_url":"http://127.0.0.1:11434/{}","model":"x"}}}}"#,
                "a".repeat(500)
            ),
        ] {
            assert_eq!(
                generation_input("enhancements.wake", input)
                    .unwrap_err()
                    .code,
                "invalid_input"
            );
        }
    }

    #[test]
    fn host_control_accepts_a_claude_selection_and_refuses_one_that_names_an_endpoint() {
        let parsed = generation_input(
            "enhancements.configuration",
            r#"{"model":{"provider":"anthropic","model":"claude-sonnet-5-5"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.params, json!({}));
        assert_eq!(
            parsed.selection,
            Some(crate::harness::sidecar::ModelSelection::Claude {
                model: "claude-sonnet-5-5".into()
            })
        );
        let local = generation_input(
            "enhancements.wake",
            r#"{"model":{"provider":"local","base_url":"http://127.0.0.1:11434/v1","model":"m"}}"#,
        )
        .unwrap();
        assert!(matches!(
            local.selection,
            Some(crate::harness::sidecar::ModelSelection::Local { .. })
        ));

        for input in [
            // A Claude selection that names an endpoint could send the key there.
            r#"{"model":{"provider":"anthropic","base_url":"http://127.0.0.1:1/v1","model":"claude-x"}}"#,
            r#"{"model":{"provider":"anthropic","model":"gpt-5"}}"#,
            r#"{"model":{"provider":"anthropic","model":""}}"#,
            r#"{"model":{"provider":"anthropic","model":"claude x"}}"#,
            r#"{"model":{"provider":"openai","model":"claude-x"}}"#,
            r#"{"model":{"provider":"local","model":"m"}}"#,
            r#"{"model":{"provider":"anthropic","model":"claude-x","api_key":"sk-ant-x"}}"#,
        ] {
            assert_eq!(
                generation_input("enhancements.wake", input)
                    .unwrap_err()
                    .code,
                "invalid_input",
                "{input}"
            );
        }
    }

    #[test]
    fn worker_error_preserves_timeout_unavailable_and_protocol_codes() {
        assert_eq!(
            worker_error(
                std::path::Path::new("/p"),
                crate::harness::HarnessError::Timeout("slow".into())
            )
            .code,
            "timeout"
        );
        assert_eq!(
            worker_error(
                std::path::Path::new("/p"),
                crate::harness::HarnessError::Unavailable("down".into())
            )
            .code,
            "unavailable"
        );
        assert_eq!(
            worker_error(
                std::path::Path::new("/p"),
                crate::harness::HarnessError::Protocol("bad".into())
            )
            .code,
            "protocol_error"
        );
    }

    #[cfg(unix)]
    #[test]
    fn model_fingerprint_change_retires_and_respawns_the_profile_worker() {
        use crate::harness::sidecar::{bind_test_binary, test_serial};
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let binary = dir.path().join("fingerprint-sidecar");
        // Echoes the spawn-time MANVI_MODEL. Reusing a OnceLock child could not
        // change that value; a fingerprint rebuild must.
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) result='{"protocol":1,"ops":["hello","work.enhancements.configuration","work.tasks.suggest"],"posture":"host"}' ;;
    *) result="{\"ok\":true,\"provider\":\"local\",\"model\":\"${MANVI_MODEL:-none}\",\"model_source\":\"env\",\"providers\":[\"local\"]}" ;;
  esac
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$result"
done
"#;
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _binary = bind_test_binary(&serial, binary.to_str().unwrap());
        let outcome = std::panic::catch_unwind(|| {
            let path = dir.path().join("profile.sqlite");
            let host = state(&path);
            let first = host
                .request(
                    "enhancements.configuration",
                    r#"{"model":{"base_url":"http://127.0.0.1:11434/v1","model":"model-a"}}"#,
                )
                .unwrap();
            assert_eq!(first["model"], "model-a");
            let same = host
                .request(
                    "enhancements.configuration",
                    r#"{"model":{"base_url":"http://127.0.0.1:11434/v1","model":"model-a"}}"#,
                )
                .unwrap();
            assert_eq!(same["model"], "model-a");
            let second = host
                .request(
                    "enhancements.configuration",
                    r#"{"model":{"base_url":"http://127.0.0.1:11434/v1","model":"model-b"}}"#,
                )
                .unwrap();
            assert_eq!(second["model"], "model-b");
            // A call with no model of its own must not retire the
            // model-selected worker: the next enhancement would otherwise find
            // its worker gone mid-run.
            let pid_before = host
                .0
                .worker
                .lock()
                .unwrap()
                .as_ref()
                .map(|(_, w)| Arc::as_ptr(w));
            host.request("tasks.suggest", "{}").unwrap();
            let guard = host.0.worker.lock().unwrap();
            let (fingerprint, live) = guard.as_ref().expect("worker still live");
            assert!(
                matches!(
                    fingerprint,
                    Some(crate::harness::sidecar::ModelSelection::Local { model, .. }) if model == "model-b"
                ),
                "suggest rebuilt the worker to the default selection"
            );
            assert_eq!(Some(Arc::as_ptr(live)), pid_before);
            drop(guard);
            host.shutdown();
        });
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn canonical_task_briefs_use_native_storage_without_starting_a_model_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brief profile/workbench.sqlite");
        let host = state(&path);
        for (id, name) in [("r1", "Primary repository"), ("r2", "Linked repository")] {
            host.request("repositories.put", &json!({"id":id,"request_id":id,"expected_revision":0,"name":name,"identity_key":format!("clone:{id}"),"remote_url":"https://credential@example.test"}).to_string()).unwrap();
        }
        host.request("items.put", r#"{"id":"t","request_id":"t","expected_revision":0,"title":"Keep E42","description":"Exact $(touch NEVER_EXECUTE) 🧪","repository_ids":["r2","r1"],"primary_repository_id":"r1","logs":"error: E42\n    at src/main.rs:12"}"#).unwrap();
        let events = host.request("events.list", "{}").unwrap();
        let brief = host
            .request("items.brief.get", r#"{"id":"t","expected_revision":1}"#)
            .unwrap();
        assert_eq!(
            brief["item"]["repositories"][0]["name"],
            "Linked repository"
        );
        assert_eq!(
            brief["item"]["repositories"][1]["name"],
            "Primary repository"
        );
        assert_eq!(
            brief["item"]["task"]["description"],
            "Exact $(touch NEVER_EXECUTE) 🧪"
        );
        assert_eq!(
            brief["item"]["task"]["logs"],
            "error: E42\n    at src/main.rs:12"
        );
        let markdown = brief["item"]["markdown"].as_str().unwrap();
        assert!(markdown.contains("## Raw logs"), "{markdown}");
        assert!(markdown.contains("error: E42"), "{markdown}");
        assert!(!brief.to_string().contains("credential@"));
        assert_eq!(host.request("events.list", "{}").unwrap(), events);
        assert!(worker_absent(&host));
        drop(host);
        let reopened = state(&path);
        assert_eq!(
            reopened
                .request("items.brief.get", r#"{"id":"t","expected_revision":1}"#)
                .unwrap(),
            brief
        );
        assert_eq!(
            reopened
                .request("items.brief.get", r#"{"id":"t","expected_revision":2}"#)
                .unwrap_err()
                .code,
            "revision_conflict"
        );
        assert!(worker_absent(&reopened));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires explicit GITPULSE_WORKBENCH_TEST_MANVI and GITPULSE_WORKBENCH_TEST_DCSTORE binaries"]
    fn real_profile_host_shares_native_revisions_and_refuses_a_stale_generation() {
        use crate::harness::sidecar::{bind_test_binary, test_serial};
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let binary = std::fs::canonicalize(
            std::env::var("GITPULSE_WORKBENCH_TEST_MANVI").expect("Supply the built Manvi binary"),
        )
        .unwrap();
        let store = std::fs::canonicalize(
            std::env::var("GITPULSE_WORKBENCH_TEST_DCSTORE")
                .expect("Supply the built dcstore binary"),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("scoped-manvi");
        let quote =
            |path: &std::path::Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
        // Overrides belong to this child only. Configuration and the stale claim
        // below must not resolve a provider or contact any model endpoint.
        // When a live local server URL is present, forward it so the ignored
        // real-profile path can exercise the same env the host now sets.
        let local_base = std::env::var("MANVI_LLM_LOCAL_BASE_URL")
            .ok()
            .filter(|value| !value.is_empty())
            .map(|value| {
                format!(
                    "export MANVI_LLM_LOCAL_BASE_URL='{}'\n",
                    value.replace('\'', "'\\''")
                )
            })
            .unwrap_or_default();
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport MANVI_MODEL=native-fixture-model\nexport MANVI_LLM_PROVIDER_DEFAULT=local\n{local_base}export MANVI_STORE_BINARY={}\nexec {} \"$@\"\n",
                quote(&store), quote(&binary)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _binary = bind_test_binary(&serial, wrapper.to_str().unwrap());
        let outcome = std::panic::catch_unwind(|| {
            let path = dir.path().join("profile with spaces/workbench.sqlite");
            let host = state(&path);
            let configuration = host.request("enhancements.configuration", "{}").unwrap();
            assert_eq!(configuration["model"], "native-fixture-model");
            assert_eq!(configuration["provider"], "local");
            assert!(!path.exists(), "configuration opened the profile store");
            let status = host.request("enhancements.worker", "{}").unwrap();
            assert_eq!(status["state"], "not_started");
            assert!(!path.exists(), "status opened the profile store");
            host.request(
                "automation.put",
                r#"{"id":"profile","request_id":"disable","expected_revision":1,"enabled":false}"#,
            )
            .unwrap();
            host.request("enhancements.wake", "{}").unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let status = host.request("enhancements.worker", "{}").unwrap();
                if status["state"] == "disabled" {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "native worker did not read the shared settings: {status}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            host.request("repositories.put", r#"{"request_id":"r","id":"r","expected_revision":0,"name":"Native fixture","identity_key":"fixture:r"}"#).unwrap();
            host.request("items.put", r#"{"request_id":"t","id":"t","expected_revision":0,"title":"Keep E42","repository_ids":["r"],"primary_repository_id":"r"}"#).unwrap();
            host.request("enhancements.create", r#"{"request_id":"e","id":"e","expected_revision":0,"task_id":"t","source_revision":1,"fields":["title"],"provider":"local","model":"native-fixture-model"}"#).unwrap();
            host.request("items.put", r#"{"request_id":"edit","id":"t","expected_revision":1,"title":"Keep revised E42 evidence","repository_ids":["r"],"primary_repository_id":"r"}"#).unwrap();
            let error = host
                .request(
                    "enhancements.generate",
                    r#"{"request_id":"start","id":"e","expected_revision":1}"#,
                )
                .unwrap_err();
            assert_eq!(error.code, "revision_conflict");
            let proposal = host.request("enhancements.get", r#"{"id":"e"}"#).unwrap();
            assert_eq!(proposal["item"]["state"], "pending");
            assert_eq!(proposal["item"]["revision"], 1);
            assert_eq!(
                host.request("items.get", r#"{"id":"t"}"#).unwrap()["item"]["revision"],
                2
            );
            host.shutdown();
            assert!(host.request("enhancements.configuration", "{}").is_err());
        });
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn renderer_cannot_forge_provider_callbacks_or_delivery_claims() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let host = state(&path);
        for method in [
            "decisions.create",
            "decisions.claim",
            "decisions.resolve",
            "signals.record",
            "notifications.claim",
            "notifications.finish",
            "notifications.activate",
            // Raw preparation would take the renderer's word for the
            // checkout and for how many attempts may run at once.
            "runs.prepare",
            "runs.started",
            "runs.finish",
            "runs.protocol",
            "runs.managed.activate",
            "runs.managed.prepare",
        ] {
            assert_eq!(host.request(method, "{}").unwrap_err().code, "host_only");
        }
        assert!(!path.parent().unwrap().exists());
        assert!(worker_absent(&host));
    }

    #[test]
    fn invalid_generation_never_creates_a_profile_or_starts_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let host = state(&path);
        for input in [
            r#"{}"#,
            r#"["e","r",1]"#,
            r#"{"id":"e","id":"other","request_id":"r","expected_revision":1}"#,
            r#"{"id":"e","\u0069d":"other","request_id":"r","expected_revision":1}"#,
            r#"{"id":"e","request_id":"r","expected_revision":1,"skip_permissions":true}"#,
            r#"{"id":"../e","request_id":"r","expected_revision":1}"#,
            r#"{"id":"e","request_id":"r","expected_revision":0}"#,
            r#"{"id":"e","request_id":"r","expected_revision":9007199254740992}"#,
            r#"{"id":"e","request_id":"r","expected_revision":1.5}"#,
            r#"{"id":"e\ud800","request_id":"r","expected_revision":1}"#,
        ] {
            assert_eq!(
                host.request("enhancements.generate", input)
                    .unwrap_err()
                    .code,
                "invalid_input"
            );
        }
        assert_eq!(
            host.request("enhancements.configuration", r#"{"profile":"/elsewhere"}"#)
                .unwrap_err()
                .code,
            "invalid_input"
        );
        assert!(worker_absent(&host));
        assert!(!path.parent().unwrap().exists());
        let parsed = generation_input(
            "enhancements.generate",
            r#"{"id":"e","request_id":"r","expected_revision":1}"#,
        )
        .unwrap();
        assert_eq!(parsed.params["id"], "e");
        assert!(parsed.selection.is_none());
    }

    #[test]
    fn shutdown_refuses_queued_lazy_requests_without_creating_profile_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let host = state(&path);
        host.shutdown();
        host.shutdown();
        assert_eq!(host.reserve().err().unwrap().code, "closed");
        assert_eq!(
            host.register("/missing-repository", "r", "register")
                .unwrap_err()
                .code,
            "closed"
        );
        for method in ["items.list", "enhancements.configuration"] {
            assert_eq!(host.request(method, "{}").unwrap_err().code, "closed");
        }
        assert!(worker_absent(&host));
        assert!(host.0.store.lock().unwrap().is_none());
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn lazy_profile_survives_restart_and_preserves_typed_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile/workbench.sqlite");
        let host = state(&path);
        assert!(!path.exists());
        let repo = json!({"request_id":"r1","id":"r1","expected_revision":0,"name":"Repo","identity_key":"clone-1"});
        host.request("repositories.put", &repo.to_string()).unwrap();
        let task = json!({"request_id":"t1","id":"t1","expected_revision":0,"title":"Keep detailed evidence","description":"Do not drop me","repository_ids":["r1"],"primary_repository_id":"r1"});
        let accepted = host.request("items.put", &task.to_string()).unwrap();
        assert_eq!(
            host.request("items.put", &task.to_string()).unwrap(),
            accepted
        );
        let mut stale = task.clone();
        stale["request_id"] = json!("other");
        assert_eq!(
            host.request("items.put", &stale.to_string())
                .unwrap_err()
                .code,
            "revision_conflict"
        );
        drop(host);
        let reopened = state(&path);
        let card = reopened.request("items.list", "{}").unwrap();
        assert_eq!(card["total"], 1);
        assert!(card["items"][0].get("description").is_none());
        assert_eq!(
            reopened.request("items.get", r#"{"id":"t1"}"#).unwrap()["item"]["description"],
            "Do not drop me"
        );
    }

    /// The defect: a panic while the store (or worker) lock was held turned
    /// every later board read, run receipt and worker handshake into "restart
    /// the application".
    #[test]
    fn a_panic_under_the_store_or_worker_lock_does_not_disable_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let host = state(&dir.path().join("profile/workbench.sqlite"));
        let repo = json!({"request_id":"r1","id":"r1","expected_revision":0,"name":"Repo","identity_key":"clone-1"});
        host.request("repositories.put", &repo.to_string()).unwrap();
        for poisoned in [0, 1] {
            let inner = Arc::clone(&host.0);
            let _ = std::thread::spawn(move || {
                if poisoned == 0 {
                    let _held = inner.store.lock().unwrap();
                    panic!("injected panic under the store lock");
                }
                let _held = inner.worker.lock().unwrap();
                panic!("injected panic under the worker lock");
            })
            .join();
        }
        assert!(host.0.store.is_poisoned() && host.0.worker.is_poisoned());
        assert_eq!(host.request("items.list", "{}").unwrap()["total"], 0);
        host.shutdown();
    }

    #[test]
    fn queue_is_bounded_and_releases_on_drop() {
        let host = WorkbenchState::default();
        let permits: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| host.reserve().unwrap())
            .collect();
        assert!(host.reserve().is_err());
        drop(permits);
        assert!(host.reserve().is_ok());
        assert!(host.0.store.lock().unwrap().is_none());
    }

    /// One change makes every surface re-read at once (board columns, the
    /// archive, the unread count, verdicts, agents). A burst one past the cap
    /// used to be refused on the spot as "Task storage is busy"; it waits for
    /// the first slot that frees instead.
    #[test]
    fn a_request_past_the_cap_waits_for_a_slot_instead_of_being_refused() {
        let host = WorkbenchState::default();
        let permits: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| host.reserve().unwrap())
            .collect();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                host.reserve_within(std::time::Duration::from_secs(10))
                    .map(drop)
            });
            while host.0.admission.lock().unwrap().queued == 0 {
                std::thread::yield_now();
            }
            drop(permits);
            assert!(waiter.join().unwrap().is_ok());
        });
        let slots = host.0.admission.lock().unwrap();
        assert_eq!((slots.in_flight, slots.queued), (0, 0));
    }

    /// The wait is bounded twice: in time, and in how many may wait at all,
    /// so a storm of requests cannot hold every blocking thread.
    #[test]
    fn the_wait_for_a_slot_is_bounded_in_time_and_in_waiters() {
        let host = WorkbenchState::default();
        let _permits: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| host.reserve().unwrap())
            .collect();
        let started = std::time::Instant::now();
        let error = host
            .reserve_within(std::time::Duration::from_millis(50))
            .err()
            .unwrap();
        assert_eq!(error.code, "busy");
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5))
        );
        host.0.admission.lock().unwrap().queued = MAX_QUEUED;
        let started = std::time::Instant::now();
        let error = host
            .reserve_within(std::time::Duration::from_secs(10))
            .err()
            .unwrap();
        assert_eq!(error.code, "busy");
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(1)),
            "a full queue refuses at once"
        );
        host.0.admission.lock().unwrap().queued = 0;
    }

    /// Shutdown wakes the waiters; none of them is admitted to a closed host.
    #[test]
    fn shutdown_wakes_a_waiting_request_and_refuses_it() {
        let host = WorkbenchState::default();
        let permits: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| host.reserve().unwrap())
            .collect();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                host.reserve_within(std::time::Duration::from_secs(30))
                    .map(drop)
            });
            while host.0.admission.lock().unwrap().queued == 0 {
                std::thread::yield_now();
            }
            let started = std::time::Instant::now();
            host.shutdown();
            assert_eq!(waiter.join().unwrap().err().unwrap().code, "closed");
            assert!(
                started.elapsed()
                    < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5))
            );
        });
        drop(permits);
    }

    #[test]
    fn oversized_request_does_not_create_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-created.sqlite");
        let error = state(&path)
            .request("items.list", &" ".repeat(1024 * 1024 + 1))
            .unwrap_err();
        assert_eq!(error.code, "invalid_input");
        assert!(!path.exists());
    }

    #[test]
    fn registration_deduplicates_linked_worktrees_and_preserves_distinct_clones() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let linked = dir.path().join("linked");
        let other = dir.path().join("other");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output_locked()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(dir.path(), &["init", repo.to_str().unwrap()]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Workbench Test",
                "-c",
                "user.email=workbench@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        );
        git(
            &repo,
            &["worktree", "add", "--detach", linked.to_str().unwrap()],
        );
        git(
            dir.path(),
            &[
                "clone",
                "--local",
                repo.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        for checkout in [&repo, &linked, &other] {
            crate::test_support::trust_repo(checkout);
        }
        let path = dir.path().join("profile.sqlite");
        let host = state(&path);
        let first = host
            .register(repo.to_str().unwrap(), "repo-1", "register-1")
            .unwrap();
        let alias = host
            .register(linked.to_str().unwrap(), "unused", "register-2")
            .unwrap();
        assert_eq!(first["repository"]["id"], alias["repository"]["id"]);
        let clone = host
            .register(other.to_str().unwrap(), "repo-2", "register-3")
            .unwrap();
        assert_ne!(first["repository"]["id"], clone["repository"]["id"]);
        drop(host);
        let reopened = state(&path);
        let again = reopened
            .register(repo.to_str().unwrap(), "unused-again", "register-4")
            .unwrap();
        assert_eq!(first["repository"], again["repository"]);
        assert_eq!(
            reopened.request("repositories.list", "{}").unwrap()["total"],
            2
        );
        assert!(!repo.join(".devcouncil").exists());
    }

    #[test]
    fn a_reordered_workspace_keeps_its_place_when_the_profile_is_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.sqlite");
        let host = state(&path);
        for (id, position) in [("first", 100), ("second", 200), ("third", 300)] {
            let input = json!({"request_id":id,"id":id,"expected_revision":0,"name":id,"position":position});
            host.request("workspaces.put", &input.to_string()).unwrap();
        }
        // The navigator's move: one write of the moved workspace's position.
        let moved = json!({"request_id":"move","id":"third","expected_revision":1,"name":"third","position":150});
        host.request("workspaces.put", &moved.to_string()).unwrap();
        drop(host);
        let reopened = state(&path);
        let listed = reopened.request("workspaces.list", "{}").unwrap();
        let order: Vec<&str> = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(order, ["first", "third", "second"]);
    }

    #[test]
    fn a_moved_checkout_is_relinked_without_losing_its_tasks_and_a_busy_clone_is_never_merged() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let moved = dir.path().join("moved");
        let other = dir.path().join("other");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output_locked()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(dir.path(), &["init", repo.to_str().unwrap()]);
        crate::test_support::trust_repo(&repo);
        let path = dir.path().join("profile.sqlite");
        let host = state(&path);
        let first = host
            .register(repo.to_str().unwrap(), "repo-1", "register-1")
            .unwrap();
        let task = json!({"request_id":"t1","id":"t1","expected_revision":0,"title":"Survive the move","repository_ids":["repo-1"],"primary_repository_id":"repo-1"});
        host.request("items.put", &task.to_string()).unwrap();

        // The renderer cannot name a checkout for a repository: only the
        // command, which resolves the directory itself, may relink.
        let raw = json!({"request_id":"raw","id":"repo-1","expected_revision":1,"identity_key":"local:/anywhere"});
        assert_eq!(
            host.request("repositories.relink", &raw.to_string())
                .unwrap_err()
                .code,
            "host_only"
        );

        std::fs::rename(&repo, &moved).unwrap();
        crate::test_support::trust_repo(&moved);
        // Opening the moved checkout registers it as a record of its own.
        let fresh = host
            .register(moved.to_str().unwrap(), "repo-fresh", "register-2")
            .unwrap();
        assert_ne!(fresh["repository"]["id"], first["repository"]["id"]);
        assert_eq!(
            host.request("items.list", r#"{"repository_id":"repo-fresh"}"#)
                .unwrap()["total"],
            0
        );

        let relinked = host
            .relink("repo-1", 1, moved.to_str().unwrap(), "relink-1")
            .unwrap();
        assert_eq!(relinked["repository"]["id"], "repo-1");
        assert_eq!(
            relinked["repository"]["identity_key"],
            fresh["repository"]["identity_key"]
        );
        let repositories = host.request("repositories.list", "{}").unwrap();
        assert_eq!(repositories["total"], 1);
        let tasks = host
            .request("items.list", r#"{"repository_id":"repo-1"}"#)
            .unwrap();
        assert_eq!(tasks["total"], 1);
        assert_eq!(tasks["items"][0]["id"], "t1");
        // Re-registering the moved checkout now finds the original record.
        let again = host
            .register(moved.to_str().unwrap(), "unused", "register-3")
            .unwrap();
        assert_eq!(again["repository"]["id"], "repo-1");
        // Relinking to where it already is changes nothing and says so.
        assert_eq!(
            host.relink("repo-1", 2, moved.to_str().unwrap(), "relink-2")
                .unwrap_err()
                .code,
            "invalid_input"
        );

        // A distinct clone that carries work of its own is never absorbed.
        git(
            dir.path(),
            &[
                "clone",
                "--local",
                moved.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&other);
        host.register(other.to_str().unwrap(), "repo-other", "register-4")
            .unwrap();
        let clone_task = json!({"request_id":"t2","id":"t2","expected_revision":0,"title":"Clone work","repository_ids":["repo-other"],"primary_repository_id":"repo-other"});
        host.request("items.put", &clone_task.to_string()).unwrap();
        assert_eq!(
            host.relink("repo-1", 2, other.to_str().unwrap(), "relink-3")
                .unwrap_err()
                .code,
            "repository_not_empty"
        );
        assert_eq!(host.request("repositories.list", "{}").unwrap()["total"], 2);
    }

    #[test]
    fn a_re_cloned_checkout_that_was_never_opened_is_relinked_with_its_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let reclone = dir.path().join("reclone");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output_locked()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(dir.path(), &["init", repo.to_str().unwrap()]);
        crate::test_support::trust_repo(&repo);
        let host = state(&dir.path().join("profile.sqlite"));
        host.register(repo.to_str().unwrap(), "repo-1", "register-1")
            .unwrap();
        let task = json!({"request_id":"t1","id":"t1","expected_revision":0,"title":"Survive the re-clone","repository_ids":["repo-1"],"primary_repository_id":"repo-1"});
        host.request("items.put", &task.to_string()).unwrap();

        // A fresh clone elsewhere, and the original checkout gone. The clone
        // was never opened, so no record holds its identity yet.
        git(
            dir.path(),
            &[
                "clone",
                "--local",
                repo.to_str().unwrap(),
                reclone.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&repo).unwrap();
        crate::test_support::trust_repo(&reclone);

        let relinked = host
            .relink("repo-1", 1, reclone.to_str().unwrap(), "relink-1")
            .unwrap();
        assert_eq!(relinked["repository"]["id"], "repo-1");
        assert_eq!(host.request("repositories.list", "{}").unwrap()["total"], 1);
        let tasks = host
            .request("items.list", r#"{"repository_id":"repo-1"}"#)
            .unwrap();
        assert_eq!(tasks["total"], 1);
        assert_eq!(tasks["items"][0]["id"], "t1");
        assert_eq!(tasks["items"][0]["revision"], 1);
        // Opening the re-clone now finds the original record, not a new one.
        let again = host
            .register(reclone.to_str().unwrap(), "unused", "register-2")
            .unwrap();
        assert_eq!(again["repository"]["id"], "repo-1");
    }

    #[test]
    fn external_provenance_persists_across_updates_and_exposes_issue_sync_on_readonly_store() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let output = std::process::Command::new("git")
            .current_dir(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["init", repo.to_str().unwrap()])
            .output_locked()
            .unwrap();
        assert!(output.status.success());
        crate::test_support::trust_repo(&repo);

        let db_path = dir.path().join("profile.sqlite");
        let host = state(&db_path);
        host.register(repo.to_str().unwrap(), "repo-1", "register-1")
            .unwrap();

        // 1. Unsafe external_url is rejected.
        let bad_url = json!({
            "request_id": "bad-url",
            "id": "bad-url",
            "expected_revision": 0,
            "title": "Bad URL",
            "repository_ids": ["repo-1"],
            "primary_repository_id": "repo-1",
            "external_url": "http://localhost:8080/issue/1"
        });
        assert_eq!(
            host.request("items.put", &bad_url.to_string())
                .unwrap_err()
                .code,
            "invalid_input"
        );

        // 2. Imported Linear task persists structured provenance.
        let linear_task = json!({
            "request_id": "lin-1",
            "id": "lin-1",
            "expected_revision": 0,
            "title": "Fix OAuth redirect",
            "repository_ids": ["repo-1"],
            "primary_repository_id": "repo-1",
            "source_tracker": "linear",
            "external_key": "ENG-42",
            "external_id": "uuid-linear-42",
            "external_url": "https://linear.app/acme/issue/ENG-42"
        });
        let created = host.request("items.put", &linear_task.to_string()).unwrap();
        assert_eq!(created["item"]["source_tracker"], "linear");
        assert_eq!(created["item"]["external_key"], "ENG-42");
        assert_eq!(created["item"]["external_id"], "uuid-linear-42");
        assert_eq!(
            created["item"]["external_url"],
            "https://linear.app/acme/issue/ENG-42"
        );

        // 3. Subsequent items.put without provenance fields preserves them.
        let edit_without_provenance = json!({
            "request_id": "lin-1-edit",
            "id": "lin-1",
            "expected_revision": 1,
            "title": "Fix OAuth redirect (updated)",
            "repository_ids": ["repo-1"],
            "primary_repository_id": "repo-1"
        });
        let updated = host
            .request("items.put", &edit_without_provenance.to_string())
            .unwrap();
        assert_eq!(updated["item"]["source_tracker"], "linear");
        assert_eq!(updated["item"]["external_key"], "ENG-42");
        assert_eq!(updated["item"]["external_id"], "uuid-linear-42");
        assert_eq!(
            updated["item"]["external_url"],
            "https://linear.app/acme/issue/ENG-42"
        );

        // 4. Legacy task without provenance works cleanly.
        let plain_task = json!({
            "request_id": "plain-1",
            "id": "plain-1",
            "expected_revision": 0,
            "title": "Plain board task",
            "repository_ids": ["repo-1"],
            "primary_repository_id": "repo-1"
        });
        let plain = host.request("items.put", &plain_task.to_string()).unwrap();
        assert!(plain["item"].get("source_tracker").is_none());

        // 5. Link a GitHub issue sync row for lin-1.
        let link_req = json!({
            "request_id": "sync-1",
            "id": "sync-1",
            "expected_revision": 0,
            "task_id": "lin-1",
            "repo_slug": "acme/waylode",
            "issue_number": 99
        });
        host.request("github_sync.link", &link_req.to_string())
            .unwrap();

        // 6. Read via Store::open_readonly + refuse_workbench_upgrades() through intake.
        let mut ro = dc_store::Store::open_readonly(&db_path).unwrap();
        ro.refuse_workbench_upgrades();
        let listed =
            super::intake::list_tasks(&ro, repo.to_str().unwrap(), None, false, 50, None).unwrap();
        let tasks = listed["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2);

        let lin_summary = tasks
            .iter()
            .find(|t| t["item_id"] == "lin-1")
            .expect("lin-1 in list");
        assert_eq!(lin_summary["source_tracker"], "linear");
        assert_eq!(lin_summary["external_key"], "ENG-42");
        assert_eq!(lin_summary["external_id"], "uuid-linear-42");
        assert_eq!(
            lin_summary["external_url"],
            "https://linear.app/acme/issue/ENG-42"
        );
        assert_eq!(lin_summary["issue_sync"]["repo_slug"], "acme/waylode");
        assert_eq!(lin_summary["issue_sync"]["issue_number"], 99);

        let plain_summary = tasks
            .iter()
            .find(|t| t["item_id"] == "plain-1")
            .expect("plain-1 in list");
        assert!(plain_summary["source_tracker"].is_null());
        assert!(plain_summary["external_key"].is_null());
        assert!(plain_summary["external_id"].is_null());
        assert!(plain_summary["external_url"].is_null());
        assert!(plain_summary["issue_sync"].is_null());

        let detail = super::intake::get_task(&ro, repo.to_str().unwrap(), "lin-1").unwrap();
        assert_eq!(detail["task"]["source_tracker"], "linear");
        assert_eq!(detail["task"]["external_key"], "ENG-42");
        assert_eq!(detail["issue_sync"]["repo_slug"], "acme/waylode");
        assert_eq!(detail["issue_sync"]["issue_number"], 99);

        let plain_detail = super::intake::get_task(&ro, repo.to_str().unwrap(), "plain-1").unwrap();
        assert!(plain_detail["task"].get("source_tracker").is_none());
        assert!(plain_detail["issue_sync"].is_null());

        // 7. Explicit null clears a provenance field while preserving others.
        let clear_url = json!({
            "request_id": "lin-1-clear-url",
            "id": "lin-1",
            "expected_revision": 2,
            "title": "Fix OAuth redirect (updated)",
            "repository_ids": ["repo-1"],
            "primary_repository_id": "repo-1",
            "external_url": null
        });
        let cleared = host.request("items.put", &clear_url.to_string()).unwrap();
        assert_eq!(cleared["item"]["source_tracker"], "linear");
        assert!(cleared["item"].get("external_url").is_none());
    }
}
