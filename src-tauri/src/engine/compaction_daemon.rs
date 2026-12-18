//! Coordinated background object-store compaction daemon.
//!
//! Monitors loose object count, packfile count, and commit-graph state/age per
//! trusted repository (keyed by `resolve_git_common_dir`) and executes bounded
//! maintenance time slices coordinated with [`RepoWriterCoordinator`] so
//! background compaction never collides with active ref-update batches.
//!
//! Guardrails (fail-closed):
//! - Never runs on untrusted repositories (`repository_trust::require`).
//! - Never runs on partial clones (`provenance::is_partial_clone`).
//! - Never runs when `gc.auto=0` or `maintenance.auto=false`.
//! - Never modifies any user `git config` file.

use crate::engine::git_cli::{git_with_timeout, resolve_git_common_dir, without_lazy_fetch};
use crate::engine::git_reader::config_entries_fresh;
use crate::engine::process::with_background_processes;
use crate::engine::ref_writer::repo_writer_coordinator;
use crate::ipc_error::CommandError;
use crate::storage::commit_graph::{self, CommitGraphState};
use crate::storage::repo_tuning::{config_true, MAINTENANCE_MIN_LOOSE_OBJECTS};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Default packfile count threshold matching Git's `gc.autoPackLimit` default.
pub const DEFAULT_PACKFILE_THRESHOLD: u64 = 50;
/// Default maximum commit-graph age before refreshing split commit-graphs.
pub const DEFAULT_COMMIT_GRAPH_MAX_AGE: Duration = Duration::from_secs(3600);
/// Default background polling interval per trusted repository.
pub const DEFAULT_COMPACTION_POLL_INTERVAL: Duration = Duration::from_secs(300);
/// Default bounded time slice per maintenance plumbing invocation.
pub const DEFAULT_COMPACTION_SLICE_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration governing when and how the compaction daemon runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionConfig {
    pub loose_object_threshold: u64,
    pub packfile_threshold: u64,
    pub commit_graph_max_age: Duration,
    pub poll_interval: Duration,
    pub slice_timeout: Duration,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            loose_object_threshold: MAINTENANCE_MIN_LOOSE_OBJECTS,
            packfile_threshold: DEFAULT_PACKFILE_THRESHOLD,
            commit_graph_max_age: DEFAULT_COMMIT_GRAPH_MAX_AGE,
            poll_interval: DEFAULT_COMPACTION_POLL_INTERVAL,
            slice_timeout: DEFAULT_COMPACTION_SLICE_TIMEOUT,
        }
    }
}

/// Snapshot of object-store metrics inspected by the compaction daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionMetrics {
    pub loose_objects: u64,
    pub packfiles: u64,
    pub commit_graph_state: CommitGraphState,
    pub commit_graph_age: Option<Duration>,
}

/// Why a compaction cycle was skipped without spawning maintenance tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionSkipReason {
    Untrusted,
    PartialClone,
    GcAutoDisabled,
    MaintenanceAutoDisabled,
    BelowThresholds,
    WriterBusy,
}

/// Summary of one compaction evaluation/execution cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionRunReport {
    pub skipped: Option<CompactionSkipReason>,
    pub commit_graph_ran: bool,
    pub loose_objects_ran: bool,
    pub midx_ran: bool,
    pub incremental_repack_ran: bool,
    pub metrics_before: Option<CompactionMetrics>,
    pub metrics_after: Option<CompactionMetrics>,
}

impl CompactionRunReport {
    fn skipped(reason: CompactionSkipReason) -> Self {
        Self {
            skipped: Some(reason),
            commit_graph_ran: false,
            loose_objects_ran: false,
            midx_ran: false,
            incremental_repack_ran: false,
            metrics_before: None,
            metrics_after: None,
        }
    }
}

