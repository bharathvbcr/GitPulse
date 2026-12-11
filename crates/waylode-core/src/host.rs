//! Runtime hook registry decoupling `waylode-core` from `src-tauri` desktop modules.
//!
//! `src-tauri` registers its implementations of desktop-only services (`desktop`,
//! `watcher`, `workbench`, `terminal`, `ledger`, `harness`, `insights`,
//! `sysload` governor/procscan, `ci_local`, `leak_scan`, `storage`,
//! `tool_config`, `workspace_registry`, `devmap` diagnostics emitter, panic
//! crash recorder) once at startup. Standalone headless callers
//! (`waylode-worktree`, `waylode-core` unit tests) run cleanly with safe no-op
//! or standalone OS defaults.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use crate::engine::worktree::WorktreeInfo;
use crate::harness::PolicyVerdict;
use crate::ipc_error::CommandError;

pub type CommandGuardFn = fn(&str, &[&str]) -> Result<PolicyVerdict, String>;
pub type PanicRecorderFn = fn(&str, &str, &[String]) -> Result<(), String>;

static COMMAND_GUARD: OnceLock<CommandGuardFn> = OnceLock::new();
static PANIC_RECORDER: OnceLock<PanicRecorderFn> = OnceLock::new();

pub fn register_command_guard(f: CommandGuardFn) {
    let _ = COMMAND_GUARD.set(f);
}

pub fn command_guard() -> Option<CommandGuardFn> {
    COMMAND_GUARD.get().copied()
}

pub fn register_panic_recorder(f: PanicRecorderFn) {
    let _ = PANIC_RECORDER.set(f);
}

