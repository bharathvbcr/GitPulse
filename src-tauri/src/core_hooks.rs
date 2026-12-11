//! Registers `src-tauri`'s desktop/daemon service implementations into
//! `waylode_core::host` so core engine, devmap, and logging modules invoke the
//! full desktop/daemon services without compile-time coupling.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use waylode_core::engine::worktree::WorktreeInfo;
use waylode_core::host::{
    self, DevmapHostHooks, InsightsHooks, LeakScanHooks, LedgerHooks, ProcessFacts, ProcessIdent,
    StorageHooks, SysloadHooks, WatcherHooks, WorkbenchHooks, WorkspaceRegistrySync,
};
use waylode_core::ipc_error::CommandError;

static INSTALL_ONCE: Once = Once::new();

/// Idempotently installs all `src-tauri` host callbacks into `waylode_core`.
pub fn install() {
    INSTALL_ONCE.call_once(|| {
        host::register_headless_mode(cfg!(not(feature = "gui")));
        host::register_command_guard(command_guard_hook);
        host::register_panic_recorder(panic_recorder_hook);
        host::register_terminal_describe_pids(crate::terminal::foreground::describe_pids);
        host::register_watcher_hooks(WatcherHooks {
            voucher_for: voucher_for_hook,
            scan_watch_want: crate::watcher::scan_watch::want,
            skip_summary: crate::watcher::skip::summary,
            skip_scan_summary: crate::watcher::skip::scan_summary,
            skip_summary_if_changed: crate::watcher::skip::summary_if_changed,
        });
        host::register_devmap_host_hooks(DevmapHostHooks {
            resolve_cached: resolve_cached_hook,
            saved_binary: || {
                crate::tool_config::saved_binary(crate::tool_install::ExternalTool::Devmap)
            },
            is_disabled: || {
                crate::tool_config::is_disabled(crate::tool_install::ExternalTool::Devmap)
            },
            app_bin_dir: crate::tool_install::release::app_bin_dir,
            feature_enabled: crate::tool_config::feature_enabled,
            turn_checkpoint_enabled: || crate::tool_config::turn_checkpoint_settings().enabled,
            sync_open_tabs: sync_open_tabs_hook,
            emit_diagnostic: crate::devmap::emit_diagnostic_event,
        });
        host::register_sysload_hooks(SysloadHooks {
            shed: shed_hook,
            exec_latency: exec_latency_hook,
            disk_remedy_due: crate::sysload::disk_remedy_due,
            probe_one: probe_one_hook,
            parent_of: crate::sysload::procscan::parent_of,
            processes_using: crate::sysload::procscan::processes_using,
            working_in: crate::sysload::procscan::working_in,
        });
        host::register_ci_local_verifier(ci_local_verify_hook);
        host::register_leak_scan_hooks(LeakScanHooks {
            guard_commit: guard_commit_hook,
            guard_push: guard_push_hook,
        });
        host::register_storage_hooks(StorageHooks {
            clone_budget: clone_budget_hook,
            commit_graph_inspect: commit_graph_inspect_hook,
        });
        host::register_ledger_hooks(LedgerHooks {
            record: record_ledger_hook,
            repository_address: repository_address_hook,
            check_already_landed: check_already_landed_hook,
            record_land_identity: record_land_identity_hook,
            record_land_intent: record_land_intent_hook,
            confirm_land_intent: confirm_land_intent_hook,
            abort_land_intent: abort_land_intent_hook,
            record_land_would_refuse: crate::ledger::record_land_would_refuse,
            record_op_snapshot_event: crate::ledger::record_op_snapshot_event,
            record_op_undo_event: crate::ledger::record_op_undo_event,
            record_turn_checkpoint_event: crate::ledger::record_turn_checkpoint_event,
            record_unsnapshotted_git_op: crate::ledger::record_unsnapshotted_git_op,
            link_commits: link_commits_hook,
        });
        host::register_workbench_hooks(WorkbenchHooks {
            antigravity_homes: crate::workbench::conversation::antigravity_homes,
            has_saved_transcript: crate::workbench::conversation::has_saved_transcript,
            sync_graft_inbox_message: sync_graft_inbox_message_hook,
        });
        host::register_insights_hooks(InsightsHooks {
            observe_live_sessions: observe_live_sessions_hook,
            attribute_live_sessions: attribute_live_sessions_hook,
            read_claims_for_worktree: read_claims_for_worktree_hook,
            transfer_file_claims_with_holders:
                crate::insights::claims::transfer_file_claims_with_holders,
            merge_conflicts_from_lanes: merge_conflicts_from_lanes_hook,
        });
    });
}

