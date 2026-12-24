// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Composite local snapshot for the Work view (`cmd_work_snapshot`).
//!
//! Consolidates the local facets the Work view joins — worktrees (at
//! `ScanDepth::Dirty`), embedded dirty-file collision risk computed from that
//! same dirty scan, tasks/leases, ledger tail, grants, per-worktree parked
//! operations, batched anchor-ledger task bindings, and task scopes — into one
//! repository authentication pass and one IPC round trip.
//!
//! GitHub context (`cmd_github_context`) stays outside this snapshot so
//! network latency never delays local row paint.
//!
//! Every facet carries its own `ok` / `error` state so a failure in one facet
//! degrades only that facet instead of blanking the whole screen.

use crate::engine::git_cli::validate_repo;
use crate::engine::repo_op;
use crate::engine::worktree::{list_worktrees_scanned, ScanDeadline, ScanDepth};
use crate::engine::{RepoOperation, WorktreeInfo};
use crate::grants::GrantView;
use crate::insights::{collision_risk_from_worktrees, CollisionRisk, COLLISION_RISK_DEADLINE};
use crate::ledger::LedgerEvent;
use crate::tasks::{TaskScope, TaskView};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Default ledger window read for the Work view verdict tally.
pub const LEDGER_WINDOW: u32 = 500;

/// Strict deadline for the embedded collision facet inside [`build_work_snapshot`]
/// so slow live-session or file-claim reads degrade only `collisions` without
/// blocking local row paint.
pub const WORK_SNAPSHOT_COLLISION_DEADLINE: Duration = COLLISION_RISK_DEADLINE;

/// Bounded worker count for parallel per-worktree parked-operation probes.
const MAX_PROBE_WORKERS: usize = 4;

/// Outcome of one independent facet inside [`WorkSnapshot`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FacetResult<T> {
    pub ok: bool,
    pub value: Option<T>,
    #[serde(default)]
    pub error: Option<String>,
}

impl<T> FacetResult<T> {
    pub fn ok(value: T) -> Self {
        Self {
            ok: true,
            value: Some(value),
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            value: None,
            error: Some(error.into()),
        }
    }

    pub fn partial(value: T, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            value: Some(value),
            error: Some(error.into()),
        }
    }
}

/// Parked-operation probe results across non-bare worktrees.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OperationsFacet {
    /// Probed worktree path -> parked operation (or `None` when idle).
    /// Worktrees whose probe failed or exceeded the configured `max_snapshot_worktrees` probe limit are
    /// omitted so the projection can distinguish "idle" from "unchecked".
    pub by_path: HashMap<String, Option<RepoOperation>>,
    pub failed: usize,
    pub first_error: Option<String>,
    pub total_candidates: usize,
    pub probed: usize,
    pub truncated: bool,
}

/// Batched worktree -> task binding lookup results from the anchor ledger.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BindingsFacet {
    /// Worktree path -> bound task ID (unbound worktrees are omitted).
    pub by_path: HashMap<String, String>,
    pub failed: usize,
    pub first_error: Option<String>,
    pub total_worktrees: usize,
    pub looked_up: usize,
    pub truncated: bool,
}

/// Task scope / title lookup results for leased and bound tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ScopesFacet {
    pub items: Vec<TaskScope>,
    pub total_task_ids: usize,
    pub requested: usize,
    pub truncated: bool,
}

/// Explicit truncation metadata for every bounded sweep in [`WorkSnapshot`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkSnapshotTruncation {
    pub operations_truncated: bool,
    pub operations_probed: usize,
    pub operations_total: usize,
    pub bindings_truncated: bool,
    pub bindings_looked_up: usize,
    pub bindings_total: usize,
    pub titles_truncated: bool,
    pub titles_loaded: usize,
    pub titles_total: usize,
    pub ledger_limit: u32,
}

/// Composite local snapshot returned by `cmd_work_snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkSnapshot {
    pub tasks: FacetResult<TaskView>,
    pub worktrees: FacetResult<Vec<WorktreeInfo>>,
    pub operations: FacetResult<OperationsFacet>,
    pub bindings: FacetResult<BindingsFacet>,
    pub scopes: FacetResult<ScopesFacet>,
    pub ledger: FacetResult<Vec<LedgerEvent>>,
    pub grants: FacetResult<GrantView>,
    pub collisions: FacetResult<CollisionRisk>,
    pub truncation: WorkSnapshotTruncation,
}