pub fn record_panic(payload: &str, location: &str, frames: &[String]) -> Result<(), String> {
    if let Some(f) = PANIC_RECORDER.get() {
        return f(payload, location, frames);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Watcher hooks
// ---------------------------------------------------------------------------

pub struct WatcherHooks {
    pub voucher_for: fn(&Path) -> Option<crate::watcher::vouch::Voucher>,
    pub scan_watch_want: fn(&Path),
    pub skip_summary: fn() -> String,
    pub skip_scan_summary: fn() -> String,
    pub skip_summary_if_changed: fn() -> Option<String>,
}

static WATCHER_HOOKS: OnceLock<WatcherHooks> = OnceLock::new();

pub fn register_watcher_hooks(hooks: WatcherHooks) {
    let _ = WATCHER_HOOKS.set(hooks);
}

pub fn watcher_hooks() -> Option<&'static WatcherHooks> {
    WATCHER_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Terminal hooks
// ---------------------------------------------------------------------------

pub type DescribePidsFn = fn(&[i32]) -> String;

static TERMINAL_DESCRIBE_PIDS: OnceLock<DescribePidsFn> = OnceLock::new();

pub fn register_terminal_describe_pids(f: DescribePidsFn) {
    let _ = TERMINAL_DESCRIBE_PIDS.set(f);
}

pub fn terminal_describe_pids() -> Option<DescribePidsFn> {
    TERMINAL_DESCRIBE_PIDS.get().copied()
}

// ---------------------------------------------------------------------------
// DevMap / tool_config / workspace_registry / diagnostics hooks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct WorkspaceRegistrySync {
    pub registry_path: String,
    pub skipped_untrusted: Vec<String>,
    pub skipped_unavailable: Vec<String>,
}

pub struct DevmapHostHooks {
    pub resolve_cached: fn(&dyn Fn() -> Result<String, String>) -> Result<String, String>,
    pub saved_binary: fn() -> Option<String>,
    pub is_disabled: fn() -> bool,
    pub app_bin_dir: fn() -> Result<PathBuf, String>,
    pub feature_enabled: fn(&str) -> bool,
    pub turn_checkpoint_enabled: fn() -> bool,
    pub sync_open_tabs: fn(&str, &[String]) -> Result<WorkspaceRegistrySync, CommandError>,
    pub emit_diagnostic: fn(&str, serde_json::Value),
}

static DEVMAP_HOST_HOOKS: OnceLock<DevmapHostHooks> = OnceLock::new();

pub fn register_devmap_host_hooks(hooks: DevmapHostHooks) {
    let _ = DEVMAP_HOST_HOOKS.set(hooks);
}

pub fn devmap_host_hooks() -> Option<&'static DevmapHostHooks> {
    DEVMAP_HOST_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Sysload governor & procscan hooks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessIdent {
    pub name: String,
    pub memguard: bool,
    pub launch: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessFacts {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    pub start_us: u64,
    pub ident: ProcessIdent,
}

pub struct SysloadHooks {
    pub shed: fn() -> crate::sysload::Shed,
    pub exec_latency: fn() -> Option<crate::sysload::ExecLatency>,
    pub disk_remedy_due: fn() -> bool,
    pub probe_one: fn(i32) -> Option<ProcessFacts>,
    pub parent_of: fn(i32) -> Option<(i32, u64)>,
    pub processes_using: fn(&Path) -> Result<Vec<i32>, String>,
    pub working_in: fn(&Path) -> Result<Vec<i32>, String>,
}

static SYSLOAD_HOOKS: OnceLock<SysloadHooks> = OnceLock::new();

pub fn register_sysload_hooks(hooks: SysloadHooks) {
    let _ = SYSLOAD_HOOKS.set(hooks);
}

pub fn sysload_hooks() -> Option<&'static SysloadHooks> {
    SYSLOAD_HOOKS.get()
}

// ---------------------------------------------------------------------------
// CI local verifier hook (used by engine::land_queue)
// ---------------------------------------------------------------------------

pub type CiLocalVerifyFn = fn(&str) -> Result<crate::ci_local::CiLocalReport, CommandError>;

static CI_LOCAL_VERIFIER: OnceLock<CiLocalVerifyFn> = OnceLock::new();

pub fn register_ci_local_verifier(f: CiLocalVerifyFn) {
    let _ = CI_LOCAL_VERIFIER.set(f);
}

pub fn ci_local_verifier() -> Option<CiLocalVerifyFn> {
    CI_LOCAL_VERIFIER.get().copied()
}

// ---------------------------------------------------------------------------
// Leak scan hooks (used by engine::git_writer)
// ---------------------------------------------------------------------------

pub type GuardStagedSecretsFn =
    fn(&Path, &[String], crate::leak_scan::staged::Policy) -> Result<(), CommandError>;
pub type GuardPushedSecretsFn = fn(
    &Path,
    Option<&str>,
    crate::leak_scan::range::PushRefs<'_>,
    crate::leak_scan::staged::Policy,
) -> Result<(), CommandError>;

pub struct LeakScanHooks {
    pub guard_commit: GuardStagedSecretsFn,
    pub guard_push: GuardPushedSecretsFn,
}

static LEAK_SCAN_HOOKS: OnceLock<LeakScanHooks> = OnceLock::new();

pub fn register_leak_scan_hooks(hooks: LeakScanHooks) {
    let _ = LEAK_SCAN_HOOKS.set(hooks);
}

pub fn leak_scan_hooks() -> Option<&'static LeakScanHooks> {
    LEAK_SCAN_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Storage hooks (commit-graph inspect + clone_budget)
// ---------------------------------------------------------------------------

pub struct StorageHooks {
    pub clone_budget: fn() -> crate::storage::hygiene::global::CloneBudget,
    pub commit_graph_inspect:
        fn(&Path, &Path, &Path) -> crate::storage::commit_graph::CommitGraphReport,
}

static STORAGE_HOOKS: OnceLock<StorageHooks> = OnceLock::new();

pub fn register_storage_hooks(hooks: StorageHooks) {
    let _ = STORAGE_HOOKS.set(hooks);
}

pub fn storage_hooks() -> Option<&'static StorageHooks> {
    STORAGE_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Ledger hooks
// ---------------------------------------------------------------------------

pub struct LedgerHooks {
    pub record: fn(crate::ledger::Draft),
    pub repository_address: fn(&str) -> Result<crate::ledger::bindings::BindingAddress, String>,
    pub check_already_landed:
        fn(&Path, &str, &str, &str) -> Result<Option<crate::ledger::land_identity::LandIdentityMatch>, CommandError>,
    pub record_land_identity: fn(&Path, &str, &str, &str) -> Result<(), String>,
    pub record_land_intent: fn(&Path, &str, &str, &str, &str) -> Result<(), String>,
    pub confirm_land_intent: fn(&Path, &str) -> Result<(), String>,
    pub abort_land_intent: fn(&Path, &str) -> Result<(), String>,
    pub record_land_would_refuse:
        fn(&str, &str, &str, &str, &str, &str, &str, u64) -> Option<i64>,
    pub record_op_snapshot_event: fn(
        &str,
        &str,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        &str,
        u64,
        Option<&str>,
        usize,
        Option<&str>,
        Option<&str>,
        u64,
    ) -> Option<i64>,
    pub record_op_undo_event:
        fn(&str, u64, &str, Option<&str>, Option<&str>, usize, u64) -> Option<i64>,
    pub record_turn_checkpoint_event: fn(
        &str,
        Option<&str>,
        &str,
        &str,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        &serde_json::Value,
        u64,
    ) -> Option<i64>,
    pub record_unsnapshotted_git_op:
        fn(&str, &str, Option<&str>, Option<&str>, Option<&str>, &str, Option<&str>, u64)
            -> Option<i64>,
    pub link_commits:
        fn(&str, &[String]) -> HashMap<String, crate::ledger::attribution::CommitLink>,
}

static LEDGER_HOOKS: OnceLock<LedgerHooks> = OnceLock::new();

pub fn register_ledger_hooks(hooks: LedgerHooks) {
    let _ = LEDGER_HOOKS.set(hooks);
}

pub fn ledger_hooks() -> Option<&'static LedgerHooks> {
    LEDGER_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Workbench hooks (notifications + conversation probes)
// ---------------------------------------------------------------------------

pub struct WorkbenchHooks {
    pub antigravity_homes: fn() -> Vec<PathBuf>,
    pub has_saved_transcript: fn(&str, &str) -> bool,
    pub sync_graft_inbox_message: fn(&crate::engine::agent_bus::AgentBusMessage),
}

static HEADLESS_MODE: OnceLock<bool> = OnceLock::new();

pub fn register_headless_mode(headless: bool) {
    let _ = HEADLESS_MODE.set(headless);
}

pub fn is_headless() -> bool {
    HEADLESS_MODE.get().copied().unwrap_or(true)
}

static WORKBENCH_HOOKS: OnceLock<WorkbenchHooks> = OnceLock::new();

pub fn register_workbench_hooks(hooks: WorkbenchHooks) {
    let _ = WORKBENCH_HOOKS.set(hooks);
}

pub fn workbench_hooks() -> Option<&'static WorkbenchHooks> {
    WORKBENCH_HOOKS.get()
}