fn command_guard_hook(
    repo_path: &str,
    argv: &[&str],
) -> Result<waylode_core::harness::PolicyVerdict, String> {
    let v = crate::harness::guard_command(repo_path, argv)?;
    Ok(waylode_core::harness::PolicyVerdict {
        status: match v.status {
            crate::harness::PolicyStatus::Allowed => waylode_core::harness::PolicyStatus::Allowed,
            crate::harness::PolicyStatus::Demoted => waylode_core::harness::PolicyStatus::Demoted,
            crate::harness::PolicyStatus::Granted => waylode_core::harness::PolicyStatus::Granted,
            crate::harness::PolicyStatus::Widened => waylode_core::harness::PolicyStatus::Widened,
            crate::harness::PolicyStatus::Degraded => waylode_core::harness::PolicyStatus::Degraded,
            crate::harness::PolicyStatus::Warned => waylode_core::harness::PolicyStatus::Warned,
            crate::harness::PolicyStatus::Blocked => waylode_core::harness::PolicyStatus::Blocked,
            crate::harness::PolicyStatus::Unchecked => {
                waylode_core::harness::PolicyStatus::Unchecked
            }
        },
        checked: v.checked,
        target: v.target,
        rule: v.rule,
        severity: v.severity,
        reason: v.reason,
        demoted: v.demoted,
        grant_id: v.grant_id,
        granted_by: v.granted_by,
        widened: v.widened,
        degraded: v.degraded,
        task_id: v.task_id,
        detail: v.detail,
        detail_code: v.detail_code,
    })
}

fn panic_recorder_hook(payload: &str, location: &str, frames: &[String]) -> Result<(), String> {
    crate::logging::crash::record_panic(payload, location, frames);
    Ok(())
}

struct VoucherAdapter(crate::watcher::vouch::Voucher);

impl waylode_core::watcher::vouch::VoucherImpl for VoucherAdapter {
    fn cover(&self, now: Instant) -> Option<u64> {
        self.0.cover(now)
    }

    fn vouches(&self, epoch: u64, read_at: Instant, now: Instant) -> bool {
        self.0.vouches(epoch, read_at, now)
    }

    fn witness(&self, previous: u64, epoch: u64, same: bool, now: Instant) {
        self.0.witness(previous, epoch, same, now);
    }

    fn may_keep(&self, porcelain: &[u8]) -> bool {
        self.0.may_keep(porcelain)
    }
}

fn voucher_for_hook(canonical: &Path) -> Option<waylode_core::watcher::vouch::Voucher> {
    crate::watcher::vouch::voucher_for(canonical)
        .map(|v| waylode_core::watcher::vouch::Voucher(Arc::new(VoucherAdapter(v))))
}

fn resolve_cached_hook(
    resolve: &dyn Fn() -> Result<String, String>,
) -> Result<String, String> {
    crate::tool_capability::resolve_cached(
        crate::tool_install::ExternalTool::Devmap,
        resolve,
    )
}

fn sync_open_tabs_hook(
    active_repo: &str,
    open_tabs: &[String],
) -> Result<WorkspaceRegistrySync, CommandError> {
    let synced = crate::workspace_registry::sync_open_tabs(active_repo, open_tabs)?;
    Ok(WorkspaceRegistrySync {
        registry_path: synced.registry_path,
        skipped_untrusted: synced.skipped_untrusted,
        skipped_unavailable: synced.skipped_unavailable,
    })
}