/// Evaluates guardrails and executes one bounded, coordinated compaction pass
/// for `repo`. Never writes any `git config` key.
pub fn run_compaction_once(
    repo: &Path,
    config: CompactionConfig,
) -> Result<CompactionRunReport, CommandError> {
    if crate::repository_trust::require(repo).is_err() {
        return Ok(CompactionRunReport::skipped(
            CompactionSkipReason::Untrusted,
        ));
    }
    match crate::engine::provenance::is_partial_clone(repo) {
        Ok(false) => {}
        Ok(true) | Err(_) => {
            return Ok(CompactionRunReport::skipped(
                CompactionSkipReason::PartialClone,
            ));
        }
    }
    if let Some(reason) = check_config_opt_out(repo) {
        return Ok(CompactionRunReport::skipped(reason));
    }

    let (private, common) = crate::repository_trust::git_directories(repo)?;
    let before = inspect_metrics(repo, &private, &common, config.loose_object_threshold);

    let needs_commit_graph = before.commit_graph_state.offers_write()
        || before
            .commit_graph_age
            .is_some_and(|age| age >= config.commit_graph_max_age);
    let needs_loose_pack = before.loose_objects >= config.loose_object_threshold;
    let needs_repack = before.packfiles >= config.packfile_threshold;

    if !needs_commit_graph && !needs_loose_pack && !needs_repack {
        let mut report = CompactionRunReport::skipped(CompactionSkipReason::BelowThresholds);
        report.metrics_before = Some(before);
        return Ok(report);
    }

    let coordinator = repo_writer_coordinator(repo);
    let mut report = CompactionRunReport {
        skipped: None,
        commit_graph_ran: false,
        loose_objects_ran: false,
        midx_ran: false,
        incremental_repack_ran: false,
        metrics_before: Some(before),
        metrics_after: None,
    };

    let mut any_attempted = false;

    if needs_commit_graph {
        any_attempted = true;
        if let Some(res) = run_maintenance_slice(
            &coordinator,
            repo,
            config.slice_timeout,
            &["maintenance", "run", "--task=commit-graph"],
        ) {
            res?;
            report.commit_graph_ran = true;
        } else {
            report.skipped = Some(CompactionSkipReason::WriterBusy);
            return Ok(report);
        }
    }

    if needs_loose_pack {
        any_attempted = true;
        // Git's `loose-objects` maintenance task packs loose objects on pass 1 and
        // prunes already-packed loose objects on pass 2; run each pass in its own
        // bounded slice so waiting ref batches can interleave between slices.
        if let Some(res) = run_maintenance_slice(
            &coordinator,
            repo,
            config.slice_timeout,
            &["maintenance", "run", "--task=loose-objects"],
        ) {
            res?;
            report.loose_objects_ran = true;
        } else {
            report.skipped = Some(CompactionSkipReason::WriterBusy);
            return Ok(report);
        }

        if let Some(res) = run_maintenance_slice(
            &coordinator,
            repo,
            config.slice_timeout,
            &["maintenance", "run", "--task=loose-objects"],
        ) {
            res?;
        }
    }

    if needs_loose_pack || needs_repack {
        any_attempted = true;
        if let Some(res) = run_maintenance_slice(
            &coordinator,
            repo,
            config.slice_timeout,
            &["multi-pack-index", "write", "--no-progress"],
        ) {
            res?;
            report.midx_ran = true;
        } else {
            report.skipped = Some(CompactionSkipReason::WriterBusy);
            return Ok(report);
        }
    }

    if needs_repack {
        any_attempted = true;
        if let Some(res) = run_maintenance_slice(
            &coordinator,
            repo,
            config.slice_timeout,
            &["maintenance", "run", "--task=incremental-repack"],
        ) {
            res?;
            report.incremental_repack_ran = true;
        } else {
            report.skipped = Some(CompactionSkipReason::WriterBusy);
            return Ok(report);
        }
    }

    if any_attempted {
        report.metrics_after = Some(inspect_metrics(
            repo,
            &private,
            &common,
            config.loose_object_threshold,
        ));
    }

    Ok(report)
}