// ---------------------------------------------------------------------------
// Insights hooks (live_sessions + claims + merge_conflicts)
// ---------------------------------------------------------------------------

pub struct InsightsHooks {
    pub observe_live_sessions: fn() -> crate::insights::live_sessions::Observation,
    pub attribute_live_sessions:
        fn(&crate::insights::live_sessions::Observation, &[String]) -> crate::insights::LiveSessionFacet,
    pub read_claims_for_worktree:
        fn(&Path, u64) -> Result<crate::insights::claims::StoreRead, String>,
    pub transfer_file_claims_with_holders: fn(
        &Path,
        &[String],
        &str,
        Option<&str>,
        &Path,
        &[String],
        u64,
    ) -> Result<usize, String>,
    pub merge_conflicts_from_lanes: fn(
        &Path,
        &[&WorktreeInfo],
        Option<&HashSet<String>>,
        usize,
        Duration,
    ) -> crate::insights::merge_conflicts::MergeConflicts,
}

static INSIGHTS_HOOKS: OnceLock<InsightsHooks> = OnceLock::new();

pub fn register_insights_hooks(hooks: InsightsHooks) {
    let _ = INSIGHTS_HOOKS.set(hooks);
}

pub fn insights_hooks() -> Option<&'static InsightsHooks> {
    INSIGHTS_HOOKS.get()
}

pub const DEFAULT_OP_RECORD_DEADLINE: Duration = Duration::from_secs(5);