fn shed_hook() -> waylode_core::sysload::Shed {
    let s = crate::sysload::shed();
    waylode_core::sysload::Shed {
        background: s.background,
        reactive: s.reactive,
        cause: s.cause.map(|b| match b {
            crate::sysload::Binding::MemoryPressure => waylode_core::sysload::Binding::MemoryPressure,
            crate::sysload::Binding::CompressorThrash => waylode_core::sysload::Binding::CompressorThrash,
            crate::sysload::Binding::CompressorSegments => waylode_core::sysload::Binding::CompressorSegments,
            crate::sysload::Binding::Swap => waylode_core::sysload::Binding::Swap,
            crate::sysload::Binding::LowDisk => waylode_core::sysload::Binding::LowDisk,
            crate::sysload::Binding::DiskFilling => waylode_core::sysload::Binding::DiskFilling,
            crate::sysload::Binding::Thermal => waylode_core::sysload::Binding::Thermal,
            crate::sysload::Binding::CpuLoad => waylode_core::sysload::Binding::CpuLoad,
            crate::sysload::Binding::Battery => waylode_core::sysload::Binding::Battery,
            crate::sysload::Binding::ExecLatency => waylode_core::sysload::Binding::ExecLatency,
        }),
    }
}

fn exec_latency_hook() -> Option<waylode_core::sysload::ExecLatency> {
    crate::sysload::exec_latency().map(|l| waylode_core::sysload::ExecLatency {
        median_ms: l.median_ms,
    })
}

fn probe_one_hook(pid: i32) -> Option<ProcessFacts> {
    let p = crate::sysload::procscan::probe_one(pid)?;
    Some(ProcessFacts {
        pid: p.pid,
        ppid: p.ppid,
        uid: p.uid,
        start_us: p.start_us,
        ident: ProcessIdent {
            name: p.ident.name,
            memguard: p.ident.memguard,
            launch: p.ident.launch.map(|l| format!("{l:?}")),
            kind: p.ident.kind.map(|k| format!("{k:?}").to_lowercase()),
        },
    })
}

fn ci_local_verify_hook(
    scratch: &str,
) -> Result<waylode_core::ci_local::CiLocalReport, CommandError> {
    let report = crate::ci_local::run_ci_local(scratch)?;
    serde_json::to_value(&report)
        .and_then(serde_json::from_value)
        .map_err(|e| CommandError::from(e.to_string()))
}

fn map_leak_policy(policy: waylode_core::leak_scan::staged::Policy) -> crate::leak_scan::staged::Policy {
    match policy {
        waylode_core::leak_scan::staged::Policy::Enforce => crate::leak_scan::staged::Policy::Enforce,
        waylode_core::leak_scan::staged::Policy::HumanOverride => {
            crate::leak_scan::staged::Policy::HumanOverride
        }
    }
}

fn guard_commit_hook(
    repo: &Path,
    pathspec: &[String],
    policy: waylode_core::leak_scan::staged::Policy,
) -> Result<(), CommandError> {
    crate::leak_scan::staged::guard_commit(repo, pathspec, map_leak_policy(policy))
}

fn guard_push_hook(
    repo: &Path,
    remote: Option<&str>,
    refs: waylode_core::leak_scan::range::PushRefs<'_>,
    policy: waylode_core::leak_scan::staged::Policy,
) -> Result<(), CommandError> {
    let mapped_refs = match refs {
        waylode_core::leak_scan::range::PushRefs::Branch(b) => {
            crate::leak_scan::range::PushRefs::Branch(b)
        }
        waylode_core::leak_scan::range::PushRefs::Tag(t) => {
            crate::leak_scan::range::PushRefs::Tag(t)
        }
    };
    crate::leak_scan::range::guard_push(repo, remote, mapped_refs, map_leak_policy(policy))
}

fn clone_budget_hook() -> waylode_core::storage::hygiene::global::CloneBudget {
    let b = crate::storage::hygiene::global::clone_budget();
    waylode_core::storage::hygiene::global::CloneBudget {
        max_target_clones: b.max_target_clones,
    }
}

fn commit_graph_inspect_hook(
    repo: &Path,
    private: &Path,
    common: &Path,
) -> waylode_core::storage::commit_graph::CommitGraphReport {
    let report = crate::storage::commit_graph::inspect(repo, private, common);
    serde_json::to_value(&report)
        .and_then(serde_json::from_value)
        .unwrap_or_default()
}