fn run_maintenance_slice(
    coordinator: &crate::engine::ref_writer::RepoWriterCoordinator,
    repo: &Path,
    timeout: Duration,
    args: &[&str],
) -> Option<Result<(), CommandError>> {
    coordinator.try_run_maintenance(|| {
        without_lazy_fetch(|| {
            with_background_processes(|| git_with_timeout(repo, args, timeout).map(|_| ()))
        })
    })
}

fn check_config_opt_out(repo: &Path) -> Option<CompactionSkipReason> {
    // Fail closed if effective config cannot be read.
    let Ok(entries) = config_entries_fresh(repo) else {
        return Some(CompactionSkipReason::MaintenanceAutoDisabled);
    };
    if let Some(gc_auto) = entries
        .iter()
        .rev()
        .find(|e| e.key == "gc.auto" && e.scope != crate::engine::git_reader::ConfigScope::Command)
    {
        if parse_git_unsigned(&gc_auto.value) == Some(0) {
            return Some(CompactionSkipReason::GcAutoDisabled);
        }
    }
    if let Some(maint_auto) = entries.iter().rev().find(|e| {
        e.key == "maintenance.auto" && e.scope != crate::engine::git_reader::ConfigScope::Command
    }) {
        if !config_true(&maint_auto.value) {
            return Some(CompactionSkipReason::MaintenanceAutoDisabled);
        }
    }
    None
}

fn parse_git_unsigned(value: &str) -> Option<u64> {
    let value = value.trim();
    let (digits, factor) = if let Some(digits) = value.strip_suffix(['k', 'K']) {
        (digits, 1u64 << 10)
    } else if let Some(digits) = value.strip_suffix(['m', 'M']) {
        (digits, 1 << 20)
    } else if let Some(digits) = value.strip_suffix(['g', 'G']) {
        (digits, 1 << 30)
    } else {
        (value, 1)
    };
    digits.trim().parse::<u64>().ok()?.checked_mul(factor)
}

fn inspect_metrics(
    repo: &Path,
    private: &Path,
    common: &Path,
    loose_threshold: u64,
) -> CompactionMetrics {
    let loose_objects = count_loose_objects(common, loose_threshold);
    let packfiles = count_packfiles(common);
    let cg_report = commit_graph::inspect(repo, private, common);
    let commit_graph_age = commit_graph_age(common);
    CompactionMetrics {
        loose_objects,
        packfiles,
        commit_graph_state: cg_report.state,
        commit_graph_age,
    }
}

/// Counts loose objects in `<common>/objects`.
///
/// Uses Git's O(1)-bucket `objects/17 * 256` estimate when `threshold >= 512` and
/// `objects/17` is populated, falling back to an exact bounded scan across
/// `objects/00..ff` (stopping once `threshold` is reached) for small thresholds.
fn count_loose_objects(common: &Path, threshold: u64) -> u64 {
    let objects_dir = common.join("objects");
    if threshold >= 512 {
        let bucket_17 = objects_dir.join("17");
        if let Ok(entries) = std::fs::read_dir(&bucket_17) {
            let count = entries
                .filter_map(Result::ok)
                .filter(|e| e.file_name().len() == 38 || e.file_name().len() == 62)
                .count() as u64;
            if count > 0 {
                return count.saturating_mul(256);
            }
        }
    }

    let mut total = 0u64;
    let cap = threshold.saturating_add(1);
    for byte in 0u8..=255u8 {
        let bucket = objects_dir.join(format!("{byte:02x}"));
        let Ok(entries) = std::fs::read_dir(&bucket) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let len = entry.file_name().len();
            if len == 38 || len == 62 {
                total = total.saturating_add(1);
                if total >= cap {
                    return total;
                }
            }
        }
    }
    total
}

fn count_packfiles(common: &Path) -> u64 {
    let pack_dir = common.join("objects").join("pack");
    let Ok(entries) = std::fs::read_dir(&pack_dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "pack"))
        .count() as u64
}

fn commit_graph_age(common: &Path) -> Option<Duration> {
    let info_dir = common.join("objects").join("info");
    let chain = info_dir.join("commit-graphs").join("commit-graph-chain");
    let single = info_dir.join("commit-graph");
    let meta = std::fs::metadata(&chain)
        .or_else(|_| std::fs::metadata(&single))
        .ok()?;
    let modified = meta.modified().ok()?;
    SystemTime::now().duration_since(modified).ok()
}