/// Deduplicates worktrees by `path`, keeping the first-seen position and
/// latest entry for any repeated path (matching JS `new Map(list.map(w => [w.path, w])).values()`).
fn deduplicate_worktrees(worktrees: Vec<WorktreeInfo>) -> Vec<WorktreeInfo> {
    let mut index_by_path: HashMap<String, usize> = HashMap::with_capacity(worktrees.len());
    let mut distinct: Vec<WorktreeInfo> = Vec::with_capacity(worktrees.len());
    for wt in worktrees {
        if let Some(&idx) = index_by_path.get(&wt.path) {
            distinct[idx] = wt;
        } else {
            index_by_path.insert(wt.path.clone(), distinct.len());
            distinct.push(wt);
        }
    }
    distinct
}

/// One worktree path and what probing it for a parked operation found.
type ProbeOutcome = (String, Result<Option<RepoOperation>, String>);

/// Probes up to `max_probes` non-bare worktrees for parked git
/// operations using a bounded worker pool.
fn probe_operations(worktrees: &[WorktreeInfo], max_probes: usize) -> FacetResult<OperationsFacet> {
    let candidates: Vec<&str> = worktrees
        .iter()
        .filter(|w| !w.is_bare)
        .map(|w| w.path.as_str())
        .collect();
    let total_candidates = candidates.len();
    let probes = &candidates[..total_candidates.min(max_probes)];
    let probed = probes.len();
    let truncated = total_candidates > probed;

    if probes.is_empty() {
        return FacetResult::ok(OperationsFacet {
            by_path: HashMap::new(),
            failed: 0,
            first_error: None,
            total_candidates,
            probed,
            truncated,
        });
    }

    let worker_count = probed.clamp(1, MAX_PROBE_WORKERS);
    let next_idx = AtomicUsize::new(0);
    let results: Vec<Vec<ProbeOutcome>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= probes.len() {
                        break;
                    }
                    let path = probes[idx];
                    let outcome =
                        repo_op::detect(std::path::Path::new(path)).map_err(|e| e.into_message());
                    local.push((path.to_string(), outcome));
                }
                local
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });

    let mut by_path = HashMap::with_capacity(probed);
    let mut failed = 0usize;
    let mut first_error: Option<String> = None;
    for chunk in results {
        for (path, outcome) in chunk {
            match outcome {
                Ok(op) => {
                    by_path.insert(path, op);
                }
                Err(err) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }
    }

    let facet = OperationsFacet {
        by_path,
        failed,
        first_error: first_error.clone(),
        total_candidates,
        probed,
        truncated,
    };

    if failed > 0 {
        let why = first_error
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let plural = if failed == 1 { "" } else { "s" };
        FacetResult::partial(
            facet,
            format!("couldn't read parked operations for {failed} worktree{plural}{why}"),
        )
    } else {
        FacetResult::ok(facet)
    }
}

/// Resolves task bindings for up to `max_lookups` worktrees in one
/// anchor-ledger pass.
fn lookup_bindings(
    anchor: Result<&str, &str>,
    worktrees: &[WorktreeInfo],
    max_lookups: usize,
) -> FacetResult<BindingsFacet> {
    let total_worktrees = worktrees.len();
    let looked_up = total_worktrees.min(max_lookups);
    let truncated = total_worktrees > looked_up;

    if looked_up == 0 {
        return FacetResult::ok(BindingsFacet {
            by_path: HashMap::new(),
            failed: 0,
            first_error: None,
            total_worktrees,
            looked_up,
            truncated,
        });
    }

    let looked_paths: Vec<String> = worktrees[..looked_up]
        .iter()
        .map(|w| w.path.clone())
        .collect();

    let anchor_str = match anchor {
        Ok(a) => a,
        Err(err) => {
            let facet = BindingsFacet {
                by_path: HashMap::new(),
                failed: looked_up,
                first_error: Some(err.to_string()),
                total_worktrees,
                looked_up,
                truncated,
            };
            let plural = if looked_up == 1 { "" } else { "s" };
            return FacetResult::partial(
                facet,
                format!("couldn't read task binding for {looked_up} worktree{plural} ({err})"),
            );
        }
    };

    match crate::ledger::bindings::resolve_bindings_at_anchor(anchor_str, &looked_paths) {
        Ok(by_path) => FacetResult::ok(BindingsFacet {
            by_path,
            failed: 0,
            first_error: None,
            total_worktrees,
            looked_up,
            truncated,
        }),
        Err(err) => {
            let detail = err.to_string();
            let facet = BindingsFacet {
                by_path: HashMap::new(),
                failed: looked_up,
                first_error: Some(detail.clone()),
                total_worktrees,
                looked_up,
                truncated,
            };
            let plural = if looked_up == 1 { "" } else { "s" };
            FacetResult::partial(
                facet,
                format!("couldn't read task binding for {looked_up} worktree{plural} ({detail})"),
            )
        }
    }
}