fn record_ledger_hook(draft: waylode_core::ledger::Draft) {
    let mapped = crate::ledger::Draft {
        repo_path: draft.repo_path,
        worktree_path: draft.worktree_path,
        actor_kind: draft.actor_kind.map(|k| match k {
            waylode_core::ledger::ActorKind::Human => crate::ledger::ActorKind::Human,
            waylode_core::ledger::ActorKind::Agent => crate::ledger::ActorKind::Agent,
            waylode_core::ledger::ActorKind::System => crate::ledger::ActorKind::System,
        }),
        actor_id: draft.actor_id,
        session_id: draft.session_id,
        task_id: draft.task_id,
        action: draft.action,
        object: draft.object,
        argv_json: draft.argv_json,
        outcome: draft.outcome.map(|o| match o {
            waylode_core::ledger::Outcome::Ok => crate::ledger::Outcome::Ok,
            waylode_core::ledger::Outcome::Failed => crate::ledger::Outcome::Failed,
            waylode_core::ledger::Outcome::Denied | waylode_core::ledger::Outcome::Skipped => {
                crate::ledger::Outcome::Blocked
            }
        }),
        verdict_json: draft.verdict_json,
        before_ref: draft.before_ref,
        after_ref: draft.after_ref,
        duration_ms: draft.duration_ms,
        detail_json: draft.detail_json,
        event_stamp: None,
    };
    crate::ledger::record(mapped);
}

fn repository_address_hook(
    repo_path: &str,
) -> Result<waylode_core::ledger::bindings::BindingAddress, String> {
    let addr = crate::ledger::bindings::repository_address(repo_path)
        .map_err(|e| e.to_string())?;
    Ok(waylode_core::ledger::bindings::BindingAddress {
        anchor: addr.anchor,
        worktree: addr.worktree,
    })
}

fn check_already_landed_hook(
    repo: &Path,
    target_ref: &str,
    source_oid: &str,
    tip: &str,
) -> Result<Option<waylode_core::ledger::land_identity::LandIdentityMatch>, CommandError> {
    let m = crate::ledger::land_identity::check_already_landed(repo, target_ref, source_oid, tip)?;
    Ok(m.map(|v| waylode_core::ledger::land_identity::LandIdentityMatch {
        target_ref: v.target_ref,
        source_oid: v.source_oid,
        landed_oid: v.landed_oid,
        reverted_by: v.reverted_by,
        recorded_at: v.recorded_at,
    }))
}

fn record_land_identity_hook(
    repo: &Path,
    target_ref: &str,
    source_oid: &str,
    landed_oid: &str,
) -> Result<(), String> {
    crate::ledger::land_identity::record_land_identity(repo, target_ref, source_oid, landed_oid)
        .map_err(|e| e.to_string())
}

fn record_land_intent_hook(
    repo: &Path,
    target_ref: &str,
    source_oid: &str,
    landed_oid: &str,
    invocation_id: &str,
) -> Result<(), String> {
    crate::ledger::land_identity::record_land_intent(
        repo,
        target_ref,
        source_oid,
        landed_oid,
        invocation_id,
    )
    .map_err(|e| e.to_string())
}

fn confirm_land_intent_hook(repo: &Path, invocation_id: &str) -> Result<(), String> {
    crate::ledger::land_identity::confirm_land_intent(repo, invocation_id)
        .map_err(|e| e.to_string())
}

fn abort_land_intent_hook(repo: &Path, invocation_id: &str) -> Result<(), String> {
    crate::ledger::land_identity::abort_land_intent(repo, invocation_id)
        .map_err(|e| e.to_string())
}

fn link_commits_hook(
    repo_path: &str,
    commits: &[String],
) -> HashMap<String, waylode_core::ledger::attribution::CommitLink> {
    crate::ledger::attribution::link_commits(repo_path, commits)
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                waylode_core::ledger::attribution::CommitLink {
                    session_id: v.session_id,
                    basis: v.basis.to_string(),
                    ambiguous: v.ambiguous,
                    command_at_ms: v.command_at_ms,
                    command: v.command,
                    window_ms: v.window_ms,
                },
            )
        })
        .collect()
}

fn sync_graft_inbox_message_hook(msg: &waylode_core::engine::agent_bus::AgentBusMessage) {
    #[cfg(feature = "gui")]
    crate::workbench::notifications::sync_graft_inbox_message(msg);
    #[cfg(not(feature = "gui"))]
    let _ = msg;
}