struct DaemonHandle {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
}

impl DaemonHandle {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.wake;
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cvar.notify_all();
    }
}

fn daemon_registry() -> &'static Mutex<HashMap<PathBuf, DaemonHandle>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, DaemonHandle>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Ensures a background compaction daemon is running for `repo`'s common git directory.
///
/// Safe to call repeatedly; at most one daemon thread runs per repository.
pub fn ensure_compaction_daemon_started(repo: &Path, config: CompactionConfig) {
    let common = match resolve_git_common_dir(repo) {
        Ok(dir) => dir,
        Err(_) => return,
    };
    let mut registry = daemon_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if registry.contains_key(&common) {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(()), Condvar::new()));
    let thread_stop = Arc::clone(&stop);
    let thread_wake = Arc::clone(&wake);
    let repo_owned = repo.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("waylode-compaction-daemon".to_string())
        .spawn(move || {
            let (lock, cvar) = &*thread_wake;
            while !thread_stop.load(Ordering::SeqCst) {
                let guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = cvar.wait_timeout(guard, config.poll_interval);
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let _ = run_compaction_once(&repo_owned, config);
            }
        });
    if spawned.is_ok() {
        registry.insert(common, DaemonHandle { stop, wake });
    }
}

/// Stops the background compaction daemon for `repo`'s common git directory, if running.
pub fn stop_compaction_daemon(repo: &Path) {
    let Ok(common) = resolve_git_common_dir(repo) else {
        return;
    };
    let handle = daemon_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&common);
    if let Some(handle) = handle {
        handle.request_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::{git_text, validate_repo};

    fn init_repo_with_loose_objects(extra_commits: usize) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_text(dir.path(), &["config", "user.email", "test@example.com"]).expect("config email");
        git_text(dir.path(), &["config", "user.name", "Test User"]).expect("config name");
        git_text(dir.path(), &["config", "commit.gpgsign", "false"]).expect("config gpgsign");
        // Override the hermetic test harness's global GIT_MAINTENANCE_PIN
        // (gc.auto=0, maintenance.auto=false) so individual tests control opt-out explicitly.
        git_text(dir.path(), &["config", "--local", "gc.auto", "6700"]).expect("config gc.auto");
        git_text(
            dir.path(),
            &["config", "--local", "maintenance.auto", "true"],
        )
        .expect("config maintenance.auto");
        for i in 0..extra_commits {
            let file = format!("file-{i}.txt");
            std::fs::write(dir.path().join(&file), format!("content-{i}\n")).expect("write");
            git_text(dir.path(), &["add", &file]).expect("add");
            git_text(dir.path(), &["commit", "-q", "-m", &format!("commit {i}")]).expect("commit");
        }
        let repo = validate_repo(dir.path().to_str().unwrap()).expect("validate_repo");
        (dir, repo)
    }

    fn trust_temp_repo(repo: &Path) {
        let preview = crate::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect");
        crate::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, false)
            .expect("grant trust");
    }

    #[test]
    fn compaction_daemon_packs_loose_objects_and_writes_split_commit_graph_on_trusted_repo() {
        let (_dir, repo) = init_repo_with_loose_objects(6);
        trust_temp_repo(&repo);

        let config = CompactionConfig {
            loose_object_threshold: 5,
            packfile_threshold: 50,
            commit_graph_max_age: DEFAULT_COMMIT_GRAPH_MAX_AGE,
            poll_interval: DEFAULT_COMPACTION_POLL_INTERVAL,
            slice_timeout: DEFAULT_COMPACTION_SLICE_TIMEOUT,
        };

        let report = run_compaction_once(&repo, config).expect("run_compaction_once");
        assert_eq!(
            report.skipped, None,
            "trusted repo should compact: {report:?}"
        );
        assert!(report.commit_graph_ran, "split commit-graph should run");
        assert!(report.loose_objects_ran, "loose-objects packing should run");
        assert!(report.midx_ran, "multi-pack-index write should run");

        let common = resolve_git_common_dir(&repo).expect("common dir");
        assert!(
            common
                .join("objects/info/commit-graphs/commit-graph-chain")
                .is_file(),
            "split commit-graph chain must exist"
        );
        assert!(
            count_packfiles(&common) >= 1,
            "packfile must be created by loose-objects task"
        );
        assert!(
            report.metrics_after.as_ref().unwrap().loose_objects
                < report.metrics_before.as_ref().unwrap().loose_objects,
            "loose object count should decrease after compaction: {report:?}"
        );

        let _ = crate::repository_trust::revoke(repo.to_str().unwrap());
    }

    #[test]
    fn compaction_daemon_skips_untrusted_partial_clone_and_gc_auto_zero_repos() {
        let config = CompactionConfig {
            loose_object_threshold: 1,
            ..CompactionConfig::default()
        };

        // 1. Untrusted repository must be skipped.
        let (_untrusted_dir, untrusted_repo) = init_repo_with_loose_objects(2);
        let _ = crate::repository_trust::revoke(untrusted_repo.to_str().unwrap());
        let untrusted_report = run_compaction_once(&untrusted_repo, config).expect("untrusted run");
        assert_eq!(
            untrusted_report.skipped,
            Some(CompactionSkipReason::Untrusted)
        );
        assert!(!untrusted_report.commit_graph_ran);
        assert!(!untrusted_report.loose_objects_ran);

        // 2. Trusted repository with gc.auto=0 must be skipped.
        let (_gc_off_dir, gc_off_repo) = init_repo_with_loose_objects(2);
        git_text(&gc_off_repo, &["config", "--local", "gc.auto", "0"]).expect("gc.auto=0");
        trust_temp_repo(&gc_off_repo);
        let gc_off_report = run_compaction_once(&gc_off_repo, config).expect("gc.auto=0 run");
        assert_eq!(
            gc_off_report.skipped,
            Some(CompactionSkipReason::GcAutoDisabled)
        );
        assert!(!gc_off_report.commit_graph_ran);
        assert!(!gc_off_report.loose_objects_ran);
        let _ = crate::repository_trust::revoke(gc_off_repo.to_str().unwrap());

        // 3. Trusted repository with maintenance.auto=false must be skipped.
        let (_maint_off_dir, maint_off_repo) = init_repo_with_loose_objects(2);
        git_text(
            &maint_off_repo,
            &["config", "--local", "maintenance.auto", "false"],
        )
        .expect("maintenance.auto=false");
        trust_temp_repo(&maint_off_repo);
        let maint_off_report =
            run_compaction_once(&maint_off_repo, config).expect("maintenance.auto=false run");
        assert_eq!(
            maint_off_report.skipped,
            Some(CompactionSkipReason::MaintenanceAutoDisabled)
        );
        let _ = crate::repository_trust::revoke(maint_off_repo.to_str().unwrap());

        // 4. Trusted partial clone (promisor remote) must be skipped.
        let (_partial_dir, partial_repo) = init_repo_with_loose_objects(2);
        git_text(
            &partial_repo,
            &["config", "--local", "extensions.partialclone", "origin"],
        )
        .expect("partialclone ext");
        git_text(
            &partial_repo,
            &["config", "--local", "remote.origin.promisor", "true"],
        )
        .expect("promisor");
        git_text(
            &partial_repo,
            &[
                "config",
                "--local",
                "remote.origin.partialclonefilter",
                "blob:none",
            ],
        )
        .expect("partialclonefilter");
        trust_temp_repo(&partial_repo);
        let partial_report = run_compaction_once(&partial_repo, config).expect("partial clone run");
        assert_eq!(
            partial_report.skipped,
            Some(CompactionSkipReason::PartialClone)
        );
        assert!(!partial_report.commit_graph_ran);
        assert!(!partial_report.loose_objects_ran);
        let _ = crate::repository_trust::revoke(partial_repo.to_str().unwrap());
    }
}
