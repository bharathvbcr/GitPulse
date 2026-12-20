// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Background incremental Git maintenance scheduler for trusted repositories.
//!
//! Runs bounded `git maintenance run --task=...` tasks (`commit-graph`,
//! `loose-objects`, `incremental-repack`, `multi-pack-index`, `pack-refs`)
//! under single-flight deduplication per common directory, cancellation,
//! background process priority, and fail-closed safety guards:
//!
//! - untrusted repositories are skipped;
//! - partial clones (or unreadable partial-clone checks) are skipped;
//! - repositories with `gc.auto=0` or `maintenance.auto=false` are skipped;
//! - never writes any `git config` key or calls `tuning_apply`;
//! - never holds `repo_mutation_lock` or `worktree_mutation_lock` so active
//!   worktree commits and staging are never blocked.

use crate::engine::git_cli;
use crate::engine::process::{
    is_deferred_under_load, is_slot_wait_timeout, with_background_processes, ProcessObserver,
};
use crate::ipc_error::CommandError;
use crate::singleflight::SingleFlight;
use crate::storage::commit_graph;
use crate::storage::repo_tuning::{config_true, MAINTENANCE_MIN_LOOSE_OBJECTS};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// `git maintenance run --task=...` arrived in Git 2.30.0.
const MIN_MAINTENANCE_GIT: (u32, u32, u32) = (2, 30, 0);
/// Cap stdout/stderr captured from each maintenance task.
const OUTPUT_CAP: usize = 64 * 1024;
/// How long an unanswered cancel intent waits for its run to register.
const STOP_INTENT_LIFETIME: Duration = Duration::from_secs(5);
/// Default loose-ref threshold above which `pack-refs` is scheduled.
pub const DEFAULT_MIN_LOOSE_REFS: u64 = 256;
/// Default pack-file count above which `incremental-repack` and
/// `multi-pack-index` are scheduled.
pub const DEFAULT_MIN_PACKS_FOR_REPACK: u64 = 50;
/// Default per-task timeout.
pub const DEFAULT_TASK_TIMEOUT: Duration = Duration::from_secs(60);
/// Default total wall-clock budget for a maintenance pass.
pub const DEFAULT_TOTAL_BUDGET: Duration = Duration::from_secs(120);
/// Default cooldown between automatic background maintenance passes per repo.
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(300);

/// Incremental `git maintenance run` tasks supported by the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MaintenanceTask {
    CommitGraph,
    LooseObjects,
    IncrementalRepack,
    MultiPackIndex,
    PackRefs,
}

impl MaintenanceTask {
    /// The `--task=<name>` value passed to `git maintenance run`.
    pub const fn task_name(self) -> &'static str {
        match self {
            Self::CommitGraph => "commit-graph",
            Self::LooseObjects => "loose-objects",
            Self::IncrementalRepack => "incremental-repack",
            Self::MultiPackIndex => "multi-pack-index",
            Self::PackRefs => "pack-refs",
        }
    }

    fn argv(self) -> &'static [&'static str] {
        match self {
            Self::CommitGraph => &["maintenance", "run", "--task=commit-graph"],
            Self::LooseObjects => &["maintenance", "run", "--task=loose-objects"],
            Self::IncrementalRepack => &["maintenance", "run", "--task=incremental-repack"],
            Self::MultiPackIndex => &["maintenance", "run", "--task=multi-pack-index"],
            Self::PackRefs => &["maintenance", "run", "--task=pack-refs"],
        }
    }
}

/// Thresholds and bounds governing when and how scheduled maintenance runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceThresholds {
    pub min_loose_objects: u64,
    pub min_loose_refs: u64,
    pub min_packs_for_repack: u64,
    pub refresh_commit_graph: bool,
    pub task_timeout: Duration,
    pub total_budget: Duration,
    pub cooldown: Duration,
}

impl Default for MaintenanceThresholds {
    fn default() -> Self {
        Self {
            min_loose_objects: MAINTENANCE_MIN_LOOSE_OBJECTS,
            min_loose_refs: DEFAULT_MIN_LOOSE_REFS,
            min_packs_for_repack: DEFAULT_MIN_PACKS_FOR_REPACK,
            refresh_commit_graph: true,
            task_timeout: DEFAULT_TASK_TIMEOUT,
            total_budget: DEFAULT_TOTAL_BUDGET,
            cooldown: DEFAULT_COOLDOWN,
        }
    }
}

