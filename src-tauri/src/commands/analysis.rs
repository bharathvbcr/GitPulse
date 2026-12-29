// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repository analysis: pulse, coverage, dependency health, secrets, storage, hygiene.

use super::*;
use crate::analyzer::coverage::ArtifactLocations;
use crate::ipc_error::CommandError;
use std::path::Path;

type CoverageScan = Result<(CoverageReport, ArtifactLocations), CommandError>;
type CoverageFlights = crate::singleflight::SingleFlight<String, CoverageScan>;

/// Panels and the coverage artifact watcher can ask for the same scan at once.
fn coverage_flights() -> &'static CoverageFlights {
    static FLIGHTS: std::sync::OnceLock<CoverageFlights> = std::sync::OnceLock::new();
    FLIGHTS.get_or_init(CoverageFlights::default)
}

/// Joins the scan of `repo_path` already running, or runs one.
///
/// A generate step rescans to see what it produced, so a joined scan that
/// started before the report was written is no answer. It is taken only while
/// the reports it read are still the ones on disk. Otherwise this asks again:
/// a flight answers a moment before it is retired, so the next one joined can
/// still be the same one.
fn scan_coverage_once(
    flights: &CoverageFlights,
    repo_path: &str,
    scan: impl Fn() -> CoverageScan,
) -> CoverageScan {
    loop {
        let started_here = std::cell::Cell::new(false);
        let answer = flights.run(repo_path.to_string(), || {
            started_here.set(true);
            scan()
        });
        let predates_the_reports = !started_here.get()
            && matches!(&answer, Ok((_, locations)) if !locations.still_current(Path::new(repo_path)));
        if !predates_the_reports {
            return answer;
        }
    }
}

#[tauri::command(async)]
pub async fn cmd_get_pulse_report(
    repo_path: String,
    max_commits: Option<usize>,
) -> Result<PulseReport, IpcError> {
    off_thread(move || GitReader::pulse_report(&repo_path, max_commits)).await
}

#[tauri::command(async)]
pub async fn cmd_get_knowledge_report(
    repo_path: String,
    max_files: Option<usize>,
) -> Result<KnowledgeReport, IpcError> {
    off_thread(move || GitReader::knowledge_report(&repo_path, max_files)).await
}

#[tauri::command(async)]
pub async fn cmd_get_dora_report(
    repo_path: String,
    window_days: Option<u32>,
) -> Result<DoraReport, IpcError> {
    off_thread(move || GitReader::dora_report(&repo_path, window_days)).await
}