fn observe_live_sessions_hook() -> waylode_core::insights::live_sessions::Observation {
    let _ = crate::insights::live_sessions::observe();
    waylode_core::insights::live_sessions::Observation::default()
}

fn attribute_live_sessions_hook(
    _obs: &waylode_core::insights::live_sessions::Observation,
    worktree_paths: &[String],
) -> waylode_core::insights::LiveSessionFacet {
    let obs = crate::insights::live_sessions::observe();
    let facet = crate::insights::live_sessions::attribute(&obs, worktree_paths);
    waylode_core::insights::LiveSessionFacet {
        ok: facet.ok,
        sessions: facet.sessions,
        kinds: facet
            .kinds
            .into_iter()
            .map(|k| waylode_core::insights::LiveKindStatus {
                kind: k.kind,
                ok: k.ok,
                error: k.error,
                sessions: k.sessions,
                unverified: k.unverified,
                truncated: k.truncated,
            })
            .collect(),
        worktrees: facet
            .worktrees
            .into_iter()
            .map(|w| waylode_core::insights::LiveWorktree {
                path: w.path,
                sessions: w
                    .sessions
                    .into_iter()
                    .map(|s| waylode_core::insights::LiveSession {
                        kind: s.kind,
                        pid: s.pid,
                        entrypoint: s.entrypoint,
                        status: s.status,
                        cwd: s.cwd,
                        tree: s.tree,
                        run_id: s.run_id,
                        parent_pid: s.parent_pid,
                        session_id: s.session_id,
                        proc_start: s.proc_start,
                        registry_cwd: s.registry_cwd,
                        start_us: s.start_us,
                        is_caller: s.is_caller,
                        ide_hosted: s.ide_hosted,
                        terminal_session_id: s.terminal_session_id,
                    })
                    .collect(),
                children: Vec::new(),
                children_truncated: w.children_truncated,
            })
            .collect(),
        attribution_error: facet.attribution_error,
    }
}

fn read_claims_for_worktree_hook(
    worktree: &Path,
    now_ms: u64,
) -> Result<waylode_core::insights::claims::StoreRead, String> {
    let read = crate::insights::claims::read_for_worktree(worktree, now_ms)?;
    Ok(waylode_core::insights::claims::StoreRead {
        rows: read
            .rows
            .into_iter()
            .map(|r| waylode_core::insights::claims::FileClaim {
                source: match r.source {
                    crate::insights::claims::ClaimSource::Declared => {
                        waylode_core::insights::claims::ClaimSource::Declared
                    }
                    crate::insights::claims::ClaimSource::Observed => {
                        waylode_core::insights::claims::ClaimSource::Observed
                    }
                },
                session_id: r.session_id,
                run_id: r.run_id,
                path: r.path,
                worktree: r.worktree,
                ts_ms: r.ts_ms,
                cwd: r.cwd,
            })
            .collect(),
        skipped: read.skipped,
        future_rows: read.future_rows,
        dropped: read.dropped,
        untrusted: read.untrusted,
    })
}

fn merge_conflicts_from_lanes_hook(
    repo: &Path,
    lanes: &[&WorktreeInfo],
    active_paths: Option<&HashSet<String>>,
    max_pairs: usize,
    budget: Duration,
) -> waylode_core::insights::merge_conflicts::MergeConflicts {
    let mc = crate::insights::merge_conflicts::merge_conflicts_from_lanes(
        repo,
        lanes,
        active_paths,
        max_pairs,
        budget,
    );
    waylode_core::insights::merge_conflicts::MergeConflicts {
        ok: mc.ok,
        error: mc.error,
        worktrees: mc.worktrees,
        pairs_total: mc.pairs_total,
        pairs_checked: mc.pairs_checked,
        same_head_pairs: mc.same_head_pairs,
        clean: mc.clean,
        conflict: mc.conflict,
        unknown: mc.unknown,
        truncated: mc.truncated,
        items: mc
            .items
            .into_iter()
            .map(|p| waylode_core::insights::merge_conflicts::PairVerdict {
                a_path: p.a_path,
                b_path: p.b_path,
                a_head: p.a_head,
                b_head: p.b_head,
                verdict: p.verdict,
            })
            .collect(),
    }
}