/// Why scheduled maintenance did not run any tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceSkipReason {
    Untrusted,
    PartialClone,
    GcAutoDisabled,
    MaintenanceAutoDisabled,
    ConfigUnreadable,
    BelowThresholds,
    Cooldown,
    DeferredUnderLoad,
    GitTooOld,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceTaskStatus {
    Succeeded,
    Cancelled,
    TimedOut,
    Deferred,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceTaskResult {
    pub task: MaintenanceTask,
    pub status: MaintenanceTaskStatus,
    pub elapsed_ms: u64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceRunOutcome {
    pub skipped: Option<MaintenanceSkipReason>,
    pub joined: bool,
    pub cancelled: bool,
    pub tasks: Vec<MaintenanceTaskResult>,
    pub elapsed_ms: u64,
}

impl MaintenanceRunOutcome {
    fn skipped(reason: MaintenanceSkipReason, started: Instant) -> Self {
        Self {
            skipped: Some(reason),
            joined: false,
            cancelled: false,
            tasks: Vec::new(),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

type Flight = Result<MaintenanceRunOutcome, CommandError>;

fn flights() -> &'static SingleFlight<PathBuf, Flight> {
    static FLIGHTS: OnceLock<SingleFlight<PathBuf, Flight>> = OnceLock::new();
    FLIGHTS.get_or_init(Default::default)
}

fn cancels() -> &'static Mutex<HashMap<PathBuf, Arc<AtomicBool>>> {
    static CANCELS: OnceLock<Mutex<HashMap<PathBuf, Arc<AtomicBool>>>> = OnceLock::new();
    CANCELS.get_or_init(Default::default)
}

fn stop_intents() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static INTENTS: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    INTENTS.get_or_init(Default::default)
}

fn last_runs() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static LAST_RUNS: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    LAST_RUNS.get_or_init(Default::default)
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct CancelObserver(Arc<AtomicBool>);

impl ProcessObserver for CancelObserver {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct CancelRegistration(PathBuf);

impl CancelRegistration {
    fn register(common: &Path) -> (Self, Arc<AtomicBool>) {
        let mut flags = locked(cancels());
        let waiting = locked(stop_intents())
            .remove(common)
            .is_some_and(|asked| asked.elapsed() <= STOP_INTENT_LIFETIME);
        let flag = Arc::new(AtomicBool::new(waiting));
        flags.insert(common.to_path_buf(), Arc::clone(&flag));
        (Self(common.to_path_buf()), flag)
    }
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        locked(cancels()).remove(&self.0);
        locked(stop_intents()).remove(&self.0);
    }
}

/// Whether scheduled maintenance is currently running in `common_dir`.
pub fn scheduled_maintenance_running(common_dir: &Path) -> bool {
    locked(cancels()).contains_key(common_dir)
}

/// Cancels any scheduled maintenance run in `repo_path`'s common directory.
/// Returns `Ok(true)` if an active run was signalled, or `Ok(false)` if none
/// was registered yet (recording a brief stop intent).
pub fn cancel_scheduled_maintenance(repo_path: &str) -> Result<bool, CommandError> {
    let repo = git_cli::validate_repo(repo_path)?;
    let (_, common) = crate::repository_trust::git_directories(&repo)?;
    let flags = locked(cancels());
    if let Some(flag) = flags.get(&common) {
        flag.store(true, Ordering::SeqCst);
        return Ok(true);
    }
    locked(stop_intents()).insert(common, Instant::now());
    Ok(false)
}

/// Pure task selection given observed repository metrics and thresholds.
pub fn select_tasks(
    loose_objects: u64,
    pack_count: u64,
    loose_refs: u64,
    commit_graph_needs_write: bool,
    thresholds: MaintenanceThresholds,
) -> Vec<MaintenanceTask> {
    let mut tasks = Vec::new();
    if thresholds.refresh_commit_graph && commit_graph_needs_write {
        tasks.push(MaintenanceTask::CommitGraph);
    }
    let loose_over = loose_objects >= thresholds.min_loose_objects;
    if loose_over {
        tasks.push(MaintenanceTask::LooseObjects);
    }
    if loose_over || pack_count >= thresholds.min_packs_for_repack {
        tasks.push(MaintenanceTask::IncrementalRepack);
        tasks.push(MaintenanceTask::MultiPackIndex);
    }
    if loose_refs >= thresholds.min_loose_refs {
        tasks.push(MaintenanceTask::PackRefs);
    }
    tasks.sort();
    tasks.dedup();
    tasks
}

/// Bounded zero-spawn count of loose ref files under `refs/heads` and `refs/tags`.
fn count_loose_refs(common: &Path, cap: u64) -> u64 {
    let mut count = 0u64;
    let mut stack = vec![
        common.join("refs").join("heads"),
        common.join("refs").join("tags"),
    ];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                count = count.saturating_add(1);
                if count >= cap {
                    return count;
                }
            }
        }
    }
    count
}