#[tauri::command(async)]
pub async fn cmd_record_pulse_snapshot(
    repo_path: String,
    snapshot: crate::ledger::PulseSnapshotInput,
) -> Result<(), IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
            .map_err(|error| error.to_string())?;
        crate::ledger::save_pulse_snapshot(&address.anchor, &snapshot)
            .map_err(|error| error.to_string())
            .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_pulse_snapshots(
    repo_path: String,
    limit: Option<usize>,
) -> Result<Vec<crate::ledger::PulseSnapshotEntry>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
            .map_err(|error| error.to_string())?;
        crate::ledger::get_pulse_snapshots(&address.anchor, limit)
            .map_err(|error| error.to_string())
            .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_scan_coverage(
    app: AppHandle,
    state: State<'_, WatcherState>,
    repo_path: String,
) -> Result<CoverageReport, IpcError> {
    let watcher_state = state.inner().clone();
    off_thread(move || {
        let (report, locations) = scan_coverage_once(coverage_flights(), &repo_path, || {
            CoverageScanner::scan_for_watch(&repo_path)
        })?;
        // A repository on screen hears about the next report written there.
        crate::watcher::coverage_watch::follow(&app, &watcher_state, &repo_path, locations);
        Ok(report)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_file_coverage(
    repo_path: String,
    file_path: String,
) -> Result<FileCoverage, IpcError> {
    off_thread(move || CoverageScanner::file_coverage(&repo_path, &file_path)).await
}

type DepsFlights =
    crate::singleflight::SingleFlight<String, Result<DepsHealthReport, CommandError>>;

/// A scan can spawn every auditor and wait on the registry, so a second panel
/// or a re-click while one runs must join it, not start another full audit of
/// the same repository.
fn deps_flights() -> &'static DepsFlights {
    static FLIGHTS: std::sync::OnceLock<DepsFlights> = std::sync::OnceLock::new();
    FLIGHTS.get_or_init(DepsFlights::default)
}

fn scan_deps_once<F>(
    flights: &DepsFlights,
    repo_path: &str,
    scan: F,
) -> Result<DepsHealthReport, CommandError>
where
    F: FnOnce() -> Result<DepsHealthReport, CommandError>,
{
    flights.run(repo_path.to_string(), scan)
}

#[tauri::command(async)]
pub async fn cmd_scan_deps_health(repo_path: String) -> Result<DepsHealthReport, IpcError> {
    off_thread(move || scan_deps_once(deps_flights(), &repo_path, || DepsScanner::scan(&repo_path)))
        .await
}

/// On-demand secrets scan of the working tree.
///
/// The in-process scanner always answers. `second_opinion` (absent means
/// false) is set by a person's Rescan click only: it then also runs
/// Kingfisher, when installed, and merges its findings. An automatic scan
/// starts no process. A failed Kingfisher never changes the in-process result;
/// the report says it was unavailable and why. Kingfisher stdout is parsed in
/// memory and dropped, never logged. A scan that skipped inputs is `partial`;
/// no failure or gap is ever implied clean.
///
/// `include_history` (absent means false) also reads the commits HEAD, the
/// local branches and the tags reach, within bounds; a history read in part,
/// or not at all, makes the scan `partial`.
#[tauri::command(async)]
pub async fn cmd_scan_secrets(
    repo_path: String,
    second_opinion: Option<bool>,
    include_history: Option<bool>,
) -> Result<crate::secrets::SecretsReport, IpcError> {
    off_thread(move || {
        crate::secrets::scan_working_tree(
            &repo_path,
            second_opinion.unwrap_or(false),
            include_history.unwrap_or(false),
        )
    })
    .await
}

/// Full disk-usage scan of the repository (git internals, build/cache
/// artifacts, large files, worktrees, stale-branch weight). The walk is
/// budgeted and never follows symlinks; see `crate::storage`.
#[tauri::command(async)]
pub async fn cmd_storage_scan(
    repo_path: String,
) -> Result<crate::storage::StorageReport, IpcError> {
    off_thread(move || crate::storage::scan_storage(&repo_path)).await
}

/// Linked worktrees nobody is using, with what removing each would free.
/// Read-only: removal is the person's click through `cmd_remove_worktree`.
/// The idle threshold is the cleaner policy's `worktree_idle_days`, so the
/// report and the opt-in prune scope judge staleness the same way.
#[tauri::command(async)]
pub async fn cmd_storage_stale_worktrees(
    repo_path: String,
) -> Result<crate::storage::stale_worktrees::StaleWorktreeReport, IpcError> {
    off_thread(move || {
        let idle_days = crate::storage::hygiene::global::service()?
            .state()?
            .config
            .scopes
            .worktree_idle_days;
        crate::storage::stale_worktrees::stale_worktrees(&repo_path, idle_days)
    })
    .await
}

/// What the Storage panel's "Write commit-graph" click would run: the exact
/// argv and the common directory it writes under. Reads files only; refused
/// when no write is offered (graph present and fresh, no history, state
/// unknown) and on an untrusted repository.
#[tauri::command(async)]
pub async fn cmd_commit_graph_write_plan(
    repo_path: String,
) -> Result<crate::storage::commit_graph::CommitGraphWritePlan, IpcError> {
    off_thread(move || GitWriter::commit_graph_write_plan(&repo_path)).await
}

/// Writes the commit-graph (Owner Decision 3). Reachable only from the Storage
/// panel's confirm click: `confirmed_argv` is the previewed line echoed back,
/// refused unless it is the one line the writer would run, and the gate judges
/// that same line before it is spawned.
#[tauri::command(async)]
pub async fn cmd_commit_graph_write(
    repo_path: String,
    confirmed_argv: Vec<String>,
) -> Result<Guarded<crate::storage::commit_graph::CommitGraphWriteOutcome>, IpcError> {
    off_thread(move || {
        // Trust, and that a write is still offered, before the gate is asked.
        GitWriter::commit_graph_write_plan(&repo_path)?;
        let argv = GitWriter::commit_graph_write_argv();
        if confirmed_argv != argv {
            return Err(format!(
                "The confirmed command `{}` is not the previewed `{}`; nothing ran",
                confirmed_argv.join(" "),
                argv.join(" ")
            )
            .into());
        }
        let policy = guard_argv(&repo_path, &argv.line())?;
        let output = GitWriter::commit_graph_write(&repo_path, &argv)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Stops the graph write running in this repository's common
/// directory. `false` when none is running.
#[tauri::command(async)]
pub async fn cmd_commit_graph_write_cancel(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || GitWriter::commit_graph_write_cancel(&repo_path)).await
}

/// What the Storage panel's tuning apply would run for `changes`: each exact
/// argv with its scope, its undo and what the person must know first. Reads
/// files and the cached config only; refused on an untrusted repository and for
/// any change that is not currently offered.
#[tauri::command(async)]
pub async fn cmd_tuning_plan(
    repo_path: String,
    changes: Vec<crate::storage::repo_tuning::TuningChange>,
) -> Result<crate::storage::repo_tuning::TuningPlan, IpcError> {
    off_thread(move || crate::engine::tuning_apply::tuning_plan(&repo_path, &changes)).await
}

/// Applies recommended git tuning (owner decision 2026-11-06). Reachable only
/// from the Storage panel's confirm click: `confirmed_argv` is the previewed
/// list echoed back, refused unless it is exactly what a fresh plan runs, and
/// the command gate judges every one of those lines before any is spawned.
#[tauri::command(async)]
pub async fn cmd_tuning_apply(
    repo_path: String,
    changes: Vec<crate::storage::repo_tuning::TuningChange>,
    confirmed_argv: Vec<Vec<String>>,
) -> Result<Guarded<crate::storage::repo_tuning::TuningOutcome>, IpcError> {
    off_thread(move || {
        // Trust, and that these changes are still offered, before the gate.
        let runnable = crate::engine::tuning_apply::tuning_runnable(&repo_path, &changes)?;
        if confirmed_argv != runnable {
            return Err(format!(
                "The confirmed commands are not the previewed ones; nothing ran. Previewed: {}",
                runnable
                    .iter()
                    .map(|argv| argv.join(" "))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
            .into());
        }
        let mut policy = no_git_verdict();
        for argv in &runnable {
            policy = match crate::storage::repo_tuning::command_for(argv) {
                Some(command) => guard_argv(&repo_path, &command.line())?,
                None => guard(&repo_path, &GitWriter::argv_refs(argv))?,
            };
        }
        let output = crate::engine::tuning_apply::tuning_apply(&repo_path, &changes, &runnable)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Stops the tuning apply running in this repository's common directory.
/// `false` when none is running.
#[tauri::command(async)]
pub async fn cmd_tuning_apply_cancel(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || crate::engine::tuning_apply::tuning_apply_cancel(&repo_path)).await
}

#[tauri::command]
pub async fn cmd_cache_inventory(
    repo_path: Option<String>,
) -> Result<crate::storage::hygiene::CacheInventory, IpcError> {
    off_thread(move || crate::storage::hygiene::cache_inventory_for_person(repo_path.as_deref()))
        .await
}

#[tauri::command]
pub async fn cmd_hygiene_prepare(
    repo_path: String,
    target: String,
    min_age_days: u32,
) -> Result<crate::storage::hygiene::HygienePlan, IpcError> {
    off_thread(move || crate::storage::hygiene::prepare(&repo_path, &target, min_age_days)).await
}

#[tauri::command]
pub async fn cmd_hygiene_cancel(repo_path: String, plan_id: String) -> Result<(), IpcError> {
    off_thread(move || crate::storage::hygiene::cancel(&repo_path, &plan_id)).await
}

#[tauri::command]
pub async fn cmd_hygiene_execute(
    repo_path: String,
    plan_id: String,
) -> Result<Guarded<crate::storage::hygiene::HygieneOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::storage::hygiene::execute_confirmed(
            &repo_path,
            &plan_id,
            |argv, path| match argv {
                Some(argv) => {
                    let command_policy = guard(
                        &repo_path,
                        &argv.iter().map(String::as_str).collect::<Vec<_>>(),
                    )?;
                    let file_policy = guard_file(&repo_path, path, "delete")?;
                    Ok(strictest_verdict(command_policy, file_policy))
                }
                None => guard_file(&repo_path, path, "delete").map_err(CommandError::from),
            },
            crate::desktop::confirm::native,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[cfg(test)]
#[path = "analysis_deps_flight_tests.rs"]
mod deps_flight_tests;

#[cfg(test)]
#[path = "analysis_coverage_flight_tests.rs"]
mod coverage_flight_tests;