/// Builds a complete local [`WorkSnapshot`] for `repo_path`.
///
/// Validates the repository and resolves its worktree family once, runs the
/// independent local reads concurrently (`list_worktrees_scanned`,
/// `tasks::view`, `ledger::tail`, `grants::view`), then immediately runs
/// parked-operation probes, batched anchor-ledger binding lookups, and
/// embedded single-pass collision detection in parallel, and finally fetches
/// task scopes for all leased and bound task IDs.
pub fn build_work_snapshot(repo_path: &str, ledger_limit: u32) -> WorkSnapshot {
    build_work_snapshot_with_collision_deadline(
        repo_path,
        ledger_limit,
        WORK_SNAPSHOT_COLLISION_DEADLINE,
    )
}

/// [`build_work_snapshot`] with an explicit collision-facet deadline budget.
pub fn build_work_snapshot_with_collision_deadline(
    repo_path: &str,
    ledger_limit: u32,
    collision_budget: Duration,
) -> WorkSnapshot {
    let limits = crate::tool_config::fleet_limits();
    let max_operation_probes = limits.max_snapshot_worktrees;
    let max_binding_lookups = limits.max_snapshot_worktrees;
    let max_title_lookups = limits.max_snapshot_worktrees;

    // 1. Validate repo and resolve worktree family ONCE for all anchor-backed reads.
    let anchor_result: Result<String, String> = validate_repo(repo_path)
        .map_err(|e| e.into_message())
        .and_then(|repo| {
            crate::ledger::bindings::repository_address(&repo.to_string_lossy())
                .map(|addr| addr.anchor)
                .map_err(|e| e.to_string())
        });
    let anchor_ref: Result<&str, &str> = anchor_result.as_deref().map_err(String::as_str);

    // 2. Run independent local reads concurrently on bounded worker threads.
    // As soon as `list_worktrees_scanned` finishes on the current thread, run
    // per-worktree operation probes, batched anchor-ledger binding lookups,
    // and embedded collision detection (reusing the in-memory `StatusRead`
    // results from `ScanDepth::Dirty`) in parallel without waiting for
    // `tasks`, `ledger`, or `grants`.
    let (tasks, ledger, grants, worktrees, operations, bindings, collisions) =
        std::thread::scope(|scope| {
            let tasks_handle = scope.spawn(|| match anchor_ref {
                Ok(anchor) => FacetResult::ok(crate::tasks::view(anchor)),
                Err(err) => FacetResult::err(err),
            });
            let ledger_handle = scope.spawn(|| match anchor_ref {
                Ok(anchor) => match crate::ledger::tail(anchor, 0, ledger_limit) {
                    Ok(events) => FacetResult::ok(events),
                    Err(err) => FacetResult::err(err.to_string()),
                },
                Err(err) => FacetResult::err(err),
            });
            let grants_handle = scope.spawn(|| FacetResult::ok(crate::grants::view(repo_path)));

            let (worktrees, operations, bindings, collisions) =
                match list_worktrees_scanned(repo_path, ScanDepth::Dirty) {
                    Ok(raw) => {
                        let distinct = deduplicate_worktrees(raw);
                        let (ops, binds, cols) = std::thread::scope(|wt_scope| {
                            let ops_handle = wt_scope
                                .spawn(|| probe_operations(&distinct, max_operation_probes));
                            let cols_handle = wt_scope.spawn(|| {
                                let deadline =
                                    ScanDeadline::after(Instant::now(), collision_budget);
                                let risk = collision_risk_from_worktrees(
                                    repo_path,
                                    &distinct,
                                    Some(&deadline),
                                );
                                if risk.ok {
                                    FacetResult::ok(risk)
                                } else {
                                    let err = if risk.error.is_empty() {
                                        "collision check failed".to_string()
                                    } else {
                                        risk.error.clone()
                                    };
                                    FacetResult::partial(risk, err)
                                }
                            });
                            let binds = lookup_bindings(anchor_ref, &distinct, max_binding_lookups);
                            let ops = ops_handle.join().unwrap_or_else(|_| {
                                FacetResult::err("parked-operation probe worker panicked")
                            });
                            let cols = cols_handle.join().unwrap_or_else(|_| {
                                FacetResult::err("collision scan worker panicked")
                            });
                            (ops, binds, cols)
                        });
                        (FacetResult::ok(distinct), ops, binds, cols)
                    }
                    Err(err) => {
                        let msg = err.into_message();
                        (
                            FacetResult::err(msg.clone()),
                            FacetResult::err(msg.clone()),
                            FacetResult::err(msg.clone()),
                            FacetResult::err(msg),
                        )
                    }
                };

            let tasks = tasks_handle
                .join()
                .unwrap_or_else(|_| FacetResult::err("task view worker panicked"));
            let ledger = ledger_handle
                .join()
                .unwrap_or_else(|_| FacetResult::err("ledger tail worker panicked"));
            let grants = grants_handle
                .join()
                .unwrap_or_else(|_| FacetResult::err("grants view worker panicked"));

            (
                tasks, ledger, grants, worktrees, operations, bindings, collisions,
            )
        });

    // 3. Collect unique task IDs from active leases and resolved bindings
    // (preserving lease order then worktree order to match JS `loadWork`),
    // cap at `max_title_lookups`, and fetch `tasks::scopes` once.
    let mut seen_task_ids: HashSet<String> = HashSet::new();
    let mut all_task_ids: Vec<String> = Vec::new();
    if tasks.ok {
        if let Some(ref tv) = tasks.value {
            if tv.available && tv.error.is_empty() {
                for lease in &tv.leases {
                    if seen_task_ids.insert(lease.task_id.clone()) {
                        all_task_ids.push(lease.task_id.clone());
                    }
                }
            }
        }
    }
    if let (Some(ref wt_list), Some(ref bind_facet)) = (&worktrees.value, &bindings.value) {
        let looked_len = wt_list.len().min(max_binding_lookups);
        for wt in &wt_list[..looked_len] {
            if let Some(task_id) = bind_facet.by_path.get(&wt.path) {
                if seen_task_ids.insert(task_id.clone()) {
                    all_task_ids.push(task_id.clone());
                }
            }
        }
    }

    let total_task_ids = all_task_ids.len();
    let requested = total_task_ids.min(max_title_lookups);
    let titles_truncated = total_task_ids > requested;
    let wanted_ids = &all_task_ids[..requested];

    let scopes = if wanted_ids.is_empty() {
        FacetResult::ok(ScopesFacet {
            items: Vec::new(),
            total_task_ids,
            requested,
            truncated: titles_truncated,
        })
    } else {
        match anchor_ref {
            Ok(anchor) => match crate::tasks::scopes(anchor, wanted_ids) {
                Ok(items) => FacetResult::ok(ScopesFacet {
                    items,
                    total_task_ids,
                    requested,
                    truncated: titles_truncated,
                }),
                Err(err) => FacetResult::partial(
                    ScopesFacet {
                        items: Vec::new(),
                        total_task_ids,
                        requested,
                        truncated: titles_truncated,
                    },
                    err,
                ),
            },
            Err(err) => FacetResult::partial(
                ScopesFacet {
                    items: Vec::new(),
                    total_task_ids,
                    requested,
                    truncated: titles_truncated,
                },
                err,
            ),
        }
    };

    let (operations_truncated, operations_probed, operations_total) = operations
        .value
        .as_ref()
        .map(|o| (o.truncated, o.probed, o.total_candidates))
        .unwrap_or((false, 0, 0));
    let (bindings_truncated, bindings_looked_up, bindings_total) = bindings
        .value
        .as_ref()
        .map(|b| (b.truncated, b.looked_up, b.total_worktrees))
        .unwrap_or((false, 0, 0));

    let truncation = WorkSnapshotTruncation {
        operations_truncated,
        operations_probed,
        operations_total,
        bindings_truncated,
        bindings_looked_up,
        bindings_total,
        titles_truncated,
        titles_loaded: requested,
        titles_total: total_task_ids,
        ledger_limit,
    };

    WorkSnapshot {
        tasks,
        worktrees,
        operations,
        bindings,
        scopes,
        ledger,
        grants,
        collisions,
        truncation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::path::{Path, PathBuf};

    fn make_multi_worktree_fixture(
        linked_count: usize,
    ) -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let main_path = dir.path().join("repo");
        std::fs::create_dir_all(&main_path).expect("create repo dir");
        git_in(&main_path, &["init", "-b", "main"]);
        std::fs::write(main_path.join("seed.txt"), "seed\n").expect("write seed");
        git_in(&main_path, &["add", "seed.txt"]);
        git_in(&main_path, &["commit", "-m", "seed"]);

        let main_canon = main_path.canonicalize().expect("canonicalize main");
        let main_str = main_canon.to_str().expect("utf8 main path");
        let preview = crate::repository_trust::inspect(main_str).expect("inspect fixture");
        crate::repository_trust::grant(main_str, &preview.identity, cfg!(unix))
            .expect("grant trust");

        let mut worktrees = vec![main_canon.clone()];
        for i in 0..linked_count {
            let wt = dir.path().join(format!("wt-{i:02}"));
            let branch = format!("feat/wt-{i:02}");
            git_in(
                &main_canon,
                &[
                    "worktree",
                    "add",
                    "-b",
                    &branch,
                    wt.to_str().expect("utf8 path"),
                ],
            );
            let wt_canon = wt.canonicalize().expect("canonicalize wt");
            std::fs::write(wt_canon.join("dirty.txt"), format!("dirty-{i}\n"))
                .expect("write dirty file");
            worktrees.push(wt_canon);
        }

        (dir, main_canon, worktrees)
    }

    /// The entry for `worktree`. A worktree is listed as Git names it, which on Windows is
    /// not how `canonicalize` spells the same directory.
    fn listed<'a, T>(by_path: &'a HashMap<String, T>, worktree: &str) -> Option<&'a T> {
        let worktree = crate::engine::process::canonicalize_plain(Path::new(worktree)).ok()?;
        by_path
            .iter()
            .find(|(path, _)| Path::new(path) == worktree)
            .map(|(_, value)| value)
    }

    #[test]
    fn work_snapshot_parity_with_individual_commands() {
        let _env = crate::test_support::env::env_serial();
        let (_dir, main_path, worktrees) = make_multi_worktree_fixture(3);
        let repo_str = main_path.to_string_lossy().into_owned();

        // Bind two worktrees to tasks so the ledger and bindings facets are populated.
        let wt1 = worktrees[1].to_string_lossy().into_owned();
        let wt2 = worktrees[2].to_string_lossy().into_owned();
        crate::ledger::bindings::bind(&repo_str, &wt1, "TASK-ALPHA").expect("bind wt1");
        crate::ledger::bindings::bind(&repo_str, &wt2, "TASK-BETA").expect("bind wt2");

        // Park a merge marker in wt3 to verify parked-operation detection parity.
        let wt3 = &worktrees[3];
        let (wt3_git_dir, _) = crate::repository_trust::git_directories(wt3).expect("wt3 git dirs");
        let head_oid = crate::engine::git_cli::git_text(wt3, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string();
        std::fs::write(wt3_git_dir.join("MERGE_HEAD"), format!("{head_oid}\n"))
            .expect("write MERGE_HEAD");

        // Create a valid grants file so grants facet is present and readable.
        let grants_file = crate::grants::grants_path(&repo_str);
        if let Some(parent) = grants_file.parent() {
            std::fs::create_dir_all(parent).expect("create grants parent");
        }
        std::fs::write(&grants_file, r#"{"grants":[]}"#).expect("write grants");

        // Run the composite snapshot.
        let snap = build_work_snapshot(&repo_str, LEDGER_WINDOW);

        // Run each individual command path and compare.
        let validated = validate_repo(&repo_str).expect("validate_repo");
        let address = crate::ledger::bindings::repository_address(&validated.to_string_lossy())
            .expect("repository_address");
        let ind_tasks = crate::tasks::view(&address.anchor);
        let ind_worktrees = deduplicate_worktrees(
            list_worktrees_scanned(&repo_str, ScanDepth::Dirty).expect("list_worktrees"),
        );
        let ind_ledger =
            crate::ledger::tail(&address.anchor, 0, LEDGER_WINDOW).expect("ledger::tail");
        let ind_grants = crate::grants::view(&repo_str);

        let limits = crate::tool_config::fleet_limits();
        let mut ind_operations: HashMap<String, Option<RepoOperation>> = HashMap::new();
        for wt in ind_worktrees
            .iter()
            .filter(|w| !w.is_bare)
            .take(limits.max_snapshot_worktrees)
        {
            let wt_repo = validate_repo(&wt.path).expect("validate wt");
            let op = repo_op::detect(&wt_repo).expect("repo_op::detect");
            ind_operations.insert(wt.path.clone(), op);
        }

        let mut ind_bindings: HashMap<String, String> = HashMap::new();
        for wt in ind_worktrees.iter().take(limits.max_snapshot_worktrees) {
            if let Some(task_id) =
                crate::ledger::bindings::resolve(&repo_str, &wt.path).expect("resolve binding")
            {
                ind_bindings.insert(wt.path.clone(), task_id);
            }
        }

        let mut ind_task_ids: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if ind_tasks.available && ind_tasks.error.is_empty() {
            for lease in &ind_tasks.leases {
                if seen.insert(lease.task_id.clone()) {
                    ind_task_ids.push(lease.task_id.clone());
                }
            }
        }
        for wt in ind_worktrees.iter().take(limits.max_snapshot_worktrees) {
            if let Some(task_id) = ind_bindings.get(&wt.path) {
                if seen.insert(task_id.clone()) {
                    ind_task_ids.push(task_id.clone());
                }
            }
        }
        let ind_scopes =
            crate::tasks::scopes(&address.anchor, &ind_task_ids).expect("tasks::scopes");

        assert!(snap.tasks.ok);
        assert_eq!(
            serde_json::to_value(snap.tasks.value.as_ref().unwrap()).unwrap(),
            serde_json::to_value(&ind_tasks).unwrap()
        );

        assert!(snap.worktrees.ok);
        assert_eq!(
            serde_json::to_value(snap.worktrees.value.as_ref().unwrap()).unwrap(),
            serde_json::to_value(&ind_worktrees).unwrap()
        );

        assert!(snap.ledger.ok);
        assert_eq!(
            serde_json::to_value(snap.ledger.value.as_ref().unwrap()).unwrap(),
            serde_json::to_value(&ind_ledger).unwrap()
        );

        assert!(snap.grants.ok);
        assert_eq!(
            serde_json::to_value(snap.grants.value.as_ref().unwrap()).unwrap(),
            serde_json::to_value(&ind_grants).unwrap()
        );

        assert!(snap.operations.ok);
        let snap_ops = snap.operations.value.as_ref().unwrap();
        assert_eq!(
            serde_json::to_value(&snap_ops.by_path).unwrap(),
            serde_json::to_value(&ind_operations).unwrap()
        );
        assert_eq!(snap_ops.failed, 0);
        assert!(!snap_ops.truncated);
        assert_eq!(
            listed(&snap_ops.by_path, &wt3.to_string_lossy())
                .and_then(|o| o.as_ref())
                .map(|o| o.kind),
            Some(crate::engine::repo_op::OperationKind::Merge)
        );

        assert!(snap.bindings.ok);
        let snap_binds = snap.bindings.value.as_ref().unwrap();
        assert_eq!(snap_binds.by_path, ind_bindings);
        assert_eq!(
            listed(&snap_binds.by_path, &wt1).map(String::as_str),
            Some("TASK-ALPHA")
        );
        assert_eq!(
            listed(&snap_binds.by_path, &wt2).map(String::as_str),
            Some("TASK-BETA")
        );
        assert_eq!(snap_binds.failed, 0);
        assert!(!snap_binds.truncated);

        assert!(snap.scopes.ok);
        assert_eq!(snap.scopes.value.as_ref().unwrap().items, ind_scopes);
        assert!(!snap.truncation.operations_truncated);
        assert!(!snap.truncation.bindings_truncated);
        assert!(!snap.truncation.titles_truncated);
        assert_eq!(snap.truncation.ledger_limit, LEDGER_WINDOW);
    }

    #[test]
    fn work_snapshot_reports_per_facet_errors_without_hiding_healthy_facets() {
        let _env = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_repo = dir.path().join("not-a-git-repo");
        std::fs::create_dir_all(&missing_repo).expect("create dir");
        // Put a valid grants file inside the non-git directory: grants::view
        // reads the file directly without requiring a git repo.
        let grants_file = crate::grants::grants_path(&missing_repo.to_string_lossy());
        std::fs::create_dir_all(grants_file.parent().unwrap()).expect("create grants dir");
        std::fs::write(&grants_file, r#"{"grants":[]}"#).expect("write grants");

        let snap = build_work_snapshot(&missing_repo.to_string_lossy(), LEDGER_WINDOW);
        assert!(!snap.tasks.ok);
        assert!(snap.tasks.error.is_some());
        assert!(!snap.worktrees.ok);
        assert!(snap.worktrees.error.is_some());
        assert!(!snap.ledger.ok);
        assert!(snap.ledger.error.is_some());
        // Grants facet still succeeded independently.
        assert!(snap.grants.ok);
        assert!(snap.grants.value.as_ref().unwrap().available);
        assert!(!snap.collisions.ok);
    }

    #[test]
    fn work_snapshot_50_worktrees_single_pass_and_untruncated() {
        let _env = crate::test_support::env::env_serial();
        let (_dir, main_path, worktrees) = make_multi_worktree_fixture(49);
        assert_eq!(worktrees.len(), 50);
        let repo_str = main_path.to_string_lossy().into_owned();

        // Bind all 50 worktrees to distinct tasks so operations, bindings, and scopes
        // all exercise 50-worktree FleetLimits ceilings (previously truncated at 32).
        for (i, wt) in worktrees.iter().enumerate() {
            let wt_str = wt.to_string_lossy().into_owned();
            crate::ledger::bindings::bind(&repo_str, &wt_str, &format!("TASK-{i:02}"))
                .expect("bind task");
        }

        // Measure exact status scans across a single build_work_snapshot call.
        let before = crate::engine::worktree::status_scan_count();
        let snap = build_work_snapshot(&repo_str, LEDGER_WINDOW);
        let after = crate::engine::worktree::status_scan_count();
        let scans = after.saturating_sub(before);

        assert!(
            snap.worktrees.ok,
            "worktrees facet failed: {:?}",
            snap.worktrees.error
        );
        assert_eq!(snap.worktrees.value.as_ref().unwrap().len(), 50);

        assert!(
            snap.collisions.ok,
            "collisions facet failed: {:?}",
            snap.collisions.error
        );
        let risk = snap.collisions.value.as_ref().unwrap();
        assert!(risk.ok);
        assert_eq!(risk.scanned_worktrees, 50);
        assert_eq!(risk.unscanned_worktrees, 0);
        // Every linked worktree writes dirty.txt, so dirty.txt is an overlapping file.
        assert!(
            risk.items.iter().any(|item| item.path == "dirty.txt"),
            "expected overlapping dirty.txt in embedded collisions"
        );

        // Single pass: at most one status scan per worktree (never 2x = 100).
        assert_eq!(
            scans, 50,
            "expected exactly 50 status scans (1 pass per worktree), got {scans}"
        );

        let ops = snap.operations.value.as_ref().unwrap();
        assert!(
            !ops.truncated,
            "50-worktree operations must not truncate under default FleetLimits"
        );
        assert_eq!(ops.probed, 50);
        assert_eq!(ops.total_candidates, 50);

        let binds = snap.bindings.value.as_ref().unwrap();
        assert!(
            !binds.truncated,
            "50-worktree bindings must not truncate under default FleetLimits"
        );
        assert_eq!(binds.looked_up, 50);

        let scopes = snap.scopes.value.as_ref().unwrap();
        assert!(
            !scopes.truncated,
            "50-worktree scopes must not truncate under default FleetLimits"
        );
        assert_eq!(scopes.requested, 50);
        assert_eq!(scopes.total_task_ids, 50);

        assert!(!snap.truncation.operations_truncated);
        assert!(!snap.truncation.bindings_truncated);
        assert!(!snap.truncation.titles_truncated);
    }

    #[test]
    fn expired_collision_deadline_degrades_only_collisions_facet() {
        let _env = crate::test_support::env::env_serial();
        let (_dir, main_path, _worktrees) = make_multi_worktree_fixture(2);
        let repo_str = main_path.to_string_lossy().into_owned();

        let snap =
            build_work_snapshot_with_collision_deadline(&repo_str, LEDGER_WINDOW, Duration::ZERO);
        // Worktrees and other local facets remain healthy.
        assert!(snap.worktrees.ok);
        assert_eq!(snap.worktrees.value.as_ref().unwrap().len(), 3);
        assert!(snap.operations.ok);
        assert!(snap.bindings.ok);
        // Only the collisions facet degrades on deadline expiry.
        assert!(!snap.collisions.ok);
        assert!(snap.collisions.error.is_some());
    }
}