/// Bounded zero-spawn count of loose objects across `objects/00..=ff` used
/// only when `min_loose_objects < 256` and the single-bucket `objects/17`
/// heuristic returned 0.
fn count_loose_objects_small_cap(common: &Path, cap: u64) -> u64 {
    let objects_dir = common.join("objects");
    let mut count = 0u64;
    for byte in 0u8..=255 {
        let bucket = objects_dir.join(format!("{byte:02x}"));
        let Ok(entries) = std::fs::read_dir(&bucket) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_file()) {
                count = count.saturating_add(1);
                if count >= cap {
                    return count;
                }
            }
        }
    }
    count
}

fn within_cooldown(common: &Path, cooldown: Duration) -> bool {
    if cooldown.is_zero() {
        return false;
    }
    locked(last_runs())
        .get(common)
        .is_some_and(|last| last.elapsed() < cooldown)
}

fn record_run_completed(common: &Path) {
    let mut map = locked(last_runs());
    if map.len() >= 128 {
        let cutoff = DEFAULT_COOLDOWN * 2;
        map.retain(|_, ts| ts.elapsed() < cutoff);
    }
    map.insert(common.to_path_buf(), Instant::now());
}

/// Evaluates safety rules and thresholds for `repo_path` and, if warranted,
/// runs incremental `git maintenance run --task=...` tasks under single-flight
/// deduplication, cancellation, bounded timeouts, and background priority.
pub fn run_scheduled_maintenance(
    repo_path: &str,
    thresholds: MaintenanceThresholds,
) -> Result<MaintenanceRunOutcome, CommandError> {
    let started = Instant::now();
    let repo = match git_cli::validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(err) if crate::repository_trust::refused(err.message()) => {
            return Ok(MaintenanceRunOutcome::skipped(
                MaintenanceSkipReason::Untrusted,
                started,
            ));
        }
        Err(err) => return Err(err),
    };
    if crate::repository_trust::require(&repo).is_err() {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::Untrusted,
            started,
        ));
    }
    let (private, common) = crate::repository_trust::git_directories(&repo)?;

    // Fail closed on partial clones (matching commit_graph_write_refusal).
    match crate::engine::provenance::is_partial_clone(&repo) {
        Ok(false) => {}
        Ok(true) | Err(_) => {
            return Ok(MaintenanceRunOutcome::skipped(
                MaintenanceSkipReason::PartialClone,
                started,
            ));
        }
    }

    if !git_cli::git_supports(MIN_MAINTENANCE_GIT) {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::GitTooOld,
            started,
        ));
    }

    // Respect gc.auto=0, maintenance.auto=false, and unreadable config.
    let advice = crate::storage::tuning_advice_fresh(&repo, &private, &common);
    let report = &advice.report;
    if report.config_note.is_some() {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::ConfigUnreadable,
            started,
        ));
    }
    if report.objects.gc_auto == Some(0) {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::GcAutoDisabled,
            started,
        ));
    }
    if report
        .maintenance
        .auto
        .as_deref()
        .is_some_and(|v| !config_true(v))
    {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::MaintenanceAutoDisabled,
            started,
        ));
    }

    if within_cooldown(&common, thresholds.cooldown) && !scheduled_maintenance_running(&common) {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::Cooldown,
            started,
        ));
    }

    let mut loose_objects = report.objects.loose_objects.unwrap_or(0);
    if loose_objects < thresholds.min_loose_objects && thresholds.min_loose_objects < 256 {
        loose_objects = count_loose_objects_small_cap(&common, thresholds.min_loose_objects);
    }
    let pack_count = report.objects.packs.unwrap_or(0);
    let loose_refs = count_loose_refs(&common, thresholds.min_loose_refs.max(1));
    let cg_report = commit_graph::inspect(&repo, &private, &common);
    let cg_needs_refresh = matches!(
        cg_report.state,
        commit_graph::CommitGraphState::Missing | commit_graph::CommitGraphState::Stale
    );
    let tasks = select_tasks(
        loose_objects,
        pack_count,
        loose_refs,
        cg_needs_refresh,
        thresholds,
    );
    if tasks.is_empty() {
        return Ok(MaintenanceRunOutcome::skipped(
            MaintenanceSkipReason::BelowThresholds,
            started,
        ));
    }

    let ran = std::cell::Cell::new(false);
    let mut answer = flights().run(common.clone(), || {
        ran.set(true);
        execute_tasks(&repo, &common, &tasks, thresholds, started)
    });
    if let (false, Ok(outcome)) = (ran.get(), answer.as_mut()) {
        outcome.joined = true;
    }
    answer
}

fn execute_tasks(
    repo: &Path,
    common: &Path,
    tasks: &[MaintenanceTask],
    thresholds: MaintenanceThresholds,
    started: Instant,
) -> Flight {
    let (_reg, flag) = CancelRegistration::register(common);
    let mut results = Vec::with_capacity(tasks.len());
    let mut cancelled = false;
    let mut deferred = false;

    for &task in tasks {
        if flag.load(Ordering::SeqCst) {
            cancelled = true;
            results.push(MaintenanceTaskResult {
                task,
                status: MaintenanceTaskStatus::Cancelled,
                elapsed_ms: 0,
                note: None,
            });
            break;
        }
        let Some(remaining) = thresholds.total_budget.checked_sub(started.elapsed()) else {
            results.push(MaintenanceTaskResult {
                task,
                status: MaintenanceTaskStatus::TimedOut,
                elapsed_ms: 0,
                note: Some("maintenance budget exhausted".to_string()),
            });
            break;
        };
        let timeout = remaining.min(thresholds.task_timeout);
        if timeout.is_zero() {
            results.push(MaintenanceTaskResult {
                task,
                status: MaintenanceTaskStatus::TimedOut,
                elapsed_ms: 0,
                note: Some("maintenance budget exhausted".to_string()),
            });
            break;
        }

        let task_started = Instant::now();
        let argv = task.argv();
        let run = with_background_processes(|| {
            git_cli::without_lazy_fetch(|| {
                git_cli::git_observed(
                    repo,
                    argv,
                    timeout,
                    OUTPUT_CAP,
                    &mut CancelObserver(Arc::clone(&flag)),
                )
            })
        });
        let elapsed_ms = u64::try_from(task_started.elapsed().as_millis()).unwrap_or(u64::MAX);

        match run {
            Ok(out) if out.success => {
                results.push(MaintenanceTaskResult {
                    task,
                    status: MaintenanceTaskStatus::Succeeded,
                    elapsed_ms,
                    note: None,
                });
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let status = if flag.load(Ordering::SeqCst) {
                    cancelled = true;
                    MaintenanceTaskStatus::Cancelled
                } else {
                    MaintenanceTaskStatus::Failed
                };
                results.push(MaintenanceTaskResult {
                    task,
                    status,
                    elapsed_ms,
                    note: (!stderr.is_empty()).then_some(stderr),
                });
                if cancelled {
                    break;
                }
            }
            Err(err) if flag.load(Ordering::SeqCst) => {
                cancelled = true;
                results.push(MaintenanceTaskResult {
                    task,
                    status: MaintenanceTaskStatus::Cancelled,
                    elapsed_ms,
                    note: Some(err.message().to_string()),
                });
                break;
            }
            Err(err)
                if is_deferred_under_load(err.message()) || is_slot_wait_timeout(err.message()) =>
            {
                deferred = true;
                results.push(MaintenanceTaskResult {
                    task,
                    status: MaintenanceTaskStatus::Deferred,
                    elapsed_ms,
                    note: Some(err.message().to_string()),
                });
                break;
            }
            Err(err) => {
                let msg = err.message().to_string();
                let status = if msg.to_ascii_lowercase().contains("timed out") {
                    MaintenanceTaskStatus::TimedOut
                } else {
                    MaintenanceTaskStatus::Failed
                };
                results.push(MaintenanceTaskResult {
                    task,
                    status,
                    elapsed_ms,
                    note: Some(msg),
                });
            }
        }
    }

    if !cancelled && !deferred {
        record_run_completed(common);
    }

    Ok(MaintenanceRunOutcome {
        skipped: deferred.then_some(MaintenanceSkipReason::DeferredUnderLoad),
        joined: false,
        cancelled,
        tasks: results,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// Fire-and-forget background trigger for automatic maintenance on a trusted
/// repository. Cheaply skips if maintenance is already running or within the
/// cooldown window, and otherwise spawns a supervised one-shot worker thread.
pub fn trigger_background_maintenance(repo_path: PathBuf) {
    let Ok(repo) = git_cli::validate_repo(&repo_path.to_string_lossy()) else {
        return;
    };
    if crate::repository_trust::require(&repo).is_err() {
        return;
    }
    let Ok((_, common)) = crate::repository_trust::git_directories(&repo) else {
        return;
    };
    let thresholds = MaintenanceThresholds::default();
    if scheduled_maintenance_running(&common) || within_cooldown(&common, thresholds.cooldown) {
        return;
    }
    let path_str = repo.to_string_lossy().into_owned();
    let _ = crate::supervisor::spawn_one_of_many("git-maintenance", "git_maintenance", move || {
        let _ = run_scheduled_maintenance(&path_str, thresholds);
    });
}
