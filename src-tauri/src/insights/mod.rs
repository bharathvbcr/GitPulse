// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only repository insights for agents and the Work view.
//!
//! Assembles worktrees, agent sessions, working-tree changes, and overlapping
//! dirty files into one snapshot. Every facet reports whether it could run:
//! a check that did not run must never look like one that ran and found
//! nothing. Nothing here updates a git ref, index, or worktree file. File
//! claims are a sidecar under the common git directory; see [`claims`].

mod app_facets;
pub mod change_brief;
pub mod claims;
mod collision_memo;
pub mod collision_push;
mod entity_collision;
#[cfg(test)]
mod head_divergence_tests;
pub(crate) mod live_sessions;
#[cfg(test)]
mod mcp_info_adversarial;
#[cfg(test)]
mod merge_adv_tests;
pub mod merge_conflicts;
#[cfg(test)]
mod merge_conflicts_bench_tests;
mod merge_matrix;
pub mod remote_lanes;
pub mod spend;
// Asks the desktop's windows, terminals and threads; a headless host has none.
#[cfg(feature = "gui")]
pub(crate) mod spend_refresh;

pub use crate::engine::worktree::ScanDeadline;
pub use app_facets::{
    serve as serve_facets, snapshot_from_app, snapshot_from_app_partial, AppFacets, NotScanned,
    APP_TTL as APP_FACETS_TTL,
};
pub use collision_memo::{
    collision_for_path_memoized, collision_risk_memoized, MemoizedCollision,
    TTL as COLLISION_MEMO_TTL,
};
pub use entity_collision::{
    classify_incoming, classify_overlapping_path, parse_old_side_ranges, EntityCollisionKind,
    EntityCollisionVerdict, IncomingEdit, LineRange, OldSideHunk,
};
pub use live_sessions::{
    sessions, AppStateFacet, SessionRow, SessionsReport, DEFAULT_SESSIONS_CAP,
};

use crate::codeintel::{self, CodeintelStatus};
use crate::engine::git_cli::git_text;
use crate::engine::git_reader::{FileStatus, GitReader};
use crate::engine::process::read_cancel::CallerScope;
use crate::engine::repo_op::{self, RepoOperation};
use crate::engine::validate_repo_git_safe;
use crate::engine::worktree::{self, agent_layout, changed_paths_within, StatusRead, WorktreeInfo};
use crate::ipc_error::CommandError;
use crate::ledger::{FleetMetrics, LedgerStatus};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How many worktrees collision detection will porcelain-scan by default
/// (configurable via `fleet_limits.max_collision_scans`). Aligned with
/// [`MAX_SNAPSHOT_WORKTREES`] and `worktree::MAX_DIRTY_SCANS` so 50- and
/// 100-branch agent fleets scan completely without partial tails.
pub(crate) const MAX_COLLISION_SCANS: usize = 128;
/// How many overlapping-file rows the payload keeps.
pub(crate) const MAX_COLLISION_ITEMS: usize = 256;
/// The per-worktree path cap must not be the thing that starves the
/// collision payload: a scanned worktree has to be able to contribute at
/// least as many paths as the payload keeps rows. Compile-time, so it is
/// checked by every build rather than only when the tests are compiled.
const _: () = assert!(worktree::MAX_CHANGED_PATHS >= MAX_COLLISION_ITEMS);
/// How many changed files `active_changes` ships.
const MAX_ACTIVE_FILES: usize = 200;
/// How many worktree summaries the snapshot lists by default (configurable
/// via `fleet_limits.max_snapshot_worktrees`).
pub(crate) const MAX_SNAPSHOT_WORKTREES: usize = 128;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorktreeSummary {
    pub path: String,
    pub name: String,
    pub branch: Option<String>,
    /// True when this checkout's HEAD is detached. A null `branch` otherwise
    /// says two different things — deliberately on no branch, or a branch
    /// nobody could read — and a reader cannot tell them apart without this.
    pub is_detached: bool,
    pub is_main: bool,
    pub is_bare: bool,
    pub dirty_files: Option<u32>,
    pub agent_kind: String,
    pub session_slug: String,
    pub operation_kind: String,
    /// Whether the parked-operation probe ran for this worktree. An empty
    /// `operation_kind` with `operation_ok: false` means "not looked at",
    /// which is not the same fact as "nothing parked here".
    pub operation_ok: bool,
    /// The commit this checkout is on (a full object name), detached or not.
    /// `None` when git named none (a bare entry, a checkout the listing did
    /// not describe).
    #[serde(default)]
    pub head: Option<String>,
    /// Commits on `head` that the repository's default base lacks: the lane's
    /// committed-but-unmerged work, which `dirty_files` stops showing the
    /// moment a lane commits. `None` is "not measured" (see
    /// `divergence_note`), never zero.
    #[serde(default)]
    pub ahead: Option<u32>,
    /// Commits on the default base that `head` lacks.
    #[serde(default)]
    pub behind: Option<u32>,
    /// Commits since `head` left the default base: the same count as `ahead`,
    /// under the name a reader asking "how much has this lane done" looks for.
    #[serde(default)]
    pub commits_since_base: Option<u32>,
    /// Why `ahead`, `behind` and `commits_since_base` are absent for a
    /// checkout that has a `head` (`unmeasured: ...`), or why they are not
    /// exact (`shallow: counts are bounded by the clone depth`); `None` when
    /// they were measured against whole history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub divergence_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKindCount {
    pub kind: String,
    pub sessions: u32,
}

/// One running agent session, as its agent registered it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSession {
    pub kind: String,
    pub pid: u32,
    /// How the session was started (`cli`, `claude-desktop`, …), verbatim
    /// from the agent; empty when it did not say.
    pub entrypoint: String,
    /// The agent's own last-reported state (`busy`, `idle`, …), verbatim.
    pub status: String,
    pub cwd: String,
    /// The GitPulse launch this process belongs to — `session:<terminal id>`
    /// or `run:<attempt id>` — when GitPulse started it or something above it.
    /// Absent for a session the process table could not tie to a launch, and
    /// for every session read from a registry, which has no such fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// The task attempt that launched it, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The nearest agent session above this one in the process tree, found
    /// through any shells between them. Absent is "none the scan could see",
    /// which is not "started by a person". It names a session of the same
    /// observation, though not necessarily one in this worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    /// The agent's own session id, when its registry named one. Hook claims
    /// join on this, not on the pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Claude Code's `procStart` string, the same text a worktree lock records.
    /// A lock matches only when the pid and this string both agree, so a reused
    /// pid cannot inherit the lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_start: Option<String>,
    /// The cwd the registry recorded. Process `cwd` stays the process table's
    /// value; they differ for an isolation worktree whose process still sits
    /// in the parent checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_cwd: Option<String>,
    /// Kernel-reported start time in microseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<u64>,
    /// True when this session is an ancestor of the process answering the query.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_caller: bool,
    /// Internal classification flag from `procscan` (`true` for IDE processes,
    /// `false` for CLI processes like `agy` / `claude`).
    #[serde(skip)]
    pub(crate) ide_hosted: bool,
    /// Hosted terminal session id (`GITPULSE_SESSION_ID`), preserved even when
    /// `GITPULSE_RUN_ID` is also set (`tree == "run:<id>"`).
    #[serde(skip)]
    pub(crate) terminal_session_id: Option<String>,
}

/// One session in the forest [`LiveWorktree::children`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSessionNode {
    pub pid: u32,
    pub kind: String,
    pub children: Vec<LiveSessionNode>,
}

/// The live sessions whose working directory is inside one worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveWorktree {
    pub path: String,
    /// Every session in the worktree, flat and counted once. Nesting changes
    /// none of the counts.
    pub sessions: Vec<LiveSession>,
    /// The sessions that sit under another session of this worktree, nested
    /// under it: a forest whose roots are the sessions that have a child here.
    /// A session whose parent is in another worktree (or in none this
    /// repository lists) is not nested here; its `parent_pid` still names it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<LiveSessionNode>,
    /// True when `children` stopped descending at its depth bound; the deeper
    /// sessions are in `sessions` with their `parent_pid`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub children_truncated: bool,
}

/// What one agent kind's detector established for this repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKindStatus {
    pub kind: String,
    /// Whether this kind's sessions could be observed at all. `sessions: 0`
    /// with `ok: false` is "unknown", never "none running".
    pub ok: bool,
    pub error: String,
    /// Live sessions of this kind attributed to a worktree of this repository.
    pub sessions: u32,
    /// Registry entries that may be live sessions here but could not be
    /// verified (unreadable, or the process could not be judged). Non-zero
    /// makes `sessions` a floor.
    pub unverified: u32,
    /// True when the registry held more entries than one probe reads.
    pub truncated: bool,
}

/// Running agent sessions, attributed to worktree paths.
///
/// This is the half [`AgentSummary::sessions`] cannot see: that count is of
/// worktrees laid out for an agent, so several sessions in one checkout —
/// the main one included — read as one, or as none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSessionFacet {
    /// True only when every kind was observed, completely and verifiably.
    pub ok: bool,
    /// Live sessions attributed to this repository, over the kinds that could
    /// be observed. A floor whenever `ok` is false.
    pub sessions: u32,
    pub kinds: Vec<LiveKindStatus>,
    /// Worktrees with at least one live session.
    pub worktrees: Vec<LiveWorktree>,
    /// Set when attribution by worktree lock or hook claim could not be read
    /// in full, so a session may be filed under its process cwd. `ok` is false
    /// while it is set.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attribution_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSummary {
    /// Whether the worktree listing these counts are derived from ran at all.
    /// Zero sessions with `ok: false` is "we could not look", which must never
    /// render as "no agent sessions running".
    pub ok: bool,
    /// Worktrees laid out for an agent (`.<agent>/worktrees/<slug>`), counted
    /// by layout. Not a count of running sessions — see `live` for those.
    pub sessions: u32,
    pub kinds: Vec<AgentKindCount>,
    /// Running sessions per worktree path, from each agent's own registry.
    pub live: LiveSessionFacet,
    /// True when these numbers came from a capped sample of the repository's
    /// worktrees rather than all of them.
    ///
    /// `sessions` is then a **floor**, and a kind whose only worktrees fall
    /// past the cap is missing from `kinds` entirely — not undercounted,
    /// absent. Without this field a repository past
    /// [`MAX_SNAPSHOT_WORKTREES`] reported its capped count as an exact one,
    /// which is the same "a bounded sample rendered as complete coverage"
    /// mistake the rest of this module exists to avoid.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeFacet {
    pub ok: bool,
    pub error: String,
    /// How many worktrees git reported. Every counter below is over `items`,
    /// which `truncated` says may be a shorter list than this.
    pub count: u32,
    /// Worktrees measured to have uncommitted work.
    pub dirty: u32,
    /// Worktrees whose dirty-file count was actually measured. `dirty` is a
    /// statement about these and no others.
    pub scanned: u32,
    /// Non-bare worktrees whose dirty-file count is unknown: past the listing
    /// scan cap, or `git status` failed there. They are not counted in
    /// `dirty`, and counting them as clean would be a claim nobody checked.
    pub dirty_unknown: u32,
    /// Worktrees with a parked operation (a merge, rebase, cherry-pick).
    pub blocked: u32,
    /// Worktrees whose parked-operation probe did not run or failed, so
    /// "not blocked" was never established for them.
    pub blocked_unknown: u32,
    pub truncated: bool,
    pub items: Vec<WorktreeSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangesFacet {
    pub ok: bool,
    pub error: String,
    pub files: u32,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    pub additions: u32,
    pub deletions: u32,
    /// Rows whose own churn numbers carry a warning: their numstat record
    /// could not be parsed, so they contributed 0/0 to the two totals above.
    /// Non-zero means those totals are a floor, not a measurement.
    pub churn_warnings: u32,
    /// True when a churn total stopped at `u32::MAX` instead of counting
    /// further. A saturated total must not be read as exact.
    pub churn_overflowed: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionParty {
    pub path: String,
    pub branch: Option<String>,
    pub agent_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionItem {
    pub path: String,
    pub worktrees: Vec<CollisionParty>,
    /// Symbol classification for this path. Populated only for the row the
    /// caller asked about, and only when two or more worktrees hold it, after
    /// the porcelain scan — never inside that scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<EntityCollisionVerdict>,
}

/// One worktree with two or more live agent sessions in it, and the files
/// dirty there. Those sessions share one index and one working tree, so every
/// one of these files is open to both of them; which session dirtied which
/// is not something git records.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedWorktree {
    pub path: String,
    pub branch: Option<String>,
    pub sessions: Vec<LiveSession>,
    /// Dirty paths, repo-relative. Empty with `scanned: false` is "not
    /// looked at", not "nothing dirty".
    pub files: Vec<String>,
    /// Whether this worktree's dirty files were read.
    pub scanned: bool,
    /// True when `files` stopped at the per-worktree path cap.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionRisk {
    /// True only when every worktree this scan targeted was read. A scan that
    /// read fifteen worktrees and failed on one is not a scan that found no
    /// collision in the sixteenth.
    pub ok: bool,
    /// The first scan failure, if any. `failed_worktrees` carries how many.
    pub error: String,
    pub overlapping_files: u32,
    pub worktrees_involved: u32,
    /// Worktrees read successfully. The findings stand on these.
    pub scanned_worktrees: u32,
    /// Worktrees never attempted, because the scan cap stopped first.
    pub unscanned_worktrees: u32,
    /// Worktrees attempted and failed. Their paths are absent from every item
    /// below, so a party list is only complete while this is zero.
    pub failed_worktrees: u32,
    /// Registered, unlocked worktrees whose directory no longer exists (git
    /// lists them as prunable). They hold no files, so they cannot contend for
    /// any: they are named here and are neither failed nor unscanned, and they
    /// do not set `truncated`. `git worktree prune` clears them. A locked
    /// worktree whose directory is gone may be on a volume that is not
    /// mounted, so it is a failed read instead.
    #[serde(default)]
    pub missing_worktrees: Vec<String>,
    pub truncated: bool,
    pub items: Vec<CollisionItem>,
    /// Dirty files in worktrees that two or more live sessions share — the
    /// collision `overlapping_files` cannot see, because it compares
    /// worktrees and these sessions are in one.
    pub shared_worktree_files: u32,
    pub shared_worktrees: Vec<SharedWorktree>,
    /// Whether every agent kind's live sessions could be observed. False
    /// means a worktree shared with an unobservable session is missing from
    /// `shared_worktrees`, so its emptiness is not a clean result.
    pub sessions_ok: bool,
    /// Why `sessions_ok` is false: each kind that could not be observed, and
    /// `attribution: …` when the hook claims could not be read in full.
    pub sessions_error: String,
    /// Declared and observed file claims. Empty is "none" only when
    /// `claims_error` is empty; a failed read is not an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_claims: Vec<claims::FileClaim>,
    /// Why `file_claims` could not be read in full: a store that failed to
    /// open, or one read with unreadable lines skipped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub claims_error: String,
    /// How many claims matched before `file_claims` was cut to
    /// [`MAX_RETURNED_CLAIMS`]. Zero when it was not cut.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub claims_total: u32,
    /// True when `file_claims` holds only the newest rows up to its cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claims_truncated: bool,
    /// Worktrees whose uncommitted-path scan stopped at [`worktree::MAX_CHANGED_PATHS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated_worktrees: Vec<String>,
    /// Worktree listing already collected by the scan, reused by bounded
    /// committed-divergence checks so they never re-run `git worktree list`.
    #[serde(skip)]
    pub(crate) worktrees: Vec<WorktreeInfo>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InsightsSnapshot {
    pub repo_path: String,
    /// The main worktree's branch. Null means detached or bare when
    /// `branch_ok`, and "nobody could tell" when not.
    pub branch: Option<String>,
    /// Whether the main worktree's branch was actually established.
    pub branch_ok: bool,
    pub worktrees: WorktreeFacet,
    pub agents: AgentSummary,
    pub changes: ChangesFacet,
    pub collisions: CollisionRisk,
    pub ledger: LedgerStatus,
    pub codeintel: CodeintelStatus,
    /// True when [`SNAPSHOT_DEADLINE`] stopped a stage that starts git
    /// children before it had read everything. The facets it would have filled
    /// say so themselves — unread worktrees carry `dirty_files: null`, an
    /// unmeasured HEAD a `divergence_note`, and a collision scan that never
    /// started is `ok: false` — so a partial snapshot is visibly partial. A
    /// clock that ran out after every read finished cut nothing and leaves it
    /// false.
    pub deadline_expired: bool,
    /// From before the live-session observation to the end of the snapshot;
    /// over MCP, from the start of the ask of the app, whoever then read.
    pub duration_ms: u64,
    /// Where `duration_ms` went, stage by stage. A stage this process did not
    /// run (the app read the git facets, or a listing was supplied) is absent,
    /// never 0.
    #[serde(default)]
    pub stages_ms: StageTimings,
    /// The process scan the agent counts came from, for a reader in this
    /// process that attributes the same sessions to something else. Absent on a
    /// snapshot whose facets the app supplied, where nothing was scanned here.
    #[serde(skip)]
    pub(crate) observation: Option<live_sessions::Observation>,
}

/// Milliseconds spent in each stage of one snapshot. Each is `None` when the
/// stage did not run in this process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTimings {
    /// Asking the running app before scanning here (MCP only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_ask: Option<u64>,
    /// The process-table and session-registry observation of live agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<u64>,
    /// `git worktree list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<u64>,
    /// The main checkout's status, for `changes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_status: Option<u64>,
    /// Every worktree's status, under the snapshot clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_status: Option<u64>,
    /// Rows, operation probes, HEAD divergence, the collision scan and claims.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derive: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codeintel: Option<u64>,
}

fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    pub additions: u32,
    pub deletions: u32,
    /// Why this row's additions/deletions may understate reality: its numstat
    /// record could not be parsed, so the numbers above defaulted to zero.
    /// Carried from [`FileStatus`] rather than dropped, or an unreadable diff
    /// reads as a file with no changes. Absent from the JSON entirely while
    /// empty, so existing consumers see no shape change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveChanges {
    pub repo_path: String,
    pub worktree_path: String,
    /// The commit `files` is measured against, read around the same status, so
    /// the list and the commit cannot come from either side of a commit made
    /// in between. `None` with [`Self::head_note`] when there is none to name.
    #[serde(default)]
    pub head_oid: Option<String>,
    /// The branch that commit was read from, with it. `None` when HEAD is
    /// detached (`head_note` is then absent) or could not be read.
    #[serde(default)]
    pub branch: Option<String>,
    /// Why `head_oid` is absent: no commit yet, a HEAD that kept moving, or a
    /// read that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_note: Option<String>,
    /// When the status read began, in milliseconds since the Unix epoch: an
    /// edit made after this may be missing.
    #[serde(default)]
    pub captured_at_ms: u64,
    pub ok: bool,
    pub error: String,
    pub files: Vec<ChangedFile>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    pub additions: u32,
    pub deletions: u32,
    /// Rows among `files` whose churn numbers carry a warning. See
    /// [`ChangesFacet::churn_warnings`].
    pub churn_warnings: u32,
    /// True when a churn total saturated at `u32::MAX`. See
    /// [`ChangesFacet::churn_overflowed`].
    pub churn_overflowed: bool,
}

/// DevMap index freshness metadata attached to [`crate::codeintel::ChangeImpactSummary`]
/// and projected onto [`ChangeContextBlast`] so agents can tell when
/// `devmap::live` cooldowns have deferred automatic indexing and a manual
/// refresh is needed.
pub type ChangeContextBlastFreshness = crate::codeintel::CodeintelBlastFreshness;

/// Bounded symbol-level blast summary for an opt-in [`ChangeContext`] read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeContextBlast {
    /// Target description of what was analyzed (dirty paths or `HEAD`).
    pub change: String,
    /// True only when every analyzed change was attributed to indexed symbols
    /// and no walk cap or file/item cap truncated the result.
    pub complete: bool,
    /// True when dirty files or impacted/unattributed/test lists were capped.
    pub truncated: bool,
    pub seeds_count: u32,
    pub impacted_count: u32,
    pub unattributed_count: u32,
    pub impacted: Vec<crate::codeintel::blast::CodeintelBlastImpactedSymbol>,
    pub unattributed: Vec<crate::codeintel::blast::CodeintelBlastUnattributed>,
    pub affected_tests: Vec<crate::codeintel::blast::CodeintelBlastTest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    /// DevMap index freshness status at the time of this blast summary.
    pub freshness: ChangeContextBlastFreshness,
}

/// In-flight context for one worktree.
///
/// Five separate probes feed this, and each one can fail on its own, so each
/// one reports whether it ran. Without that, four of the five failed into
/// values that read as facts: no collisions, no bound task, no parked
/// operation, and a worktree with a null branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeContext {
    pub repo_path: String,
    pub worktree: WorktreeSummary,
    /// Whether the worktree listing ran AND this worktree was in it. False
    /// leaves every field of `worktree` that comes from git — branch,
    /// dirty_files, is_main — unestablished rather than false-or-zero.
    pub worktree_ok: bool,
    pub worktree_error: String,
    pub task_id: String,
    /// Whether the ledger could be consulted. An empty `task_id` with
    /// `task_ok: false` is an unread binding, not an unbound worktree.
    pub task_ok: bool,
    pub task_error: String,
    pub changes: ActiveChanges,
    /// The whole risk payload, not just its rows: an empty item list means
    /// nothing without the `ok`, `scanned_worktrees` and `failed_worktrees`
    /// that say whether anything was looked at.
    pub collisions: CollisionRisk,
    pub operation: Option<RepoOperation>,
    /// Whether the parked-operation probe ran. A null `operation` with
    /// `operation_ok: false` is "we did not look", not "nothing parked".
    pub operation_ok: bool,
    pub operation_error: String,
    /// How current the ledger data this context read is (the bound task comes
    /// from it): `ledger_freshness.as_of` is the `ts_utc` of the newest row
    /// that could be seen, `stale` whether anything shows a recorder ran
    /// recently. Unavailable (stale, with the reason) when the ledger could not
    /// be read or was never consulted.
    #[serde(default)]
    pub ledger_freshness: crate::ledger::Freshness,
    /// Bounded DevMap blast impact summary for this worktree's dirty or branch
    /// changes. `None` when `impact_ok` is false (store absent, unindexed, or
    /// probe failure).
    #[serde(default)]
    pub impact: Option<crate::codeintel::ChangeImpactSummary>,
    /// Whether the DevMap blast impact probe ran against a readable code graph.
    /// False leaves `impact` as `None` with `impact_error` explaining why,
    /// rather than reading as "zero impact".
    #[serde(default)]
    pub impact_ok: bool,
    #[serde(default)]
    pub impact_error: String,
    /// Legacy bounded DevMap blast projection for this worktree, derived from
    /// `impact` without running additional DevMap queries when `include_blast`
    /// is `true`. Omitted from JSON when not requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast: Option<ChangeContextBlast>,
    /// Whether the opt-in blast probe succeeded. Omitted when `include_blast`
    /// is `false`; `Some(false)` with `blast_error` when the store is
    /// unavailable or the blast probe failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_ok: Option<bool>,
    /// Error reason when `blast_ok` is `Some(false)`. Omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpInfo {
    pub protocol_version: String,
    pub server_name: String,
    pub server_version: String,
    pub read_only: bool,
    pub binary_found: bool,
    pub binary_path: String,
    pub binary_error: String,
    /// The bare `gitpulse-mcp` the plugin manifest names resolves on `PATH`.
    pub binary_on_path: bool,
    /// `gitpulse-hook`, resolved the same way as the server above.
    pub hook_found: bool,
    pub hook_path: String,
    pub hook_error: String,
    pub hook_on_path: bool,
    pub plugin_found: bool,
    pub plugin_path: String,
    pub plugin_error: String,
    pub plugin_manifest_json: String,
    /// The portable manifest, naming `gitpulse-mcp` bare.
    pub plugin_mcp_json: String,
    /// The MCP manifest to install: `command` is the resolved absolute path.
    /// Empty when the server was not found.
    pub mcp_config_json: String,
    /// The hooks manifest to install: absolute path, deciding hooks refusing
    /// when the binary is missing. Empty when the hook binary was not found.
    pub hooks_config_json: String,
    pub tools: Vec<McpToolInfo>,
}

fn empty_worktrees(error: impl Into<String>) -> WorktreeFacet {
    WorktreeFacet {
        ok: false,
        error: error.into(),
        count: 0,
        dirty: 0,
        scanned: 0,
        dirty_unknown: 0,
        blocked: 0,
        blocked_unknown: 0,
        truncated: false,
        items: Vec::new(),
    }
}

/// Agent counts from a listing that never ran.
fn unknown_agents(error: &str) -> AgentSummary {
    AgentSummary {
        ok: false,
        sessions: 0,
        kinds: Vec::new(),
        live: live_sessions::unattributed(error),
        // Not "we saw everything there was": `ok: false` already says the
        // listing never ran, and claiming a complete sample on top of that
        // would be a second false statement rather than a safer default.
        truncated: false,
    }
}

fn empty_changes(error: impl Into<String>) -> ChangesFacet {
    ChangesFacet {
        ok: false,
        error: error.into(),
        files: 0,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicted: 0,
        additions: 0,
        deletions: 0,
        churn_warnings: 0,
        churn_overflowed: false,
        truncated: false,
    }
}

fn empty_collisions(error: impl Into<String>) -> CollisionRisk {
    let error = error.into();
    CollisionRisk {
        ok: false,
        error: error.clone(),
        overlapping_files: 0,
        worktrees_involved: 0,
        scanned_worktrees: 0,
        unscanned_worktrees: 0,
        failed_worktrees: 0,
        missing_worktrees: Vec::new(),
        truncated: false,
        items: Vec::new(),
        shared_worktree_files: 0,
        shared_worktrees: Vec::new(),
        sessions_ok: false,
        sessions_error: error,
        file_claims: Vec::new(),
        claims_error: String::new(),
        claims_total: 0,
        claims_truncated: false,
        truncated_worktrees: Vec::new(),
        worktrees: Vec::new(),
    }
}

/// Wire fields a facet carries when it failed because the spawn gate deferred
/// its Git read: `deferred: true`, and how long to wait before asking again.
pub const DEFERRED_FIELD: &str = "deferred";
pub const RETRY_AFTER_FIELD: &str = "retry_after_ms";

/// The soonest a deferred read is worth repeating; see
/// [`crate::engine::process::deferral_retry::retry_after_ms`].
pub fn deferral_retry_after_ms() -> u64 {
    crate::engine::process::deferral_retry::retry_after_ms()
}

/// One `; `-separated piece of an error: the gate's refusal, or one that
/// [`sessions_error`] prefixed with the agent kind it concerns (`claude: `).
/// Either way the refusal itself must start the piece, so a real error that
/// merely quotes the phrase is not one.
fn is_deferral_segment(segment: &str) -> bool {
    let refusal = match segment.split_once(": ") {
        Some((kind, rest))
            if !kind.is_empty()
                && kind
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) =>
        {
            rest
        }
        _ => segment,
    };
    crate::engine::process::is_deferred_under_load(refusal)
        || crate::engine::process::is_deferred_under_load(segment)
}

/// True when `value` is a string the spawn gate's deferral wording (or the
/// ledger's typed `deferred_worktree` code) produced. One predicate for the
/// whole seam: [`crate::engine::process::is_deferred_under_load`].
fn is_deferral_text(value: &serde_json::Value) -> bool {
    value.as_str().is_some_and(|text| {
        text == crate::ledger::bindings::DEFERRED_WORKTREE
            || !text.is_empty() && text.split("; ").all(is_deferral_segment)
    })
}

/// Adds `deferred: true` and `retry_after_ms` to every failed facet of a
/// serialized insights payload whose failure was a deferral, and returns
/// whether any was found.
///
/// A deferral is the gate declining to start Git under load: nothing about the
/// repository was examined, and asking again may answer. The payload already
/// says `ok: false` with the gate's sentence; this adds the typed form so a
/// consumer branches on a field instead of a substring. Additive only: a facet
/// that ran, or that failed for any other reason, is left exactly as it was,
/// and a facet that failed for a *real* reason is never marked.
///
/// An object is marked only when its own failure is a deferral (an `error`
/// field the gate wrote, or the `deferred_worktree` code) and it does not say
/// `ok: true`. A parent that states a different cause is never marked on a
/// descendant's account; one that states none (`agents`, whose cause lives in
/// `live`) is. The return value is true when anything beneath, or here, was
/// marked.
pub fn mark_deferrals(payload: &mut serde_json::Value) -> bool {
    use serde_json::Value;
    match payload {
        Value::Object(map) => {
            let mut found = false;
            for child in map.values_mut() {
                found |= mark_deferrals(child);
            }
            // A facet is deferred only by its OWN failure: one that says it
            // succeeded is never marked, and a real failure is not made
            // retryable because something beneath it deferred.
            let own = map.get("ok") != Some(&Value::Bool(true))
                && (map
                    .iter()
                    .any(|(key, value)| key.ends_with("error") && is_deferral_text(value))
                    || map.get("error_code").is_some_and(is_deferral_text));
            // A failed facet that states no cause of its own (`agents` keeps
            // the cause only in `live`) speaks through the descendant that
            // does. One that states a different cause is never marked.
            let states_cause = map.iter().any(|(key, value)| {
                key.ends_with("error") && value.as_str().is_some_and(|text| !text.is_empty())
            });
            let inherits = found && map.get("ok") == Some(&Value::Bool(false)) && !states_cause;
            if own || inherits {
                map.insert(DEFERRED_FIELD.to_string(), Value::Bool(true));
                map.insert(
                    RETRY_AFTER_FIELD.to_string(),
                    Value::from(deferral_retry_after_ms()),
                );
                found = true;
            }
            found
        }
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |found, item| mark_deferrals(item) | found),
        _ => false,
    }
}

/// Every kind that could not be fully observed, and why, as one sentence.
fn sessions_error(live: &LiveSessionFacet) -> String {
    // Attribution that could not read the hook claims drops `live.ok`, and the
    // reason has to travel with the `false`: `sessions_ok: false` with an empty
    // `sessions_error` is a refusal nobody can act on.
    let attribution = (!live.attribution_error.is_empty())
        .then(|| format!("attribution: {}", live.attribution_error));
    live.kinds
        .iter()
        .filter_map(|k| {
            if !k.ok {
                Some(format!("{}: {}", k.kind, k.error))
            } else if k.truncated {
                Some(format!("{}: registry truncated", k.kind))
            } else if k.unverified > 0 {
                Some(format!(
                    "{}: {} session(s) unverified",
                    k.kind, k.unverified
                ))
            } else {
                None
            }
        })
        .chain(attribution)
        .collect::<Vec<_>>()
        .join("; ")
}

/// A file list from a read that failed. Zero files with `ok: false` is "we
/// could not look", and the caller still learns which worktree was asked for.
fn failed_changes(repo_path: &str, worktree_path: &str, error: String) -> ActiveChanges {
    ActiveChanges {
        repo_path: repo_path.to_string(),
        worktree_path: worktree_path.to_string(),
        head_oid: None,
        branch: None,
        head_note: Some("the working tree was not read".to_string()),
        captured_at_ms: claims::now_ms(),
        ok: false,
        error,
        files: Vec::new(),
        total: 0,
        shown: 0,
        truncated: false,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicted: 0,
        additions: 0,
        deletions: 0,
        churn_warnings: 0,
        churn_overflowed: false,
    }
}

/// `operation_ok` is the caller's answer, not this function's: a caller that
/// deliberately skipped the probe (the fleet facet, or a snapshot past its
/// deadline) passes `false` so the empty `operation_kind` cannot be read as
/// "nothing parked".
/// The agent kind and session slug for a worktree path, both empty when it is
/// not an agent worktree.
///
/// The one place a worktree row or a collision party gets its agent labels.
/// One scan for both: asking twice would re-walk the path for every worktree
/// of every repository in a fleet sweep, and — worse — would let the kind and
/// the slug come from two different matches.
fn agent_labels(path: &str) -> (String, String) {
    agent_layout(path)
        .map(|layout| (layout.kind, layout.slug))
        .unwrap_or_default()
}

/// The one builder of [`WorktreeSummary`]. A checkout the listing did not
/// describe comes through here too, as [`unlisted_info`].
fn summarise_worktree(
    info: &WorktreeInfo,
    operation_kind: String,
    operation_ok: bool,
) -> WorktreeSummary {
    let (agent_kind, session_slug) = agent_labels(&info.path);
    WorktreeSummary {
        path: info.path.clone(),
        name: info.name.clone(),
        branch: info.branch.clone(),
        is_detached: info.is_detached,
        is_main: info.is_main,
        is_bare: info.is_bare,
        dirty_files: info.dirty_files.map(|n| n as u32),
        agent_kind,
        session_slug,
        operation_kind,
        operation_ok,
        head: Some(info.head.clone()).filter(|head| !head.is_empty()),
        ahead: None,
        behind: None,
        commits_since_base: None,
        divergence_note: None,
    }
}

/// Fills each row's `ahead`, `behind` and `commits_since_base` from its HEAD
/// commit, detached or not, against the repository's default base. The one
/// place those are set: [`summarise_worktree`] leaves them unmeasured so the
/// fleet and context rows, which never pay for the read, cannot read as zero.
/// Returns whether the clock left a HEAD unmeasured: a measurement already
/// cached is served whatever the clock says, so a spent clock alone is not a
/// cut.
fn fill_head_divergence(
    repo_path: &str,
    items: &mut [WorktreeSummary],
    clock: &worktree::ScanDeadline,
) -> bool {
    let entries: Vec<(String, Option<String>)> = items
        .iter()
        .filter(|item| !item.is_bare)
        .filter_map(|item| {
            item.head
                .as_ref()
                .map(|head| (head.clone(), item.branch.clone()))
        })
        .collect();
    if entries.is_empty() {
        return false;
    }
    let asked: Vec<(&str, Option<&str>)> = entries
        .iter()
        .map(|(head, branch)| (head.as_str(), branch.as_deref()))
        .collect();
    let measured = match validate_repo_git_safe(repo_path) {
        Ok(repo) => worktree::measure_head_divergence_for_worktrees(&repo, &asked, clock),
        Err(error) => worktree::HeadDivergences {
            unread: Some(error.into_message()),
            ..Default::default()
        },
    };
    for item in items.iter_mut().filter(|item| !item.is_bare) {
        let Some(head) = item.head.as_deref() else {
            continue;
        };
        match measured.by_head.get(head) {
            Some(found) => {
                item.ahead = Some(found.ahead);
                item.behind = Some(found.behind);
                item.commits_since_base = Some(found.ahead);
                if measured.shallow {
                    item.divergence_note =
                        Some("shallow: counts are bounded by the clone depth".to_string());
                }
            }
            None => {
                item.divergence_note = Some(
                    measured
                        .unread
                        .clone()
                        .unwrap_or_else(|| "unmeasured: this HEAD was not measured".to_string()),
                );
            }
        }
    }
    measured.unread.is_some() && clock.expired()
}

/// Rolls per-worktree agent labels into counts.
///
/// `ok` and `truncated` both travel in from the caller because they are facts
/// about the listing these items came from, which this function never sees.
/// An empty slice from a failed listing and an empty slice from a repository
/// with no agents are the same input and must not be the same answer; and a
/// slice that is all of a repository's worktrees is indistinguishable here
/// from the first 64 of 300, which is why the caller has to say which it is.
fn agent_summary(
    ok: bool,
    truncated: bool,
    items: &[WorktreeSummary],
    live: LiveSessionFacet,
) -> AgentSummary {
    let mut counts: Vec<AgentKindCount> = Vec::new();
    for item in items {
        if item.agent_kind.is_empty() {
            continue;
        }
        if let Some(existing) = counts.iter_mut().find(|c| c.kind == item.agent_kind) {
            existing.sessions += 1;
        } else {
            counts.push(AgentKindCount {
                kind: item.agent_kind.clone(),
                sessions: 1,
            });
        }
    }
    let sessions = counts.iter().map(|c| c.sessions).sum();
    AgentSummary {
        ok,
        sessions,
        kinds: counts,
        live,
        truncated,
    }
}

/// The parked operation in one worktree, and whether the probe ran.
///
/// `("", true)` is "nothing parked". `("", false)` is a probe that could not
/// run — an unvalidatable path, or a `.git` directory that would not be read —
/// which used to arrive as the same empty string as a clean worktree.
fn detect_operation(path: &str) -> (String, bool) {
    let Ok(repo) = validate_repo_git_safe(path) else {
        return (String::new(), false);
    };
    // The kind alone: this row reports which operation is parked, and the full
    // report's branch, incoming commit and conflict list cost a child each.
    match repo_op::detect_kind(&repo) {
        Ok(Some(kind)) => (format!("{kind:?}"), true),
        Ok(None) => (String::new(), true),
        Err(_) => (String::new(), false),
    }
}

/// Rolls up the per-worktree rows a successful listing produced.
///
/// The counters are over `items`; `count` is what git reported and
/// `truncated` says when the two differ. Splitting "measured clean" from
/// "never measured" is the whole point: a worktree whose `git status` failed,
/// or that fell past the listing scan cap, arrives with `dirty_files: null`,
/// and folding that into `dirty` would report it as clean.
fn worktree_facet(count: u32, truncated: bool, items: Vec<WorktreeSummary>) -> WorktreeFacet {
    let scanned = items.iter().filter(|w| w.dirty_files.is_some()).count() as u32;
    let dirty = items
        .iter()
        .filter(|w| w.dirty_files.is_some_and(|n| n > 0))
        .count() as u32;
    // A bare entry has no working tree, so having no dirty count there is an
    // answer rather than a gap. Every other missing count is a gap.
    let dirty_unknown = items
        .iter()
        .filter(|w| !w.is_bare && w.dirty_files.is_none())
        .count() as u32;
    let blocked = items
        .iter()
        .filter(|w| !w.operation_kind.is_empty())
        .count() as u32;
    let blocked_unknown = items.iter().filter(|w| !w.operation_ok).count() as u32;
    WorktreeFacet {
        ok: true,
        error: String::new(),
        count,
        dirty,
        scanned,
        dirty_unknown,
        blocked,
        blocked_unknown,
        truncated,
        items,
    }
}

/// Totals over one set of working-tree rows.
///
/// The two churn fields at the bottom exist so the two totals above them are
/// never read as exact when they are not: a row whose numstat record could not
/// be parsed contributed 0/0, and a total that reached `u32::MAX` stopped
/// counting.
#[derive(Debug, Clone, Default)]
struct StatusCounts {
    staged: u32,
    unstaged: u32,
    untracked: u32,
    conflicted: u32,
    additions: u32,
    deletions: u32,
    churn_warnings: u32,
    churn_overflowed: bool,
}

/// Adds one row's churn to a running total without wrapping.
///
/// `[profile.release]` sets no `overflow-checks`, so the plain `+=` this
/// replaces panicked in debug and wrapped silently in release — turning a
/// five-billion-line total into a small number that read as authoritative.
/// Saturating keeps the total a floor, and `overflowed` says it is one.
fn add_churn(total: u32, add: usize, overflowed: &mut bool) -> u32 {
    let add = u32::try_from(add).unwrap_or_else(|_| {
        *overflowed = true;
        u32::MAX
    });
    match total.checked_add(add) {
        Some(sum) => sum,
        None => {
            *overflowed = true;
            u32::MAX
        }
    }
}

fn count_statuses(files: &[FileStatus]) -> StatusCounts {
    let mut counts = StatusCounts::default();
    for file in files {
        if file.is_conflicted {
            counts.conflicted += 1;
        }
        if file.is_staged {
            counts.staged += 1;
        }
        if file.status_code.contains('?') {
            counts.untracked += 1;
        } else if !file.is_staged || file.status_code.chars().nth(1).is_some_and(|c| c != ' ') {
            counts.unstaged += 1;
        }
        if !file.warnings.is_empty() {
            counts.churn_warnings += 1;
        }
        counts.additions = add_churn(
            counts.additions,
            file.additions,
            &mut counts.churn_overflowed,
        );
        counts.deletions = add_churn(
            counts.deletions,
            file.deletions,
            &mut counts.churn_overflowed,
        );
    }
    counts
}

fn changes_from_status(files: &[FileStatus], truncated: bool) -> ChangesFacet {
    let counts = count_statuses(files);
    ChangesFacet {
        ok: true,
        error: String::new(),
        files: files.len() as u32,
        staged: counts.staged,
        unstaged: counts.unstaged,
        untracked: counts.untracked,
        conflicted: counts.conflicted,
        additions: counts.additions,
        deletions: counts.deletions,
        churn_warnings: counts.churn_warnings,
        churn_overflowed: counts.churn_overflowed,
        truncated,
    }
}

/// Soft deadline for one whole snapshot, not per probe.
///
/// The expensive half of this call is one `git status` per worktree, up to
/// [`MAX_SNAPSHOT_WORKTREES`] of them, which feeds both the worktree rows and
/// the cross-worktree collision scan. Git's own per-spawn timeout is 90 s with
/// no ceiling above it, so a pathological tree could hold the single-threaded
/// MCP server — which answers nothing else meanwhile — for minutes. One
/// [`worktree::ScanDeadline`] is handed to that read: no wave of statuses
/// starts after it, one already running is given only the time left, and the
/// worktrees it did not reach are reported unknown in the rows and unscanned in
/// the collision facet (`ok: false`, with the reason), exactly as
/// [`FLEET_DEADLINE`] does for a workspace sweep.
///
/// The fixed-cost stages — one worktree listing, one `git status` of the main
/// checkout, two local store reads — always run. Cutting them would leave a
/// snapshot with nothing in it, and their cost does not grow with the number of
/// worktrees. The parked-operation probe reads control files and starts no
/// process, so it is bounded by the worktree count; the clock still ends it
/// early.
pub(crate) const SNAPSHOT_DEADLINE: Duration = Duration::from_secs(10);

/// One-shot read of everything an agent needs to see the repository as the
/// Work view does: worktrees, agent sessions, dirty files, collisions, ledger
/// and code graph. Individual facets fail independently.
pub fn snapshot(repo_path: &str) -> InsightsSnapshot {
    snapshot_within(
        repo_path,
        SNAPSHOT_DEADLINE,
        crate::tool_config::fleet_limits().max_snapshot_worktrees,
    )
}

/// [`snapshot`] bounded by `deadline` instead of [`SNAPSHOT_DEADLINE`], for a
/// caller whose own budget is shorter (such as `SessionStart` after waiting on
/// a slow app).
pub(crate) fn snapshot_bounded(repo_path: &str, deadline: Duration) -> InsightsSnapshot {
    snapshot_within(
        repo_path,
        deadline,
        crate::tool_config::fleet_limits().max_snapshot_worktrees,
    )
}

/// [`snapshot`] with the deadline and the worktree cap as arguments, so both
/// partial-snapshot paths are reachable in a test without a pathological
/// repository. Sixty-five real worktrees to prove one boolean would be a slow,
/// load-sensitive test of git rather than of this function.
fn snapshot_within(repo_path: &str, deadline: Duration, max_worktrees: usize) -> InsightsSnapshot {
    // The observation walks the process table and every session registry; on a
    // host with dozens of sessions it is not free, so it is inside the clock and
    // inside `duration_ms` rather than before both.
    let started = Instant::now();
    let observation = live_sessions::observe();
    let observed_ms = elapsed_ms(started);
    snapshot_observed_from(
        repo_path,
        started,
        deadline,
        max_worktrees,
        &observation,
        Some(observed_ms),
    )
}

/// [`snapshot_within`] over a live-session observation the caller made, so a
/// test can place sessions without running agents.
#[cfg(test)]
fn snapshot_observed(
    repo_path: &str,
    deadline: Duration,
    max_worktrees: usize,
    observation: &live_sessions::Observation,
) -> InsightsSnapshot {
    snapshot_observed_from(
        repo_path,
        Instant::now(),
        deadline,
        max_worktrees,
        observation,
        None,
    )
}

/// The snapshot of a pass that began at `started`, with `observation` already
/// made (`observed_ms` after `started`, when this process made it).
fn snapshot_observed_from(
    repo_path: &str,
    started: Instant,
    deadline: Duration,
    max_worktrees: usize,
    observation: &live_sessions::Observation,
    observed_ms: Option<u64>,
) -> InsightsSnapshot {
    // One clock for the whole pass, handed to every stage that can run long.
    // Overlap `codeintel::status` (local SQLite / devmap read, zero git
    // dependency) with the git facets so it finishes in the shadow of the
    // worktree status scan instead of adding serially to wall time.
    let clock = worktree::ScanDeadline::after(started, deadline);
    let caller = CallerScope::capture();
    let (mut read, precomputed_codeintel) = std::thread::scope(|scope| {
        let codeintel_handle = scope.spawn(|| {
            caller.run(|| {
                let began = Instant::now();
                let status = codeintel::status(repo_path);
                (status, elapsed_ms(began))
            })
        });
        let read = read_git_facets(repo_path, &clock, max_worktrees, observation);
        let precomputed = codeintel_handle.join().ok();
        (read, precomputed)
    });
    read.stages.observe = observed_ms;
    let mut snapshot =
        complete_snapshot_with_codeintel(repo_path, started, read, precomputed_codeintel);
    snapshot.observation = Some(observation.clone());
    snapshot
}

/// The git half of a snapshot: the three facets that cost `git` children
/// (`worktrees`, `changes`, `collisions`) and the agent counts attributed over
/// the same listing.
struct GitFacets {
    worktrees: WorktreeFacet,
    agents: AgentSummary,
    changes: ChangesFacet,
    collisions: CollisionRisk,
    deadline_expired: bool,
    stages: StageTimings,
}

/// Reads [`GitFacets`] against `clock`. A status any stage reads is accepted
/// from the shared cell when it began at or after `clock.started()`, so a clock
/// started in the past accepts older reads (the app's remembered answer, see
/// `app_facets`) and one started now accepts only a read that is in flight.
fn read_git_facets(
    repo_path: &str,
    clock: &worktree::ScanDeadline,
    max_worktrees: usize,
    observation: &live_sessions::Observation,
) -> GitFacets {
    let read = read_listing(repo_path, clock, None);
    let deriving = Instant::now();
    let derived = derive_facets(
        repo_path,
        clock,
        max_worktrees,
        observation,
        &read.listed,
        read.deadline_expired,
    );
    let mut stages = read.stages;
    stages.derive = Some(elapsed_ms(deriving));
    GitFacets {
        worktrees: derived.worktrees,
        agents: derived.agents,
        changes: read.changes,
        collisions: derived.collisions,
        deadline_expired: derived.deadline_expired,
        stages,
    }
}

/// The reads a snapshot makes before it derives anything: the listing, the main
/// checkout's status and every worktree's status.
struct ListingRead {
    listed: Result<Vec<WorktreeInfo>, CommandError>,
    changes: ChangesFacet,
    deadline_expired: bool,
    /// `listing`, `main_status` and `worktree_status`; `listing` is absent
    /// when the caller supplied the listing.
    stages: StageTimings,
}

fn read_listing(
    repo_path: &str,
    clock: &worktree::ScanDeadline,
    listing: Option<Result<Vec<WorktreeInfo>, CommandError>>,
) -> ListingRead {
    // The listing alone: one process. The per-worktree status read is made
    // below, once, for the worktree rows and the collision scan together.
    let mut stages = StageTimings::default();
    let mut listed = match listing {
        Some(listing) => listing,
        None => {
            let listing_began = Instant::now();
            let listed = worktree::list_worktrees_lite(repo_path);
            stages.listing = Some(elapsed_ms(listing_began));
            listed
        }
    };
    let mut deadline_expired = false;

    // The main checkout is read first (warming the shared status cell so its
    // porcelain read and any mid-snapshot probe finish before linked worktrees
    // begin). Using the lightweight summary path skips redundant `git diff
    // --numstat -z` and untracked file line-counting while respecting `clock`.
    let main_began = Instant::now();
    let changes = match GitReader::get_status_summary_since(repo_path, Some(clock), clock.started())
    {
        Ok(files) => changes_from_status(&files, false),
        Err(error) => {
            if clock.expired() {
                deadline_expired = true;
            }
            empty_changes(error.into_message())
        }
    };
    stages.main_status = Some(elapsed_ms(main_began));

    // The only `git status` of each worktree this snapshot makes, and the
    // last git read it makes: the rows' dirty counts and the collision
    // scan's paths come out of it together, so the two facets describe the
    // same moment, and an edit made before a worktree is read is in both.
    // The read is bounded by the same clock as everything else; a worktree
    // it did not reach stays unknown in both facets rather than reading as
    // clean in either.
    if let Ok(list) = &mut listed {
        let statuses_began = Instant::now();
        if worktree::read_dirty(list, clock) > 0 {
            deadline_expired = true;
        }
        stages.worktree_status = Some(elapsed_ms(statuses_began));
    }
    ListingRead {
        listed,
        changes,
        deadline_expired,
        stages,
    }
}

struct Derived {
    worktrees: WorktreeFacet,
    agents: AgentSummary,
    collisions: CollisionRisk,
    deadline_expired: bool,
}

/// The worktree rows, agent counts and collision scan out of a listing whose
/// statuses were read ([`worktree::read_dirty`]).
fn derive_facets(
    repo_path: &str,
    clock: &worktree::ScanDeadline,
    max_worktrees: usize,
    observation: &live_sessions::Observation,
    listed: &Result<Vec<WorktreeInfo>, CommandError>,
    mut deadline_expired: bool,
) -> Derived {
    // Attributed over the whole listing, not the capped summaries: a session
    // in the 65th worktree is still a session in this repository.
    let live = match listed {
        Ok(list) => live_in(observation, list),
        Err(error) => live_sessions::unattributed(error.message()),
    };

    let (worktrees, agents) = match listed {
        Ok(list) => {
            let truncated = list.len() > max_worktrees;
            let items: Vec<WorktreeSummary> = list
                .iter()
                .take(max_worktrees)
                .map(|info| {
                    // `detect_operation` reads a few control files and starts
                    // no process (about 0.3 ms a worktree in a debug build), so
                    // it runs whatever the clock says. Skipping it cost every
                    // row its operation: a pass whose status reads had used up
                    // the clock came back with `operation_ok: false` on every
                    // worktree and was refused as partial by every asker,
                    // although every git read in it had finished.
                    let (kind, probed) = detect_operation(&info.path);
                    summarise_worktree(info, kind, probed)
                })
                .collect();
            let mut facet = worktree_facet(list.len() as u32, truncated, items);
            if fill_head_divergence(repo_path, &mut facet.items, clock) {
                deadline_expired = true;
            }
            // The same `truncated` the facet carries: these counts are rolled
            // from `facet.items`, which is the capped list, so a repository
            // past the cap must not report its floor as an exact count.
            let agents = agent_summary(true, truncated, &facet.items, live.clone());
            (facet, agents)
        }
        Err(error) => (
            empty_worktrees(error.message().to_string()),
            unknown_agents(error.message()),
        ),
    };

    let mut collisions = match listed {
        Ok(list) => {
            // Past the clock the scan spawns nothing: it uses the statuses
            // already read and counts every worktree it has none for as
            // unscanned, with `ok: false` and the reason — never
            // `overlapping_files: 0` for a scan that did not look. A spent
            // clock over statuses that were all read cut nothing; one over a
            // worktree that is unread, or whose read failed (a read the clock
            // killed mid-flight is recorded as failed, not cut), may have, so
            // it keeps the flag.
            if clock.expired()
                && list.iter().any(|info| {
                    !info.is_bare
                        && !matches!(
                            info.status_read,
                            StatusRead::Read { .. } | StatusRead::Missing
                        )
                })
            {
                deadline_expired = true;
            }
            collision_from_list(list, &live, Some(clock))
        }
        Err(error) => empty_collisions(error.message().to_string()),
    };
    // The session brief and `gitpulse_insights` read claims from here: without
    // this a shared dirty file always reads "owner unknown".
    if listed.is_ok() {
        attach_file_claims(&mut collisions, repo_path, None);
    }
    Derived {
        worktrees,
        agents,
        collisions,
        deadline_expired,
    }
}

/// The snapshot around `read`: the main worktree's branch and the two local
/// stores (ledger, code graph), which start no `git` child.
fn complete_snapshot(repo_path: &str, started: Instant, read: GitFacets) -> InsightsSnapshot {
    complete_snapshot_with_codeintel(repo_path, started, read, None)
}

fn complete_snapshot_with_codeintel(
    repo_path: &str,
    started: Instant,
    read: GitFacets,
    precomputed_codeintel: Option<(codeintel::CodeintelStatus, u64)>,
) -> InsightsSnapshot {
    let GitFacets {
        worktrees,
        agents,
        changes,
        collisions,
        deadline_expired,
        mut stages,
    } = read;
    let main_worktree = worktrees.items.iter().find(|w| w.is_main);
    let branch = main_worktree.and_then(|w| w.branch.clone());
    // A null branch means the main worktree is on none — detached, or bare —
    // only when the listing that would have said so actually ran.
    let branch_ok = worktrees.ok && main_worktree.is_some();

    let read_ledger = || {
        // The read-only variant. A snapshot is a read on every surface that takes
        // one — the MCP tool annotated `readOnlyHint: true`, and the Work view —
        // and the creating variant opens the database (which makes it) and runs the
        // legacy consolidation (which migrates rows). A ledger comes into existence
        // when the first event is *recorded*, which is the honest moment for it to;
        // until then `not_initialised` is the true answer rather than one arranged
        // by writing to the user's repository so that "recording" could be said.
        let ledger_began = Instant::now();
        let ledger = match crate::ledger::bindings::repository_status_readonly(repo_path) {
            Ok(status) => status,
            Err(error) => crate::ledger::LedgerStatus {
                recording: false,
                recording_state: crate::ledger::STATE_UNKNOWN.to_string(),
                path: String::new(),
                dropped: 0,
                dropped_scope: crate::ledger::DROPPED_SCOPE.to_string(),
                catch_up_failures: 0,
                history_only_bindings: 0,
                history_only_bindings_unknown: false,
                error: error.to_string(),
                error_code: error.code.to_string(),
                freshness: crate::ledger::Freshness::unavailable(error.to_string()),
            },
        };
        (ledger, elapsed_ms(ledger_began))
    };

    let (ledger, ledger_ms, codeintel, codeintel_ms) = match precomputed_codeintel {
        Some((codeintel, codeintel_ms)) => {
            let (ledger, ledger_ms) = read_ledger();
            (ledger, ledger_ms, codeintel, codeintel_ms)
        }
        None => {
            let caller = CallerScope::capture();
            std::thread::scope(|scope| {
                let codeintel_handle = scope.spawn(|| {
                    caller.run(|| {
                        let began = Instant::now();
                        let status = codeintel::status(repo_path);
                        (status, elapsed_ms(began))
                    })
                });
                let (ledger, ledger_ms) = read_ledger();
                let (codeintel, codeintel_ms) = codeintel_handle.join().unwrap_or_else(|_| {
                    let began = Instant::now();
                    (codeintel::status(repo_path), elapsed_ms(began))
                });
                (ledger, ledger_ms, codeintel, codeintel_ms)
            })
        }
    };
    stages.ledger = Some(ledger_ms);
    stages.codeintel = Some(codeintel_ms);

    InsightsSnapshot {
        repo_path: repo_path.to_string(),
        branch,
        branch_ok,
        worktrees,
        agents,
        changes,
        collisions,
        ledger,
        codeintel,
        deadline_expired,
        duration_ms: elapsed_ms(started),
        stages_ms: stages,
        observation: None,
    }
}

/* ── Fleet: the same idea at workspace scale ──────────────────────────────── */

/// How many repositories one fleet sweep will visit.
///
/// Open tabs are no longer capped near this (the workspace holds up to 1000,
/// with live watches pooled separately), so a large workspace can ask for more.
/// This bounds one sweep's git work and IPC payload, not what is open: anything
/// past it is dropped and reported through `truncated` rather than silently
/// ignored, and the 10-second deadline below bounds it again.
pub const MAX_FLEET_REPOS: usize = 64;

/// Soft deadline for one whole sweep, not per repository.
///
/// Past it the remaining repositories are left unvisited and `truncated` says
/// so. A per-repository timeout would let 24 slow repositories add up to a
/// dashboard that never paints.
const FLEET_DEADLINE: Duration = Duration::from_secs(10);

/// Days of history one fleet commit probe reads, when the caller says nothing.
///
/// Long enough that a quarter's rhythm is visible, short enough that the walk
/// stays a fraction of a second on a busy repository. Every count in
/// [`FleetCommitStats`] is over exactly this span — "31 commits" is not a fact
/// until the window it was counted in travels with it, which is why
/// `window_days` is reported back rather than assumed by the reader.
pub const FLEET_COMMIT_WINDOW_DAYS: u32 = 90;

/// The longest window a caller may ask for.
///
/// The walk itself is bounded by [`MAX_FLEET_COMMITS`] rather than by the
/// window, so a longer span costs no extra `git`; the cap is on the per-repo
/// `daily` array, which crosses IPC once per repository per sweep. At 180 days
/// and the 64-repository cap that is 11,520 numbers, which is a payload; at an
/// unbounded window it is whatever the caller typed.
pub const MAX_FLEET_COMMIT_WINDOW_DAYS: u32 = 180;

/// Clamps a requested window into something this probe will actually honour.
///
/// Zero and absurd values are corrected rather than refused: the window is a
/// display preference, and failing a whole fleet sweep because a stale client
/// asked for 10,000 days would be a worse answer than 180. The window that was
/// *used* travels back on every `FleetCommitStats`, so a clamped request is
/// visible to the caller rather than silently substituted.
pub fn clamp_commit_window(window_days: Option<u32>) -> u32 {
    match window_days {
        None => FLEET_COMMIT_WINDOW_DAYS,
        Some(days) => days.clamp(1, MAX_FLEET_COMMIT_WINDOW_DAYS),
    }
}

/// Ceiling on commits one probe reads.
///
/// The walk is bounded by COUNT rather than by `--since`, and that is a
/// deliberate, measured choice. `git log --since` prunes: it stops descending
/// a parent chain at the first commit older than the cutoff, so a single
/// out-of-order committer date — a cherry-pick, an imported history, a skewed
/// clock — drops every genuine in-window commit behind it. Reproduced on git
/// 2.50: a five-commit chain with one inverted date reported three of its four
/// in-window commits, with nothing to say it had stopped early. Silent
/// under-reporting is the one failure this whole surface exists to prevent.
///
/// Reading by count instead costs a bounded walk: measured at 90 ms for 20,000
/// commits on a 200,000-commit repository, against 810 ms for that history in
/// full. Across a workspace under [`FLEET_DEADLINE`] that is affordable, and
/// it is exact for every history shape.
///
/// Past the cap the walk stops and `truncated` says so, which makes every
/// count a floor rather than a total that happens to be wrong.
const MAX_FLEET_COMMITS: usize = 20_000;

/// Seconds in one bucket.
///
/// Buckets are rolling 24-hour spans anchored at the sweep, NOT local calendar
/// days. This process has no timezone of its own, and picking one here would
/// file a commit under a different day than the per-repository Pulse view —
/// which does bucket by local calendar day — does. A span the reader can
/// state exactly beats a "day" that means two things.
const BUCKET_SECONDS: i64 = 86_400;

/// Buckets one short-term trend covers, and the trend it is compared against.
const TREND_BUCKETS: usize = 7;

/// One repository's commit rhythm over a bounded window.
///
/// Cheap by construction: one `git log` that reads commit metadata and never
/// touches a diff. The expensive churn-and-authorship version of this question
/// is [`crate::engine::git_reader::GitReader::pulse_report`], which is what
/// the per-repository Pulse view runs on demand for one repository at a time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCommitStats {
    /// Days the window spans, and the length of `daily`.
    pub window_days: u32,
    /// Unix seconds the window ends at: the moment the sweep read it.
    ///
    /// Bucket `i` of `daily` covers
    /// `[anchor_epoch - (window_days - i) * 86400, anchor_epoch - (window_days - i - 1) * 86400)`.
    /// Every repository in one sweep shares this anchor, which is what lets a
    /// caller sum the series across repositories bucket for bucket.
    pub anchor_epoch: i64,
    /// Commits in the window. Always equals the sum of `daily`, so a count and
    /// the series it summarizes can never describe different populations.
    pub commits: u32,
    /// Distinct author emails among those commits.
    pub authors: u32,
    /// Buckets carrying at least one commit.
    pub active_days: u32,
    /// Commits in the newest seven buckets.
    pub commits_7d: u32,
    /// Commits in the seven buckets before those, so a trend has something to
    /// be a trend against rather than being drawn from one number.
    pub commits_prior_7d: u32,
    /// Newest commit in the window, unix seconds; zero when the window is
    /// empty. Zero here never means "no commits ever" — a repository can be
    /// quiet for a quarter — which is why the facet keeps its own
    /// `last_commit_epoch` probe for exactly that case.
    pub last_commit_epoch: i64,
    /// One count per bucket, oldest first, exactly `window_days` long.
    pub daily: Vec<u32>,
    /// True when [`MAX_FLEET_COMMITS`] stopped the walk. Every count above is
    /// then a floor, and a caller that renders it as a total is presenting a
    /// capped sample as complete coverage.
    ///
    /// What true means depends on the git. From 2.37 (`--since-as-filter`)
    /// only in-window commits count toward the cap, so true means the window
    /// itself hit it. Below 2.37 the walk has no date bound, history older
    /// than the window spends the cap, and true means "the count bound was
    /// hit; the window may be cut". It can be true for a long history whose
    /// whole window was seen, and is never false for a window that was cut.
    pub truncated: bool,
}

fn empty_commit_stats(anchor_epoch: i64, window_days: u32) -> FleetCommitStats {
    FleetCommitStats {
        window_days,
        anchor_epoch,
        commits: 0,
        authors: 0,
        active_days: 0,
        commits_7d: 0,
        commits_prior_7d: 0,
        last_commit_epoch: 0,
        daily: vec![0; window_days as usize],
        truncated: false,
    }
}

/// Maximum number of repositories retained in the in-process fleet commit sample
/// cache. Sized to comfortably cover a full [`MAX_FLEET_REPOS`] sweep plus
/// workspace switching without unbounded memory growth.
const MAX_FLEET_COMMIT_CACHE_ENTRIES: usize = 128;

struct CachedFleetCommitEntry {
    head_oid: String,
    sample: Arc<crate::engine::gix_pool::FleetCommitSample>,
    last_used_seq: u64,
}

#[derive(Default)]
struct FleetCommitCache {
    entries: HashMap<PathBuf, CachedFleetCommitEntry>,
    seq: u64,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

fn fleet_commit_cache() -> &'static Mutex<FleetCommitCache> {
    static CACHE: OnceLock<Mutex<FleetCommitCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(FleetCommitCache::default()))
}

fn canonical_fleet_key(repo: &Path) -> PathBuf {
    repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf())
}

fn fleet_commit_cache_get(
    key: &Path,
    head_oid: &str,
) -> Option<Arc<crate::engine::gix_pool::FleetCommitSample>> {
    let mut cache = fleet_commit_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cache
        .entries
        .get(key)
        .is_some_and(|entry| entry.head_oid == head_oid)
    {
        cache.seq = cache.seq.wrapping_add(1);
        let next_seq = cache.seq;
        #[cfg(test)]
        {
            cache.hits = cache.hits.saturating_add(1);
        }
        let entry = cache.entries.get_mut(key)?;
        entry.last_used_seq = next_seq;
        return Some(Arc::clone(&entry.sample));
    }
    #[cfg(test)]
    {
        cache.misses = cache.misses.saturating_add(1);
    }
    None
}

fn fleet_commit_cache_put(
    key: PathBuf,
    head_oid: String,
    sample: Arc<crate::engine::gix_pool::FleetCommitSample>,
) {
    let mut cache = fleet_commit_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    while cache.entries.len() >= MAX_FLEET_COMMIT_CACHE_ENTRIES && !cache.entries.contains_key(&key)
    {
        let victim = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| k.clone());
        if let Some(victim) = victim {
            cache.entries.remove(&victim);
        } else {
            break;
        }
    }
    cache.seq = cache.seq.wrapping_add(1);
    let next_seq = cache.seq;
    cache.entries.insert(
        key,
        CachedFleetCommitEntry {
            head_oid,
            sample,
            last_used_seq: next_seq,
        },
    );
}

fn bucket_commit_entries<'a, I>(
    entries: I,
    anchor_epoch: i64,
    window_days: u32,
    truncated: bool,
) -> FleetCommitStats
where
    I: IntoIterator<Item = (i64, &'a str)>,
{
    let buckets = window_days as usize;
    let mut daily = vec![0u32; buckets];
    let mut authors: HashSet<&'a str> = HashSet::new();
    let mut newest = 0i64;
    for (epoch, email) in entries {
        // The walk covers all of history up to the cap, so most rows are older
        // than the window. A row older than the window is dropped from every
        // count rather than folded into the oldest bucket, so `commits` and
        // `daily` always describe the same population. A commit stamped in the
        // future by a skewed clock is the opposite case: it is counted, in the
        // newest bucket (`age <= 0` below).
        //
        // Saturating, not plain subtraction: `%ct` is parsed as an i64, and a
        // corrupt stamp near the type's floor would overflow — a panic in a
        // debug build, and a wrap into a plausible-looking bucket in a release
        // one. Saturating puts it far outside the window, where the bounds
        // check below drops it like any other out-of-window row.
        let age = anchor_epoch.saturating_sub(epoch);
        let from_newest = if age <= 0 {
            0
        } else {
            (age / BUCKET_SECONDS) as usize
        };
        if from_newest >= buckets {
            continue;
        }
        let index = buckets - 1 - from_newest;
        daily[index] = daily[index].saturating_add(1);
        if epoch > newest {
            newest = epoch;
        }
        let email = email.trim();
        if !email.is_empty() {
            authors.insert(email);
        }
    }

    let sum = |slice: &[u32]| -> u32 { slice.iter().fold(0u32, |acc, n| acc.saturating_add(*n)) };
    let recent_from = buckets.saturating_sub(TREND_BUCKETS);
    let prior_from = buckets.saturating_sub(TREND_BUCKETS * 2);
    FleetCommitStats {
        window_days,
        anchor_epoch,
        commits: sum(&daily),
        authors: authors.len() as u32,
        active_days: daily.iter().filter(|count| **count > 0).count() as u32,
        commits_7d: sum(&daily[recent_from..]),
        commits_prior_7d: sum(&daily[prior_from..recent_from]),
        last_commit_epoch: newest,
        daily,
        truncated,
    }
}

/// Commit rhythm for one repository over [`FLEET_COMMIT_WINDOW_DAYS`].
///
/// A repository with no commits at all is a readable answer — an empty window,
/// not a failed probe — so it comes back as `Ok`, exactly as
/// [`last_commit_epoch`] treats the same case.
/// Buckets one `git log` payload into a window's worth of counts.
///
/// Split from the spawn so every rule below — the bucket boundary, the
/// out-of-window drop, the author set, the truncation flag — is a unit test
/// against a string rather than something that needs a repository shaped just
/// so. Two of them cannot be reached through git at all: git refuses to write
/// a commit with a date near `i64`'s floor, and it never emits a row missing
/// its separator. Both are still handled, and now both are still tested.
///
/// `parsed` is the number of rows git actually emitted, which is how
/// truncation is detected; it is separate from the number that landed in a
/// bucket, which is almost always smaller.
fn bucket_commit_log(text: &str, anchor_epoch: i64, window_days: u32) -> FleetCommitStats {
    let mut parsed = 0usize;
    let stats = bucket_commit_entries(
        text.lines().filter_map(|line| {
            let (stamp, email) = line.trim().split_once('\u{1f}')?;
            let epoch = stamp.trim().parse::<i64>().ok()?;
            parsed += 1;
            Some((epoch, email))
        }),
        anchor_epoch,
        window_days,
        false,
    );
    FleetCommitStats {
        truncated: parsed > MAX_FLEET_COMMITS,
        ..stats
    }
}

fn fleet_commit_stats(
    repo: &Path,
    anchor_epoch: i64,
    window_days: u32,
) -> Result<FleetCommitStats, CommandError> {
    let since_as_filter =
        crate::engine::git_cli::git_supports(crate::engine::git_cli::SINCE_AS_FILTER);
    if let Some(head) = crate::engine::gix_pool::probe_fleet_head(repo)? {
        match head {
            crate::engine::gix_pool::FleetHeadState::Unborn => {
                return Ok(empty_commit_stats(anchor_epoch, window_days));
            }
            crate::engine::gix_pool::FleetHeadState::Commit { oid, .. } => {
                let key = canonical_fleet_key(repo);
                if let Some(sample) = fleet_commit_cache_get(&key, &oid) {
                    if !sample.truncated || !since_as_filter {
                        return Ok(bucket_commit_entries(
                            sample.commits.iter().map(|(e, m)| (*e, m.as_str())),
                            anchor_epoch,
                            window_days,
                            sample.truncated,
                        ));
                    }
                    return fleet_commit_stats_walking(repo, anchor_epoch, window_days, true);
                }

                if let Some(sample) =
                    crate::engine::gix_pool::probe_fleet_commits(repo, MAX_FLEET_COMMITS)?
                {
                    let Some(walked_oid) = sample.head_oid.clone() else {
                        return Ok(empty_commit_stats(anchor_epoch, window_days));
                    };
                    if sample.truncated && since_as_filter {
                        // Avoid retaining 20,000+ entries in memory when git supports
                        // `--since-as-filter`; cache only the truncation marker for this
                        // HEAD OID and delegate to git so `truncated` reflects in-window
                        // commits only.
                        let marker = Arc::new(crate::engine::gix_pool::FleetCommitSample {
                            head_oid: Some(walked_oid.clone()),
                            tip_epoch: sample.tip_epoch,
                            commits: Vec::new(),
                            truncated: true,
                        });
                        fleet_commit_cache_put(key, walked_oid, marker);
                        return fleet_commit_stats_walking(repo, anchor_epoch, window_days, true);
                    }
                    let sample = Arc::new(sample);
                    fleet_commit_cache_put(key, walked_oid, Arc::clone(&sample));
                    return Ok(bucket_commit_entries(
                        sample.commits.iter().map(|(e, m)| (*e, m.as_str())),
                        anchor_epoch,
                        window_days,
                        sample.truncated,
                    ));
                }
            }
        }
    }
    fleet_commit_stats_walking(repo, anchor_epoch, window_days, since_as_filter)
}

/// The `git log` arguments of the commit-rhythm walk. One over the cap, so
/// "we stopped early" is observable rather than indistinguishable from a
/// repository that happens to have exactly the cap.
///
/// With `since_as_filter` (git 2.37) only commits inside the window count
/// toward the cap, so `truncated` means the window itself hit the cap. Plain
/// `--since` is not used: it stops walking at the first old commit, so one
/// commit with a skewed clock at the tip hid everything behind it. Below 2.37
/// the walk is bounded by count alone and [`bucket_commit_log`] applies the
/// window to the committer dates git printed; history older than the window
/// spends the cap, so `truncated` there means "the window may be cut".
fn fleet_log_args(since_as_filter: bool, since_epoch: i64) -> Vec<String> {
    let mut args: Vec<String> = ["log", "--no-show-signature"].map(String::from).to_vec();
    if since_as_filter {
        args.push(format!("--since-as-filter={since_epoch}"));
    }
    args.extend(
        [
            "-n",
            &(MAX_FLEET_COMMITS + 1).to_string(),
            "--format=%ct%x1f%ae",
            "--",
        ]
        .map(String::from),
    );
    args
}

fn fleet_commit_stats_walking(
    repo: &Path,
    anchor_epoch: i64,
    window_days: u32,
    since_as_filter: bool,
) -> Result<FleetCommitStats, CommandError> {
    let since_epoch = anchor_epoch.saturating_sub(i64::from(window_days) * BUCKET_SECONDS);
    let args = fleet_log_args(since_as_filter, since_epoch);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let text = match git_text(repo, &argv) {
        Ok(text) => text,
        Err(error) => {
            // The same discrimination `last_commit_epoch` makes: no HEAD is an
            // empty repository, which is data; anything else is a probe that
            // could not run, which is not.
            if git_text(repo, &["rev-parse", "--verify", "HEAD"]).is_err() {
                return Ok(empty_commit_stats(anchor_epoch, window_days));
            }
            return Err(error);
        }
    };
    Ok(bucket_commit_log(&text, anchor_epoch, window_days))
}

/// One repository's cheap facet: what can be learned in two `git` spawns.
///
/// Deliberately NOT what [`snapshot`] returns. That function probes every
/// worktree for a parked operation, counts dirty files in up to 32 of them,
/// and cross-scans up to 16 for colliding paths — right for one repository on
/// screen, and several hundred subprocesses when multiplied by a workspace.
/// Everything expensive is left to the per-repository views that already do it.
///
/// The commit-rhythm probe added a third `git` spawn only for a repository
/// that has been quiet for the whole window: when the window has commits it
/// already carries the newest one, so `last_commit_epoch`'s own `git log -1`
/// is skipped. An active workspace therefore still costs two spawns per
/// repository, and a dormant one costs three cheap ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetRepoFacet {
    pub repo_path: String,
    /// False when the repository could not be validated at all; nothing below
    /// it means anything then.
    pub ok: bool,
    pub error: String,
    /// Whether the worktree listing ran. False leaves `worktrees` and `agents`
    /// meaningless rather than zero.
    pub worktrees_ok: bool,
    pub worktrees_error: String,
    pub worktrees: u32,
    pub agents: AgentSummary,
    /// Whether the last-commit probe ran.
    pub last_commit_ok: bool,
    /// Unix seconds of the newest commit reachable from HEAD. Zero is a real
    /// answer (a repository with no commits) only when `last_commit_ok`.
    pub last_commit_epoch: i64,
    /// Whether the commit-rhythm probe ran. False leaves `commits` `None`,
    /// which is "we could not look" — never "this repository is quiet".
    pub commits_ok: bool,
    pub commits_error: String,
    /// Commit counts over a bounded window. `Some` exactly when `commits_ok`;
    /// an empty window inside it is a measured silence, and `None` is not.
    pub commits: Option<FleetCommitStats>,
    /// Whether this repository's ledger could be consulted at all. False means
    /// the metric cache below is unknown, not empty.
    pub metrics_ok: bool,
    pub metrics_error: String,
    /// Cached expensive-scan results, or `None` when nothing was ever scanned.
    pub metrics: Option<FleetMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetSnapshot {
    pub repos: Vec<FleetRepoFacet>,
    pub requested: u32,
    pub scanned: u32,
    /// The instant every commit window in this sweep is anchored at, in unix
    /// seconds. Carried on the snapshot as well as on each facet so a caller
    /// summing the series across repositories can check they agree rather
    /// than assume it.
    pub anchor_epoch: i64,
    /// True when the repository cap or the sweep deadline stopped the walk
    /// short, so `repos` covers fewer repositories than were asked for.
    pub truncated: bool,
    pub duration_ms: u64,
}

fn unreadable_facet(repo_path: &str, error: String) -> FleetRepoFacet {
    let agents = unknown_agents(&error);
    FleetRepoFacet {
        repo_path: repo_path.to_string(),
        ok: false,
        error,
        worktrees_ok: false,
        worktrees_error: String::new(),
        worktrees: 0,
        agents,
        last_commit_ok: false,
        last_commit_epoch: 0,
        commits_ok: false,
        commits_error: String::new(),
        commits: None,
        metrics_ok: false,
        metrics_error: String::new(),
        metrics: None,
    }
}

/// Newest commit time reachable from HEAD, in unix seconds.
///
/// An empty repository has no HEAD, and `git log` fails there. That is a
/// readable answer — "no commits yet" — rather than a broken probe, so it
/// comes back as `Ok(0)` and only a genuine failure becomes `Err`.
fn last_commit_epoch(repo: &Path) -> Result<i64, CommandError> {
    if let Some(head) = crate::engine::gix_pool::probe_fleet_head(repo)? {
        return Ok(match head {
            crate::engine::gix_pool::FleetHeadState::Unborn => 0,
            crate::engine::gix_pool::FleetHeadState::Commit { tip_epoch, .. } => tip_epoch,
        });
    }
    match git_text(repo, &["log", "-1", "--format=%ct", "--"]) {
        Ok(text) => Ok(text.trim().parse::<i64>().unwrap_or(0)),
        Err(error) => {
            // `git rev-parse HEAD` failing the same way confirms there is no
            // commit at all, rather than a git that could not run.
            if git_text(repo, &["rev-parse", "--verify", "HEAD"]).is_err() {
                Ok(0)
            } else {
                Err(error)
            }
        }
    }
}

/// Reads one repository's facet, anchored at the sweep's own clock.
///
/// `anchor_epoch` is passed in rather than read here so every repository in
/// one sweep buckets its commits against the same instant. Read per
/// repository, twenty-four rows would carry twenty-four slightly different
/// anchors and their series could no longer be summed bucket for bucket —
/// which is exactly what the fleet-wide activity chart does with them.
fn fleet_facet(
    repo_path: &str,
    anchor_epoch: i64,
    window_days: u32,
    observation: &live_sessions::Observation,
) -> FleetRepoFacet {
    let repo = match validate_repo_git_safe(repo_path) {
        Ok(path) => path,
        Err(error) => return unreadable_facet(repo_path, error.into_message()),
    };

    let (worktrees_ok, worktrees_error, worktree_count, agents) =
        match worktree::list_worktrees_lite(repo_path) {
            Ok(list) => {
                // `summarise_worktree` is reused for its agent-kind and slug
                // derivation, with an empty operation kind: probing every
                // worktree for a parked merge is exactly the per-worktree cost
                // this facet exists to avoid.
                let items: Vec<WorktreeSummary> = list
                    .iter()
                    .map(|info| summarise_worktree(info, String::new(), false))
                    .collect();
                (
                    true,
                    String::new(),
                    list.len() as u32,
                    // `list_worktrees_lite` returns every worktree — the cost
                    // this facet avoids is the per-worktree `git status`, not
                    // the listing — so this sample is complete.
                    agent_summary(true, false, &items, live_in(observation, &list)),
                )
            }
            Err(error) => {
                let agents = unknown_agents(error.message());
                (false, error.into_message(), 0, agents)
            }
        };

    let (commits_ok, commits_error, commits) =
        match fleet_commit_stats(&repo, anchor_epoch, window_days) {
            Ok(stats) => (true, String::new(), Some(stats)),
            Err(error) => (false, error.into_message(), None),
        };

    // The window probe already read the newest commit whenever the window has
    // one, so the dedicated `git log -1` only runs for a repository that has
    // been silent for the whole window, or whose probe failed — the two cases
    // where the window cannot answer the question.
    let (last_commit_ok, last_commit) = match commits.as_ref().map(|s| s.last_commit_epoch) {
        Some(epoch) if epoch > 0 => (true, epoch),
        _ => match last_commit_epoch(&repo) {
            Ok(epoch) => (true, epoch),
            Err(_) => (false, 0),
        },
    };

    let (metrics_ok, metrics_error, metrics) = match crate::ledger::read_fleet_metrics(repo_path) {
        Ok(found) => (true, String::new(), found),
        // An unreadable ledger is not an unscanned repository. Reporting it as
        // `None` would render every metric as "never scanned" for a repository
        // that may have a full history of them.
        Err(error) => (false, error.to_string(), None),
    };

    FleetRepoFacet {
        repo_path: repo_path.to_string(),
        ok: true,
        error: String::new(),
        worktrees_ok,
        worktrees_error,
        worktrees: worktree_count,
        agents,
        last_commit_ok,
        last_commit_epoch: last_commit,
        commits_ok,
        commits_error,
        commits,
        metrics_ok,
        metrics_error,
        metrics,
    }
}

/// Reads the cheap facet for every repository in a workspace, in parallel.
///
/// One repository's failure is recorded in its own facet and never propagates:
/// a deleted checkout in tab 3 must not blank the other twenty-three rows.
/// Duplicate paths collapse to one facet, because two tabs can name the same
/// repository through different symlinks or letter cases and scanning it twice
/// makes the two runs contend for the same `.git` lock.
pub fn fleet_snapshot(repo_paths: &[String], window_days: Option<u32>) -> FleetSnapshot {
    let started = Instant::now();
    let requested = repo_paths.len() as u32;
    // Clamped once, here, and then shared by every facet — so a sweep cannot
    // end up with rows on two different windows, which is the one thing that
    // makes the per-repository series unsummable.
    let window_days = clamp_commit_window(window_days);
    // One clock for the whole sweep. See [`fleet_facet`]: the per-repository
    // commit series are only summable because they share this anchor.
    let anchor_epoch = (crate::ledger::ids::now_millis() / 1000) as i64;

    let mut seen = std::collections::HashSet::new();
    let mut targets: Vec<&String> = Vec::new();
    for path in repo_paths {
        if path.is_empty() || !seen.insert(path.as_str()) {
            continue;
        }
        targets.push(path);
    }
    let over_cap = targets.len() > MAX_FLEET_REPOS;
    targets.truncate(MAX_FLEET_REPOS);

    // One look at the running agents for the whole sweep; each repository
    // only attributes it to its own worktrees.
    let observation = live_sessions::observe();
    let expired = AtomicBool::new(false);
    let repos: Vec<FleetRepoFacet> = targets
        .par_iter()
        .map(|path| {
            if started.elapsed() >= FLEET_DEADLINE {
                expired.store(true, Ordering::Relaxed);
                // Not visited, and said so. A repository skipped for time must
                // never arrive looking like one that was read and found empty.
                return unreadable_facet(path, "the fleet sweep ran out of time".to_string());
            }
            fleet_facet(path, anchor_epoch, window_days, &observation)
        })
        .collect();

    let scanned = repos.iter().filter(|facet| facet.ok).count() as u32;
    FleetSnapshot {
        // `truncated` means only "fewer repositories were visited than asked
        // for". A repository that WAS visited and failed is reported in its own
        // facet; folding that in here would make the flag mean two things and
        // leave a caller unable to tell a short sweep from a broken checkout.
        truncated: over_cap || expired.load(Ordering::Relaxed),
        requested,
        scanned,
        anchor_epoch,
        duration_ms: started.elapsed().as_millis() as u64,
        repos,
    }
}

/// Live sessions attributed to the worktrees of one listing.
fn live_in(observation: &live_sessions::Observation, list: &[WorktreeInfo]) -> LiveSessionFacet {
    let paths: Vec<String> = list.iter().map(|w| w.path.clone()).collect();
    live_sessions::attribute(observation, &paths)
}

/// Worktrees two or more live sessions are working in.
fn shared_paths(live: &LiveSessionFacet) -> HashSet<&str> {
    live.worktrees
        .iter()
        .filter(|w| w.sessions.len() > 1)
        .map(|w| w.path.as_str())
        .collect()
}

/// Overlapping dirty files across `list`'s worktrees, and the dirty files of
/// any worktree two live sessions share.
///
/// A worktree whose status the listing already read ([`StatusRead`]) costs
/// nothing here: its paths are used as read, once, rather than read again. One
/// that was never read is read now, on rayon's pool but in the caller's
/// admission class, for at most [`MAX_COLLISION_SCANS`] of them. With a
/// `deadline`, none is read once it has passed: those worktrees are counted as
/// unscanned and the facet says `ok: false` and why.
fn collision_from_list(
    list: &[WorktreeInfo],
    live: &LiveSessionFacet,
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    collision_from_list_reading(
        list,
        live,
        deadline,
        &changed_paths_within,
        CollisionScope::default(),
    )
}

/// What a collision read is asked about, beyond "every file two worktrees
/// share". Both narrow the answer *before* the row cap, so the one row a caller
/// wants cannot be cut for being the thirty-third.
#[derive(Debug, Clone, Copy, Default)]
struct CollisionScope<'a> {
    /// A path about to be edited. Its row is kept when ONE worktree holds it
    /// dirty: the editor is not dirty there yet, and "no overlap" would be the
    /// wrong answer to "is anyone else on this file".
    focus: Option<&'a str>,
    /// Keep only rows this worktree is a party to.
    involving: Option<&'a str>,
}

/// One worktree's changed paths, and whether the list was cut at its cap: the
/// answer of [`changed_paths_within`], or of a memo standing in for it.
type PathsRead = Result<(Vec<String>, bool), CommandError>;

/// [`collision_from_list`] reading each unread worktree through `read`.
///
/// The only other caller is the memoized scan the app answers hooks with
/// ([`collision_memo`]), which is why the reader is a parameter: the cap, the
/// shared-worktree ordering and the unscanned accounting stay in one place.
fn collision_from_list_reading(
    list: &[WorktreeInfo],
    live: &LiveSessionFacet,
    deadline: Option<&worktree::ScanDeadline>,
    read: &(dyn Fn(&str, Option<&worktree::ScanDeadline>) -> PathsRead + Sync),
    scope: CollisionScope<'_>,
) -> CollisionRisk {
    let shared = shared_paths(live);
    // A worktree that two sessions share (or the caller's target worktree) is
    // scanned ahead of the cap: it is the one place a collision is already
    // known to be possible, or the target whose clean status isolates it.
    let (first, rest): (Vec<&WorktreeInfo>, Vec<&WorktreeInfo>) =
        list.iter().filter(|w| !w.is_bare).partition(|w| {
            shared.contains(w.path.as_str())
                || scope
                    .involving
                    .is_some_and(|target| same_path(&w.path, target))
        });

    type Read = PathsRead;
    let mut scans: Vec<(&WorktreeInfo, Option<Read>)> = Vec::new();
    let mut pending: Vec<usize> = Vec::new();
    let mut fresh_reads_left = crate::tool_config::fleet_limits().max_collision_scans;
    let mut over_the_cap = 0usize;
    let mut cut_off = 0usize;
    let mut missing_worktrees: Vec<String> = Vec::new();
    for wt in first.into_iter().chain(rest) {
        match &wt.status_read {
            // A directory that is gone has no files to read: it is named, not
            // read, not failed, and not cut off by the cap or the clock.
            StatusRead::Missing => missing_worktrees.push(wt.path.clone()),
            StatusRead::Read { paths, truncated } => {
                scans.push((wt, Some(Ok((paths.clone(), *truncated)))));
            }
            // Already tried inside this pass; trying again would repeat the
            // refusal and spend the time twice.
            StatusRead::Failed(reason) => scans.push((wt, Some(Err(reason.clone())))),
            StatusRead::NotRead if deadline.is_some_and(worktree::ScanDeadline::expired) => {
                cut_off += 1;
            }
            StatusRead::NotRead if fresh_reads_left > 0 => {
                fresh_reads_left -= 1;
                pending.push(scans.len());
                scans.push((wt, None));
            }
            StatusRead::NotRead => over_the_cap += 1,
        }
    }
    let unscanned = over_the_cap + cut_off;

    // The pool's threads start in the default admission class and under no
    // cancel flag, so what the caller asked under travels in explicitly.
    let caller = CallerScope::capture();
    let to_read: Vec<&WorktreeInfo> = pending.iter().map(|&at| scans[at].0).collect();
    let fresh: Vec<Read> = to_read
        .into_par_iter()
        .map(|wt| caller.run(|| read(&wt.path, deadline)))
        .collect();
    for (at, read) in pending.into_iter().zip(fresh) {
        scans[at].1 = Some(read);
    }

    let mut by_path: HashMap<String, Vec<CollisionParty>> = HashMap::new();
    let mut scan_error = String::new();
    let mut scanned = 0u32;
    let mut failed = 0u32;
    let mut paths_truncated = false;
    let mut truncated_worktrees: Vec<String> = Vec::new();
    let mut target_clean_untruncated = false;
    let mut shared_scans: HashMap<&str, (Vec<String>, bool)> = HashMap::new();
    for (wt, result) in scans {
        match result.unwrap_or_else(|| Err("the worktree was not read".to_string().into())) {
            Ok((paths, truncated)) => {
                scanned += 1;
                paths_truncated |= truncated;
                if truncated {
                    truncated_worktrees.push(wt.path.clone());
                }
                if scope
                    .involving
                    .is_some_and(|target| same_path(&wt.path, target))
                    && !truncated
                    && paths.is_empty()
                {
                    target_clean_untruncated = true;
                }
                if shared.contains(wt.path.as_str()) {
                    shared_scans.insert(wt.path.as_str(), (paths.clone(), truncated));
                }
                let party = CollisionParty {
                    path: wt.path.clone(),
                    branch: wt.branch.clone(),
                    agent_kind: agent_labels(&wt.path).0,
                };
                for path in paths {
                    by_path.entry(path).or_default().push(party.clone());
                }
            }
            Err(error) => {
                // A worktree that could not be read contributes no paths, so
                // it is absent from every item below and from
                // `worktrees_involved`. Counting it is the only thing that
                // keeps that absence distinguishable from "it had nothing".
                failed += 1;
                if scan_error.is_empty() {
                    scan_error = error.into_message();
                }
            }
        }
    }

    if cut_off > 0 {
        let reason =
            format!("{cut_off} worktree(s) were not read before the snapshot ran out of time");
        scan_error = if scan_error.is_empty() {
            reason
        } else {
            format!("{scan_error}; {reason}")
        };
    }

    let mut items: Vec<CollisionItem> = by_path
        .into_iter()
        .filter(|(path, parties)| parties.len() > 1 || scope.focus == Some(path.as_str()))
        .filter(|(_, parties)| {
            scope
                .involving
                .is_none_or(|target| parties.iter().any(|party| same_path(&party.path, target)))
        })
        .map(|(path, worktrees)| CollisionItem {
            path,
            worktrees,
            entity: None,
        })
        .collect();
    items.sort_by(|a, b| a.path.cmp(&b.path));
    truncated_worktrees.sort();
    truncated_worktrees.dedup();
    // The focus row is not an overlap unless a second worktree holds it.
    let overlapping_files = items.iter().filter(|item| item.worktrees.len() > 1).count() as u32;
    let truncated = !target_clean_untruncated
        && (items.len() > MAX_COLLISION_ITEMS || paths_truncated || unscanned > 0 || failed > 0);
    if items.len() > MAX_COLLISION_ITEMS {
        // The row the caller asked about outranks the alphabet: moved to the
        // front, it survives the cut however many paths sort before it.
        if let Some(at) = items
            .iter()
            .position(|item| scope.focus == Some(item.path.as_str()))
            .filter(|&at| at >= MAX_COLLISION_ITEMS)
        {
            let focus = items.remove(at);
            items.insert(0, focus);
        }
        items.truncate(MAX_COLLISION_ITEMS);
    }
    let mut involved = std::collections::BTreeSet::new();
    for item in &items {
        for party in &item.worktrees {
            involved.insert(party.path.clone());
        }
    }

    let shared_worktrees: Vec<SharedWorktree> = live
        .worktrees
        .iter()
        .filter(|w| w.sessions.len() > 1)
        .map(|w| {
            // Absent from the scans: past the cap, or its `git status` failed.
            // Either way its files were not read, which `scanned` says.
            let scan = shared_scans.remove(w.path.as_str());
            let scanned = scan.is_some();
            let (files, truncated) = scan.unwrap_or_default();
            SharedWorktree {
                path: w.path.clone(),
                branch: list
                    .iter()
                    .find(|info| info.path == w.path)
                    .and_then(|info| info.branch.clone()),
                sessions: w.sessions.clone(),
                files,
                scanned,
                truncated,
            }
        })
        .collect();
    let shared_worktree_files = shared_worktrees.iter().map(|w| w.files.len() as u32).sum();

    CollisionRisk {
        // Every attempted worktree has to have been read. The old rule —
        // "no error, OR at least one success" — let one success speak for
        // fifteen failures, so a caller reading `ok` alone concluded the whole
        // family had been checked.
        //
        // The scan cap does NOT clear this flag: `unscanned_worktrees` and
        // `truncated` already report a short scan, and folding that in here
        // would make one field mean both "cut short" and "broken", the same
        // conflation `fleet_snapshot::truncated` is documented to avoid.
        //
        // The deadline does: a worktree skipped because the clock ran out is
        // one the caller asked about and did not get an answer for, not one
        // it declined to ask about.
        ok: failed == 0 && cut_off == 0,
        error: scan_error,
        overlapping_files,
        worktrees_involved: involved.len() as u32,
        scanned_worktrees: scanned,
        unscanned_worktrees: unscanned as u32,
        failed_worktrees: failed,
        missing_worktrees,
        truncated,
        items,
        shared_worktree_files,
        shared_worktrees,
        sessions_ok: live.ok,
        sessions_error: sessions_error(live),
        file_claims: Vec::new(),
        claims_error: String::new(),
        claims_total: 0,
        claims_truncated: false,
        truncated_worktrees,
        worktrees: list.to_vec(),
    }
}

/// Who else holds `path` dirty, ahead of an edit of it.
///
/// The one owner of the pre-edit question, answered by what it asks rather than
/// by the repo-wide overlap list: the worktree listing is read once, then each
/// worktree answers one pathspec-limited `status -u` for `path` alone, in the
/// caller's admission class and under `deadline`. Any worktree holding it is a
/// row, including a lone one, because the editor is not dirty there yet. A
/// worktree that could not be read, or was not read before the deadline, makes
/// the answer partial (`ok: false`, `truncated`, and the counts): an empty
/// `items` is evidence of absence only when those say the scan was complete.
/// The symbol verdict is attached when two or more worktrees hold the file; a
/// caller that classifies the edit itself asks [`scan_holders_of_path`].
pub fn collision_for_path(
    repo_path: &str,
    path: &str,
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    entity_collision::enrich_item(scan_holders_of_path(repo_path, path, deadline), Some(path))
}

/// What one other worktree holds dirty, for [`dirty_elsewhere`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirtyElsewhereWorktree {
    pub path: String,
    pub branch: Option<String>,
    /// Dirty paths, repo-relative, cut at the per-worktree path cap.
    pub files: Vec<String>,
    /// Whether this worktree's status was read. `files` empty with `false` is
    /// "not looked at", never "nothing dirty".
    pub scanned: bool,
    /// Why it was not read; empty when it was.
    pub error: String,
    /// `files` stopped at the path cap.
    pub truncated: bool,
}

/// Every other worktree's dirty files, for a caller that has not chosen a file
/// yet. See [`dirty_elsewhere`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirtyElsewhere {
    /// Every other worktree was read in full.
    pub ok: bool,
    pub error: String,
    pub worktrees: Vec<DirtyElsewhereWorktree>,
    /// Worktrees past the scan cap, never read.
    pub unscanned_worktrees: u32,
    /// Registered, unlocked worktrees whose directory no longer exists. They
    /// hold no files, so they are named here and do not make `ok` false. A
    /// locked one whose directory is gone is a failed read.
    #[serde(default)]
    pub missing_worktrees: Vec<String>,
    /// What this answer can establish, and what it cannot.
    pub establishes: String,
}

const DIRTY_ELSEWHERE_ESTABLISHES: &str = "Lists the uncommitted files of every other worktree, so you can see whether a file you mean to edit is held. It cannot know which file you will edit: a clean worktree has no overlap with anyone yet. Before editing a file, ask waylode_collision_risk with its path; a worktree with scanned false was not read and says nothing.";

/// The dirty files of every worktree of `repo_path` except `repo_path`'s own.
///
/// The pre-edit view for a worktree that is itself clean, where the overlap
/// list is empty by construction. Capped like the collision scan
/// ([`MAX_COLLISION_SCANS`] worktrees, [`worktree::MAX_CHANGED_PATHS`] paths
/// each) and read in the caller's admission class; a worktree that could not be
/// read is listed with its error, and makes `ok` false.
pub fn dirty_elsewhere(repo_path: &str) -> DirtyElsewhere {
    let failed = |error: String| DirtyElsewhere {
        ok: false,
        error,
        worktrees: Vec::new(),
        unscanned_worktrees: 0,
        missing_worktrees: Vec::new(),
        establishes: DIRTY_ELSEWHERE_ESTABLISHES.to_string(),
    };
    let list = match worktree::list_worktrees_lite(repo_path) {
        Ok(list) => list,
        Err(error) => return failed(error.into_message()),
    };
    let (others, gone): (Vec<&WorktreeInfo>, Vec<&WorktreeInfo>) = list
        .iter()
        .filter(|w| !w.is_bare && !same_path(&w.path, repo_path))
        .partition(|w| !matches!(w.status_read, StatusRead::Missing));
    let missing_worktrees: Vec<String> = gone.into_iter().map(|w| w.path.clone()).collect();
    let max_collision_scans = crate::tool_config::fleet_limits().max_collision_scans;
    let unscanned = others.len().saturating_sub(max_collision_scans);
    let caller = CallerScope::capture();
    let worktrees: Vec<DirtyElsewhereWorktree> = others
        .into_iter()
        .take(max_collision_scans)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|wt| {
            let read = caller.run(|| changed_paths_within(&wt.path, None));
            let (files, truncated, error) = match read {
                Ok((files, truncated)) => (files, truncated, String::new()),
                Err(error) => (Vec::new(), false, error.into_message()),
            };
            DirtyElsewhereWorktree {
                path: wt.path.clone(),
                branch: wt.branch.clone(),
                scanned: error.is_empty(),
                files,
                error,
                truncated,
            }
        })
        .collect();
    let unread = worktrees.iter().filter(|w| !w.scanned).count();
    let error = worktrees
        .iter()
        .find(|w| !w.scanned)
        .map(|w| w.error.clone())
        .unwrap_or_default();
    DirtyElsewhere {
        ok: unread == 0 && unscanned == 0,
        error,
        worktrees,
        unscanned_worktrees: unscanned as u32,
        missing_worktrees,
        establishes: DIRTY_ELSEWHERE_ESTABLISHES.to_string(),
    }
}

/// [`collision_for_path`] as the `gitpulse_collision_risk {path}` answer: the
/// one row for `path` (a lone holder included) and the scan's coverage counts,
/// and nothing else. The shared-worktree list is a repo-wide fact the
/// path-limited read did not gather, so it is left empty rather than reported
/// from a scan that only looked at one file.
pub fn collision_row_for_path(repo_path: &str, path: &str) -> CollisionRisk {
    let mut risk = collision_for_path(repo_path, path, None);
    risk.shared_worktrees.clear();
    risk.shared_worktree_files = 0;
    attach_file_claims(&mut risk, repo_path, Some(path));
    risk
}

/// How many claim rows one answer carries. The store holds up to
/// [`claims::DEFAULT_CAP`], and a wave no longer reads this list to hold
/// anything back, so an answer stays a bounded size: past this the newest rows
/// are kept, `claims_truncated` is set and `claims_total` says how many matched.
pub(crate) const MAX_RETURNED_CLAIMS: usize = 256;

/// Fills `file_claims` from the sidecar. A missing store stays empty. A failed
/// read sets `claims_error` and does not change `ok`: the porcelain scan and
/// the claim store are different checks, and one failing must not look like
/// the other succeeded or like neither ran. A store read with unreadable lines
/// skipped keeps its rows and says so in `claims_error`; a list cut at its cap
/// says so in `claims_truncated` and `claims_total`.
fn attach_file_claims(risk: &mut CollisionRisk, repo_path: &str, only: Option<&str>) {
    let now = claims::now_ms();
    match claims::read_unified(Path::new(repo_path), now) {
        Ok(read) => {
            if let Some(degraded) = read.degraded() {
                risk.claims_error = degraded;
            }
            let mut rows = read.rows;
            if let Some(path) = only {
                let wanted = claims::normalize_rel(path).unwrap_or_else(|_| path.to_string());
                rows.retain(|claim| claim.path == wanted || claim.path == path);
            }
            if rows.len() > MAX_RETURNED_CLAIMS {
                risk.claims_total = u32::try_from(rows.len()).unwrap_or(u32::MAX);
                risk.claims_truncated = true;
                // Rows are oldest first: the newest are the ones kept.
                rows.drain(0..rows.len() - MAX_RETURNED_CLAIMS);
            }
            risk.file_claims = rows;
        }
        Err(error) => risk.claims_error = error,
    }
}

/// [`collision_for_path`] without the symbol verdict: who holds `path`, and how
/// much of the family was read to say so.
///
/// The bound is [`MAX_COLLISION_SCANS`] status reads, one per worktree, the
/// same cap as the repo-wide scan: a family past it has its tail counted in
/// `unscanned_worktrees` and the answer is partial, never clean.
pub fn scan_holders_of_path(
    repo_path: &str,
    path: &str,
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    scan_holders_observed(repo_path, path, &live_sessions::observe(), deadline)
}

fn scan_holders_observed(
    repo_path: &str,
    path: &str,
    observation: &live_sessions::Observation,
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    match worktree::list_worktrees_lite(repo_path) {
        Ok(list) => {
            let read = |worktree: &str, deadline: Option<&worktree::ScanDeadline>| -> PathsRead {
                worktree::changed_paths_only(worktree, path, deadline)
            };
            collision_from_list_reading(
                &list,
                &live_in(observation, &list),
                deadline,
                &read,
                CollisionScope {
                    focus: Some(path),
                    involving: None,
                },
            )
        }
        Err(error) => empty_collisions(error.into_message()),
    }
}

/// Default deadline for repo-wide collision risk scans (`cmd_collision_risk`,
/// embedded `WorkSnapshot` collisions, and backend push updates).
pub const COLLISION_RISK_DEADLINE: Duration = Duration::from_secs(5);

/// Overlapping dirty files across worktrees of `repo_path`, and dirty files
/// in any worktree two live agent sessions share.
///
/// The repo-wide view: porcelain paths only, no symbol verdict. A caller that
/// is about to edit one file asks [`collision_for_path`] instead.
pub fn collision_risk(repo_path: &str) -> CollisionRisk {
    collision_risk_observed(repo_path, &live_sessions::observe())
}

/// Computes repo-wide [`CollisionRisk`] directly from an already-scanned
/// worktree slice (e.g. `list_worktrees_scanned(repo_path, ScanDepth::Dirty)`),
/// reusing in-memory `StatusRead` entries with zero additional `git status`
/// passes, bounded by `deadline`.
pub fn collision_risk_from_worktrees(
    repo_path: &str,
    list: &[WorktreeInfo],
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    if deadline.is_some_and(worktree::ScanDeadline::expired) {
        return empty_collisions("collision scan exceeded deadline".to_string());
    }
    let observation = live_sessions::observe();
    collision_risk_from_worktrees_observed(repo_path, list, &observation, deadline)
}

/// [`collision_risk_from_worktrees`] over a caller-supplied live-session observation.
pub(crate) fn collision_risk_from_worktrees_observed(
    repo_path: &str,
    list: &[WorktreeInfo],
    observation: &live_sessions::Observation,
    deadline: Option<&worktree::ScanDeadline>,
) -> CollisionRisk {
    if deadline.is_some_and(worktree::ScanDeadline::expired) {
        return empty_collisions("collision scan exceeded deadline".to_string());
    }
    let mut risk = collision_from_list(list, &live_in(observation, list), deadline);
    if deadline.is_some_and(worktree::ScanDeadline::expired) {
        if risk.claims_error.is_empty() {
            risk.claims_error = "file claims skipped: collision scan deadline expired".into();
        }
    } else {
        attach_file_claims(&mut risk, repo_path, None);
    }
    risk
}

/// [`collision_risk`] over a live-session observation the caller made.
fn collision_risk_observed(
    repo_path: &str,
    observation: &live_sessions::Observation,
) -> CollisionRisk {
    let mut risk = match worktree::list_worktrees_lite(repo_path) {
        Ok(list) => collision_from_list(&list, &live_in(observation, &list), None),
        Err(error) => empty_collisions(error.into_message()),
    };
    attach_file_claims(&mut risk, repo_path, None);
    risk
}

fn to_changed(file: &FileStatus) -> ChangedFile {
    ChangedFile {
        path: file.path.clone(),
        status_code: file.status_code.clone(),
        is_staged: file.is_staged,
        is_conflicted: file.is_conflicted,
        additions: file.additions as u32,
        deletions: file.deletions as u32,
        // Dropping these turned "the diff for this row could not be read" into
        // `additions: 0, deletions: 0`, which reads as a measured fact.
        warnings: file.warnings.clone(),
    }
}

/// Do two path strings name the same directory?
///
/// A literal comparison is not enough on macOS, where every temporary directory
/// lives under `/var/folders/...` and `/var` is a symlink to `/private/var`.
/// `git worktree list` prints the resolved form while a caller passes whatever
/// it was given, so the two disagree for the same directory — and the caller is
/// then told its own repository "was not in this repository's worktree
/// listing".
///
/// Canonicalization is attempted on both sides and the literal comparison is
/// the fallback, because a worktree that was removed between the listing and
/// this call cannot be canonicalized and must still compare equal to itself.
pub(crate) fn same_path(left: impl AsRef<Path>, right: impl AsRef<Path>) -> bool {
    let (left, right) = (left.as_ref(), right.as_ref());
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Resolves the worktree an insights read is about, and proves it belongs to
/// `repo_path`.
///
/// Without this, `worktree_path` was taken on trust: a path naming a totally
/// unrelated repository came back stamped with `repo_path`'s identity, so the
/// answer described one repository while claiming to describe another. The
/// ledger route has always authenticated this pair; these read tools now use
/// the same gate. The returned path is the canonical one git registered, so
/// later comparisons against the worktree listing are not defeated by
/// symlinks or a trailing slash.
fn resolve_target(repo_path: &str, worktree_path: Option<&str>) -> Result<String, CommandError> {
    let Some(requested) = worktree_path else {
        // No worktree named: the repository itself is the target, and there is
        // no second identity to authenticate.
        return Ok(repo_path.to_string());
    };
    if Path::new(requested) == Path::new(repo_path) {
        return Ok(repo_path.to_string());
    }
    let family = worktree::resolve_worktree_family_git_safe(repo_path, requested)?;
    Ok(family.worktree.to_string_lossy().into_owned())
}

/// Working-tree file list for one worktree, capped and counted.
///
/// `worktree_path` must be a checkout of `repo_path`; one that is not is
/// refused rather than read, because the payload stamps `repo_path` on
/// whatever it returns.
pub fn active_changes(
    repo_path: &str,
    worktree_path: Option<&str>,
    limit: Option<u32>,
) -> ActiveChanges {
    let requested = worktree_path.unwrap_or(repo_path);
    match resolve_target(repo_path, worktree_path) {
        Ok(target) => changes_in(repo_path, &target, limit),
        Err(error) => failed_changes(repo_path, requested, error.into_message()),
    }
}

/// What HEAD named at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeadReading {
    oid: Option<String>,
    branch: Option<String>,
    /// Why there is no `oid`.
    note: Option<String>,
}

fn read_head(target: &str) -> HeadReading {
    let read = || -> Result<(Option<String>, Option<String>), CommandError> {
        let checkout = validate_repo_git_safe(target)?;
        let branch = crate::engine::git_reader::head_branch_name(&checkout)?;
        let oid = crate::engine::git_reader::head_oid_or_unborn(&checkout)?;
        Ok((oid, branch))
    };
    match read() {
        Ok((oid, branch)) => HeadReading {
            note: oid
                .is_none()
                .then(|| "this branch has no commit yet".to_string()),
            oid,
            branch,
        },
        Err(error) => HeadReading {
            oid: None,
            branch: None,
            note: Some(format!("HEAD could not be read: {}", error.message())),
        },
    }
}

/// Status passes one call makes before it gives up on a HEAD that keeps moving.
const HEAD_READ_TRIES: usize = 3;

/// `read` between two readings of HEAD that agree, with what they said and when
/// the read began. Status and HEAD come from different files, so a commit
/// landing between them would pair the old list with the new commit: a list of
/// uncommitted files that are in fact in `head_oid`. A HEAD that never holds
/// still is reported as such, not guessed.
fn beside_a_still_head<T>(
    head: impl Fn() -> HeadReading,
    read: impl Fn() -> T,
) -> (T, HeadReading, u64) {
    let mut before = head();
    let mut tries = 1;
    loop {
        let began = claims::now_ms();
        let value = read();
        let after = head();
        if after == before {
            return (value, after, began);
        }
        if tries == HEAD_READ_TRIES {
            let note = "HEAD moved while the working tree was read, each time it was tried";
            let moved = HeadReading {
                oid: None,
                branch: None,
                note: Some(note.to_string()),
            };
            return (value, moved, began);
        }
        tries += 1;
        before = after;
    }
}

/// [`active_changes`] for a target already proven to belong to `repo_path`, so
/// a caller that has resolved the family does not pay for a second resolution.
fn changes_in(repo_path: &str, target: &str, limit: Option<u32>) -> ActiveChanges {
    let cap = (limit.unwrap_or(MAX_ACTIVE_FILES as u32) as usize).clamp(1, 500);
    let (status, head, captured_at_ms) =
        beside_a_still_head(|| read_head(target), || GitReader::get_status(target));
    match status {
        Ok(files) => {
            let total = files.len() as u32;
            let truncated = files.len() > cap;
            let kept: Vec<FileStatus> = files.iter().take(cap).cloned().collect();
            // Totals describe the whole worktree, like `total`; only the row
            // list is capped. Counting the rows kept understated them.
            let counts = count_statuses(&files);
            ActiveChanges {
                repo_path: repo_path.to_string(),
                worktree_path: target.to_string(),
                head_oid: head.oid,
                branch: head.branch,
                head_note: head.note,
                captured_at_ms,
                ok: true,
                error: String::new(),
                shown: kept.len() as u32,
                files: kept.iter().map(to_changed).collect(),
                total,
                truncated,
                staged: counts.staged,
                unstaged: counts.unstaged,
                untracked: counts.untracked,
                conflicted: counts.conflicted,
                additions: counts.additions,
                deletions: counts.deletions,
                churn_warnings: counts.churn_warnings,
                churn_overflowed: counts.churn_overflowed,
            }
        }
        Err(error) => failed_changes(repo_path, target, error.into_message()),
    }
}

/// The worktree row for a checkout the listing did not describe.
///
/// Everything git would have supplied is left unset rather than defaulted to a
/// value that reads as read; the context's `worktree_ok` says why. The agent
/// labels are derived from the path text alone, so they are as true here as
/// anywhere. Built by [`summarise_worktree`], so this row cannot drift from a
/// listed one.
fn unlisted_worktree(target: &str, operation_kind: String, operation_ok: bool) -> WorktreeSummary {
    summarise_worktree(&unlisted_info(target), operation_kind, operation_ok)
}

/// A listing entry for a checkout git did not describe: its path and
/// directory name, and nothing git would have supplied.
fn unlisted_info(target: &str) -> WorktreeInfo {
    WorktreeInfo {
        path: target.to_string(),
        name: Path::new(target)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| target.to_string()),
        head: String::new(),
        branch: None,
        is_bare: false,
        is_detached: false,
        is_main: false,
        is_locked: false,
        lock_reason: None,
        is_prunable: false,
        prunable_reason: None,
        dirty_files: None,
        diff_stat: None,
        main_divergence: None,
        active_routes: Vec::new(),
        scan_note: None,
        status_read: worktree::StatusRead::NotRead,
    }
}

/// A context for a worktree that could not be tied to the repository.
///
/// Every facet reports the same failure, because not one of them ran: reading
/// the named path anyway is what let an unrelated repository's files come back
/// stamped with this repository's identity.
fn unresolved_context(
    repo_path: &str,
    requested: &str,
    error: String,
    include_blast: bool,
) -> ChangeContext {
    ChangeContext {
        repo_path: repo_path.to_string(),
        worktree: unlisted_worktree(requested, String::new(), false),
        worktree_ok: false,
        worktree_error: error.clone(),
        task_id: String::new(),
        task_ok: false,
        task_error: error.clone(),
        changes: failed_changes(repo_path, requested, error.clone()),
        collisions: empty_collisions(error.clone()),
        operation: None,
        operation_ok: false,
        operation_error: error.clone(),
        ledger_freshness: crate::ledger::Freshness::unavailable(
            "the repository was not resolved, so the ledger was not read",
        ),
        impact: None,
        impact_ok: false,
        impact_error: error.clone(),
        blast: None,
        blast_ok: include_blast.then_some(false),
        blast_error: include_blast.then_some(error),
    }
}

/// Narrows a repository-wide risk to the rows that involve one worktree.
///
/// The row counts follow the rows they describe. The scan-coverage fields —
/// `ok`, `error`, `scanned_worktrees`, `unscanned_worktrees`,
/// `failed_worktrees`, `truncated` — are facts about the scan, not about these
/// rows, and are carried through untouched: they are the only thing that says
/// whether an empty list means "nothing collides here" or "we could not tell".
fn collisions_involving(risk: CollisionRisk, target: &str) -> CollisionRisk {
    let items: Vec<CollisionItem> = risk
        .items
        .into_iter()
        .filter(|item| {
            item.worktrees
                .iter()
                .any(|party| same_path(&party.path, target))
        })
        .collect();
    let mut involved = std::collections::BTreeSet::new();
    for item in &items {
        for party in &item.worktrees {
            involved.insert(party.path.clone());
        }
    }
    let shared_worktrees: Vec<SharedWorktree> = risk
        .shared_worktrees
        .into_iter()
        .filter(|w| same_path(&w.path, target))
        .collect();
    CollisionRisk {
        overlapping_files: items.len() as u32,
        worktrees_involved: involved.len() as u32,
        items,
        shared_worktree_files: shared_worktrees.iter().map(|w| w.files.len() as u32).sum(),
        shared_worktrees,
        ..risk
    }
}

/// Projects the legacy [`ChangeContextBlast`] shape directly from the single
/// bounded hunk-seeded [`crate::codeintel::ChangeImpactSummary`] result so
/// enabling `include_blast` executes zero extra DevMap queries.
fn project_change_context_blast(
    impact: Option<&crate::codeintel::ChangeImpactSummary>,
    impact_ok: bool,
    impact_error: &str,
) -> (Option<ChangeContextBlast>, bool, Option<String>) {
    if !impact_ok {
        let error = if impact_error.is_empty() {
            "DevMap code intelligence store is unavailable".to_string()
        } else {
            impact_error.to_string()
        };
        return (None, false, Some(error));
    }

    let Some(summary) = impact else {
        return (
            None,
            false,
            Some("DevMap blast probe could not run".to_string()),
        );
    };

    let freshness = summary.freshness.clone().unwrap_or_default();
    let complete = summary.complete && !summary.truncated;

    (
        Some(ChangeContextBlast {
            change: summary.change.clone(),
            complete,
            truncated: summary.truncated,
            seeds_count: summary.seed_count,
            impacted_count: summary.impacted_symbols_total,
            unattributed_count: summary.unattributed_count,
            impacted: summary.impacted.clone(),
            unattributed: summary.unattributed.clone(),
            affected_tests: summary.affected_tests.clone(),
            walk_incomplete: summary.walk_incomplete.clone(),
            freshness,
        }),
        true,
        None,
    )
}

/// In-flight context for one worktree: changes, parked operation, bound task,
/// collisions that involve it, and one bounded hunk-seeded DevMap `impact`
/// probe with index freshness.
///
/// `worktree_path` must be a checkout of `repo_path`, and each probe reports
/// whether it ran.
pub fn change_context(repo_path: &str, worktree_path: Option<&str>) -> ChangeContext {
    change_context_with_options(repo_path, worktree_path, false)
}

/// In-flight context for one worktree with a bounded hunk-seeded DevMap
/// `impact` probe (including `impact.freshness`) and an optional legacy
/// `blast` projection when `include_blast` is `true`.
///
/// Default `impact` runs one bounded hunk-seeded DevMap probe; setting
/// `include_blast` to `true` only projects the legacy `blast`, `blast_ok`, and
/// `blast_error` fields from that same probe without running extra DevMap
/// queries. When `include_blast` is `false`, `blast`, `blast_ok`, and
/// `blast_error` are omitted from the serialized payload.
pub fn change_context_with_options(
    repo_path: &str,
    worktree_path: Option<&str>,
    include_blast: bool,
) -> ChangeContext {
    let requested = worktree_path.unwrap_or(repo_path).to_string();
    let target = match resolve_target(repo_path, worktree_path) {
        Ok(path) => path,
        Err(error) => {
            return unresolved_context(repo_path, &requested, error.into_message(), include_blast)
        }
    };

    let (operation, operation_ok, operation_error) =
        match validate_repo_git_safe(&target).and_then(|repo| repo_op::detect(&repo)) {
            Ok(found) => (found, true, String::new()),
            Err(error) => (None, false, error.into_message()),
        };
    let operation_kind = operation
        .as_ref()
        .map(|op| format!("{:?}", op.kind))
        .unwrap_or_default();

    // Only the target's dirty count is read, so only the target is scanned:
    // a full listing scanned up to 32 worktrees to describe one.
    //
    // The listing is read once and also answers the collision question: the
    // rows are cut to this worktree's before the row cap, so one of its files
    // cannot be dropped for sorting after thirty-two others'.
    let listed = worktree::list_worktrees_lite(repo_path);
    let collisions = match &listed {
        Ok(list) => collisions_involving(
            collision_from_list_reading(
                list,
                &live_in(&live_sessions::observe(), list),
                None,
                &changed_paths_within,
                CollisionScope {
                    focus: None,
                    involving: Some(&target),
                },
            ),
            &target,
        ),
        Err(error) => empty_collisions(error.message().to_string()),
    };
    let (worktree, worktree_ok, worktree_error) = match listed {
        Ok(list) => match list.into_iter().find(|w| same_path(&w.path, &target)) {
            Some(mut found) => {
                worktree::scan_dirty(&mut found);
                (
                    summarise_worktree(&found, operation_kind, operation_ok),
                    true,
                    String::new(),
                )
            }
            // Registered a moment ago and gone from the listing now, or a git
            // that prints a path neither form of comparison matches. Either
            // way the row below is not something git said.
            None => (
                unlisted_worktree(&target, operation_kind, operation_ok),
                false,
                format!("worktree '{target}' was not in this repository's worktree listing"),
            ),
        },
        Err(error) => (
            unlisted_worktree(&target, operation_kind, operation_ok),
            false,
            error.into_message(),
        ),
    };

    let (task_id, task_ok, task_error) =
        match crate::ledger::bindings::resolve_for_read(repo_path, &target) {
            Ok(found) => (found.unwrap_or_default(), true, String::new()),
            Err(error) => (String::new(), false, error.to_string()),
        };

    // The family was resolved above, so the target needs no second proof.
    let changes = changes_in(repo_path, &target, None);
    let (impact, impact_ok, impact_error) = match crate::codeintel::change_context_impact(
        &target,
        &changes,
        worktree.branch.as_deref(),
    ) {
        Ok(summary) => (Some(summary), true, String::new()),
        Err(error) => (None, false, error),
    };
    let (blast, blast_ok, blast_error) = if include_blast {
        let (summary, ok, error) =
            project_change_context_blast(impact.as_ref(), impact_ok, &impact_error);
        (summary, Some(ok), error)
    } else {
        (None, None, None)
    };

    ChangeContext {
        repo_path: repo_path.to_string(),
        worktree,
        worktree_ok,
        worktree_error,
        task_id,
        task_ok,
        task_error,
        changes,
        collisions,
        operation,
        operation_ok,
        operation_error,
        ledger_freshness: ledger_freshness(repo_path),
        impact,
        impact_ok,
        impact_error,
        blast,
        blast_ok,
        blast_error,
    }
}

/// The freshness of the ledger a read of `repo_path` consults: its anchor's,
/// or unavailable with the reason when the anchor cannot be named.
pub(crate) fn ledger_freshness(repo_path: &str) -> crate::ledger::Freshness {
    match crate::ledger::bindings::repository_freshness_readonly(repo_path) {
        Ok(freshness) => freshness,
        Err(error) => crate::ledger::Freshness::unavailable(error.to_string()),
    }
}

/// Where one of the app's bundled executables is, and whether a bare name
/// would reach it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BinaryStatus {
    found: bool,
    path: String,
    error: String,
    /// The bare command name resolves on `PATH`. The plugin's own manifests
    /// name it bare, so with an empty `PATH` they cannot start it even when
    /// `found`.
    on_path: bool,
}

/// `gitpulse-mcp`, or the target-triple build Tauri names it (`gitpulse-mcp-<triple>`).
fn looks_like_binary(name: &str, stem: &str) -> bool {
    let name = name.trim_suffix(".exe");
    name == stem
        || name
            .strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with('-'))
}

/// Whether `stem` is an executable file in one of the directories of `path_var`.
/// `None` and an empty value find nothing.
fn on_path_in(stem: &str, path_var: Option<std::ffi::OsString>) -> bool {
    let Some(path_var) = path_var else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        !dir.as_os_str().is_empty()
            && [stem.to_string(), format!("{stem}.exe")]
                .iter()
                .any(|name| dir.join(name).is_file())
    })
}

/// Resolves one bundled executable: an explicit `primary_env` (or `legacy_env`)
/// override, else this process itself or a file beside it (the app bundle's
/// `Contents/MacOS`).
fn resolve_bundled_binary(primary_env: &str, legacy_env: &str, stem: &str) -> BinaryStatus {
    let on_path = on_path_in(stem, std::env::var_os("PATH"));
    let missing = |error: String| BinaryStatus {
        error,
        on_path,
        ..BinaryStatus::default()
    };
    let found = |path: String| BinaryStatus {
        found: true,
        path,
        error: String::new(),
        on_path,
    };
    if let Some((explicit, which_env)) =
        crate::env_compat::var_compat(primary_env, legacy_env).map(|val| {
            let env_name = if std::env::var_os(primary_env).is_some() {
                primary_env
            } else {
                legacy_env
            };
            (val, env_name)
        })
    {
        if Path::new(&explicit).is_file() {
            return found(explicit);
        }
        return BinaryStatus {
            path: explicit,
            ..missing(format!("{which_env} does not point at a file"))
        };
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return missing(format!("could not resolve this process path: {e}")),
    };
    if looks_like_binary(
        exe.file_name().and_then(|n| n.to_str()).unwrap_or_default(),
        stem,
    ) && exe.is_file()
    {
        return found(exe.to_string_lossy().into_owned());
    }
    let Some(dir) = exe.parent() else {
        return missing(format!("{stem} is not next to this process"));
    };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_file() && looks_like_binary(name, stem) {
                return found(path.to_string_lossy().into_owned());
            }
        }
    }
    missing(format!(
        "{stem} is not next to this app. Build it with `cargo build --bin {stem} --manifest-path src-tauri/Cargo.toml`, or set {primary_env}."
    ))
}

/// The path of a helper executable that ships beside the app (the bundle's
/// `Contents/MacOS` on macOS, or beside the executable on Windows and Linux),
/// or why it could not be found. `primary_env`/`legacy_env` override, as they
/// do for the copy-paste setup above.
pub(crate) fn bundled_binary_compat(
    primary_env: &str,
    legacy_env: &str,
    stem: &str,
) -> Result<std::path::PathBuf, String> {
    let status = resolve_bundled_binary(primary_env, legacy_env, stem);
    if status.found {
        Ok(status.path.into())
    } else {
        Err(status.error)
    }
}

/// Single-quotes `text` for a POSIX shell.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Single-quotes `text` for PowerShell, which reads a single-quoted string
/// literally: `$`, a backtick, `%`, `&`, `\` and `"` are all plain text, and
/// only a single quote needs doubling. Text that cannot be quoted that way is
/// refused rather than emitted: a control character (a newline would end the
/// statement) or one of the typographic single quotes PowerShell also treats
/// as a quote, which would close the string early.
fn ps_quote(text: &str) -> Result<String, String> {
    if let Some(bad) = text
        .chars()
        .find(|c| c.is_control() || matches!(c, '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}'))
    {
        return Err(format!(
            "{text:?} cannot be safely quoted for PowerShell (it contains {bad:?})"
        ));
    }
    Ok(format!("'{}'", text.replace('\'', "''")))
}

/// `json` with every non-ASCII character written as a `\u` escape, so a
/// PowerShell console of any code page prints exactly the bytes meant.
fn ascii_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// Why a deciding hook refuses when `binary` is missing.
fn blocked_reason(binary: &str) -> String {
    format!("GitPulse blocked this call: its safety hook {binary} cannot run. Reinstall GitPulse or set the hook path in Settings.")
}

/// What a session is told at start when `binary` is missing.
fn hooks_off_warning(binary: &str) -> String {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!(
                "WARNING: GitPulse's safety hooks cannot run ({binary} is missing), so the collision guard and command gate are OFF in this session."
            )
        }
    })
    .to_string()
}

/// The PowerShell command for a Windows `session-brief`: with the binary
/// missing it prints the same warning JSON as Unix (ASCII-escaped, so a console
/// of any code page prints it intact) and exits 0; otherwise it runs the
/// binary. It is the one Windows hook left in shell form, because a hook that
/// cannot start in exec form can say nothing to the session (the docs show a
/// `SessionStart` failure to the user only, never to Claude), and it decides
/// nothing, so exiting 0 for a binary that never ran loses a warning, not a
/// verdict. Errs for a `binary` PowerShell cannot quote ([`ps_quote`]).
/// [`session_brief_powershell_binary`] reads the binary back out of it.
fn session_brief_powershell(binary: &str, args: &str) -> Result<String, String> {
    let quoted = ps_quote(binary)?;
    Ok(format!(
        "if (-not (Test-Path -LiteralPath {quoted} -PathType Leaf)) {{ [Console]::Out.Write({}); exit 0 }}; & {quoted} {args}; exit $LASTEXITCODE",
        ps_quote(&ascii_json(&hooks_off_warning(binary)))?
    ))
}

/// The binary, as it is quoted there, that a [`session_brief_powershell`] command runs;
/// `None` for any other command.
pub(crate) fn session_brief_powershell_binary(command: &str) -> Option<&str> {
    let (quoted, rest) = command
        .strip_prefix("if (-not (Test-Path -LiteralPath ")?
        .split_once(" -PathType Leaf)) { [Console]::Out.Write(")?;
    rest.ends_with(&format!(
        "; exit 0 }}; & {quoted} session-brief; exit $LASTEXITCODE"
    ))
    .then_some(quoted)?
    .strip_prefix('\'')?
    .strip_suffix('\'')
}

/// Rewrites one Windows hook `handler` to run `binary` with `args`.
///
/// Every hook is exec form (docs: "`args` is set ... Claude Code resolves
/// `command` as an executable ... and spawns it directly ... There is no
/// shell"): `command` is the absolute path, `args` the subcommand words, so
/// there is no quoting to get wrong, stdin reaches the binary untouched, and a
/// missing or unrunnable executable is a documented "can't start" failure. The
/// deciding hooks (`collision-guard`, `command-gate`) add `"onFailure":
/// "block"`, which turns that failure (and any exit other than 0 or 2) into a
/// block like exit 2. Exactly one exception, `session-brief` (see
/// [`session_brief_powershell`]), keeps a pinned PowerShell form unless its
/// path cannot be quoted for PowerShell, in which case it is exec form too. So
/// is one for a bare name, which is found on `PATH`: there is no path to look for
/// a missing file at, and the check would look in the session's own folder.
///
/// Versions: `onFailure` requires Claude Code v2.1.295 or later (the docs'
/// command-hook field table). The docs give no minimum version for `args` and
/// say nothing of what an older Claude Code does with a key it does not know,
/// so neither is assumed: a host that ignored `args` would start the binary
/// bare, and `gitpulse-hook` with no subcommand exits 2 (a block) rather than
/// 0. A host older than 2.1.295 that ignores `onFailure` would treat a missing
/// executable as a non-blocking failure and allow the call.
///
/// The launch-time `--settings` hooks GitPulse injects into the claude sessions
/// it starts use this same function on Windows
/// ([`crate::workbench::claude_hook::settings_hooks_for`]); there is no second
/// Windows renderer. Notify-only hooks carry no `onFailure`, in both copies.
///
/// `args` come from the plugin's own manifest and must be plain words; a
/// `binary` with a control character is refused. Pure and not `cfg(windows)`,
/// so every test runs it; none runs it on Windows.
pub(crate) fn windows_hook_handler(
    handler: &mut serde_json::Value,
    binary: &str,
    args: &str,
) -> Result<(), String> {
    use serde_json::Value;
    if args.is_empty()
        || !args
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' '))
    {
        return Err(format!("unexpected hook arguments: {args:?}"));
    }
    if binary.is_empty() || binary.chars().any(char::is_control) {
        return Err(format!("{binary:?} is not a usable hook path"));
    }
    let words: Vec<&str> = args.split_whitespace().collect();
    let fields = handler
        .as_object_mut()
        .ok_or("a hook handler is not an object")?;
    for stale in ["shell", "args", "onFailure"] {
        fields.remove(stale);
    }
    let brief = match words.first() {
        Some(&"session-brief") if binary.contains(['/', '\\']) => {
            session_brief_powershell(binary, args).ok()
        }
        _ => None,
    };
    if let Some(command) = brief {
        fields.insert("command".into(), Value::String(command));
        fields.insert("shell".into(), Value::String("powershell".into()));
        return Ok(());
    }
    fields.insert("command".into(), Value::String(binary.to_string()));
    fields.insert(
        "args".into(),
        Value::Array(words.iter().map(|w| Value::String((*w).into())).collect()),
    );
    if matches!(words.first(), Some(&("collision-guard" | "command-gate"))) {
        fields.insert("onFailure".into(), Value::String("block".into()));
    }
    Ok(())
}

/// The plugin's MCP manifest with `waylode` (or legacy `gitpulse`) started by
/// `binary`'s absolute path. A bare `waylode-mcp` only works when something put
/// it on `PATH`, and a released app does not.
fn mcp_config_with(template: &str, binary: &str) -> Result<String, String> {
    let mut value: serde_json::Value =
        serde_json::from_str(template).map_err(|e| format!("the MCP manifest is not JSON: {e}"))?;
    let servers = value
        .pointer_mut("/mcpServers")
        .and_then(|s| s.as_object_mut())
        .ok_or("the MCP manifest has no waylode server")?;
    let key = if servers.contains_key("waylode") {
        "waylode"
    } else {
        "gitpulse"
    };
    let server = servers
        .get_mut(key)
        .and_then(|s| s.as_object_mut())
        .ok_or("the MCP manifest has no waylode server")?;
    server.insert(
        "command".into(),
        serde_json::Value::String(binary.to_string()),
    );
    serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
}

/// The plugin's hooks manifest with every `gitpulse-hook` spelled as the
/// absolute path of `binary`.
///
/// The hooks that decide something (`collision-guard`, `command-gate`) also
/// refuse when the binary is missing: a host treats a hook that cannot start as
/// a non-blocking error and runs the call anyway, so the bare command left the
/// gate silently off. Exit status 2 is the host's "block", with the reason on
/// stderr. `session-brief` cannot block anything, so it tells the session
/// instead. Reports (`notify`) stay as they are: losing one loses a
/// notification, never a decision. The worktree hooks keep their launcher
/// (`plugin_root`'s [`crate::hooks::worktree::LAUNCHER`]), named by path.
///
/// On Windows Claude Code runs a shell-form `command` with Git Bash, or
/// PowerShell when Git Bash is not installed (code.claude.com/docs/en/hooks),
/// so the shell depended on the machine. The Windows copy therefore uses the
/// documented exec form for every hook and fails closed that way: see
/// [`windows_hook_handler`], which also records the Claude Code versions
/// involved. The worktree hooks are unsafe there: a missing binary would fail
/// every `WorktreeCreate`, where Claude Code's own `git worktree add` would have
/// succeeded. So the Windows copy leaves `WorktreeCreate` and `WorktreeRemove`
/// out, and Claude Code makes those worktrees itself, until the launcher is
/// qualified there.
fn hooks_config_with(template: &str, binary: &str, plugin_root: &str) -> Result<String, String> {
    hooks_config_for(template, binary, plugin_root, cfg!(windows))
}

/// [`hooks_config_with`] for the platform `windows` names, so a test on one
/// platform can check the other's copy.
fn hooks_config_for(
    template: &str,
    binary: &str,
    plugin_root: &str,
    windows: bool,
) -> Result<String, String> {
    let mut value: serde_json::Value = serde_json::from_str(template)
        .map_err(|e| format!("the hooks manifest is not JSON: {e}"))?;
    let events = value
        .get_mut("hooks")
        .and_then(|h| h.as_object_mut())
        .ok_or("the hooks manifest has no hooks")?;
    let quoted = sh_quote(binary);
    for groups in events.values_mut() {
        for group in groups.as_array_mut().into_iter().flatten() {
            for handler in group
                .get_mut("hooks")
                .and_then(|h| h.as_array_mut())
                .into_iter()
                .flatten()
            {
                let Some(command) = handler
                    .get("command")
                    .and_then(|c| c.as_str())
                    .map(str::to_owned)
                else {
                    continue;
                };
                let command = command.as_str();
                let (bare, launched) = crate::hooks::worktree::strip_launcher(command);
                let Some(args) = bare
                    .strip_prefix("waylode-hook ")
                    .or_else(|| bare.strip_prefix("gitpulse-hook "))
                else {
                    return Err(format!("unexpected hook command: {command}"));
                };
                let worktree_event = matches!(
                    args.split_whitespace().next(),
                    Some(crate::hooks::worktree::CREATE | crate::hooks::worktree::REMOVE)
                );
                if launched != worktree_event {
                    return Err(format!(
                        "unexpected hook command: {command} (only the worktree hooks run through {})",
                        crate::hooks::worktree::LAUNCHER
                    ));
                }
                if windows {
                    windows_hook_handler(handler, binary, args)?;
                    continue;
                }
                let wrapped = if launched {
                    // Settings have no `${CLAUDE_PLUGIN_ROOT}`, so the launcher
                    // is named by path too. It runs the binary when it can and
                    // plain git when it cannot, so a missing binary never costs
                    // Claude Code a worktree.
                    // Joined with `/` as text, not `Path::join`: this is a `sh`
                    // command line, and a Windows host would put a `\` in it.
                    let launcher = format!(
                        "{}/{}",
                        plugin_root.trim_end_matches('/'),
                        crate::hooks::worktree::LAUNCHER
                    );
                    format!("sh {} {quoted} {args}", sh_quote(&launcher))
                } else {
                    match args.split_whitespace().next() {
                        Some("collision-guard" | "command-gate") => format!(
                            "[ -x {quoted} ] || {{ echo {} >&2; exit 2; }}; exec {quoted} {args}",
                            sh_quote(&blocked_reason(binary))
                        ),
                        Some("session-brief") => format!(
                            "[ -x {quoted} ] || {{ printf '%s' {}; exit 0; }}; exec {quoted} {args}",
                            sh_quote(&hooks_off_warning(binary))
                        ),
                        _ => format!("{quoted} {args}"),
                    }
                };
                handler["command"] = serde_json::Value::String(wrapped);
            }
        }
    }
    if windows {
        // Checked above like every other entry, then left out: see
        // [`hooks_config_with`].
        events.retain(|event, _| event != "WorktreeCreate" && event != "WorktreeRemove");
    }
    serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
}

fn is_native_plugin_root(path: &Path) -> bool {
    path.join(".codex-plugin/plugin.json").is_file() && path.join(".mcp.json").is_file()
}

fn resolve_plugin_root() -> (bool, String, String) {
    if let Some(explicit) =
        crate::env_compat::var_compat("WAYLODE_PLUGIN_ROOT", "GITPULSE_PLUGIN_ROOT")
    {
        let path = Path::new(&explicit);
        if is_native_plugin_root(path) {
            return (true, explicit, String::new());
        }
        return (
            false,
            explicit,
            "WAYLODE_PLUGIN_ROOT has no .codex-plugin/plugin.json or .mcp.json".into(),
        );
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // macOS app bundle: Contents/MacOS/waylode reads the package that
            // Tauri copied to Contents/Resources/plugin.
            candidates.push(dir.join("../Resources/plugin"));
            candidates.push(dir.join("plugin"));
            // Development binaries live under src-tauri/target/<profile>.
            candidates.push(dir.join("../../../plugins/waylode"));
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/waylode"));
    for candidate in candidates {
        if is_native_plugin_root(&candidate) {
            let canon = candidate
                .canonicalize()
                .unwrap_or(candidate)
                .to_string_lossy()
                .into_owned();
            return (true, canon, String::new());
        }
    }
    (
        false,
        String::new(),
        "Codex plugin package not found next to this app (expected plugin/.codex-plugin/plugin.json and plugin/.mcp.json). Set WAYLODE_PLUGIN_ROOT."
            .into(),
    )
}

/// What Settings and an installer need: binary location, native Codex plugin
/// manifests, and the tool catalog. Never claims a binary is present when the
/// file could not be found.
pub fn mcp_info() -> McpInfo {
    let mcp = resolve_bundled_binary("WAYLODE_MCP_PATH", "GITPULSE_MCP_PATH", "waylode-mcp");
    let hook = resolve_bundled_binary("WAYLODE_HOOK_PATH", "GITPULSE_HOOK_PATH", "waylode-hook");
    let (plugin_found, plugin_path, mut plugin_error) = resolve_plugin_root();
    let (plugin_manifest_json, plugin_mcp_json, mcp_config_json, hooks_config_json) =
        if plugin_found {
            let root = Path::new(&plugin_path);
            // The first thing wrong with the package is the reason Settings
            // shows; an empty config with no reason is what this replaces.
            let mut first_error: Option<String> = None;
            let mut read = |relative: &str| {
                let path = root.join(relative);
                std::fs::read_to_string(&path).unwrap_or_else(|e| {
                    first_error.get_or_insert(format!("could not read {}: {e}", path.display()));
                    String::new()
                })
            };
            let manifest = read(".codex-plugin/plugin.json");
            let mcp_template = read(".mcp.json");
            // The resolver does not require the hooks manifest, so its absence
            // is no error; a file that is there and cannot be read or parsed is.
            let hooks_path = root.join("hooks/hooks.json");
            let hooks_template = match std::fs::metadata(&hooks_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                _ => Some(read("hooks/hooks.json")),
            };
            // What Settings copies is the command that will run, so it is built
            // from the path just resolved. Nothing is offered for a binary that
            // was not found: a copy naming a bare command is the bug. The
            // template is still checked against the bare name so a malformed
            // one is reported either way.
            let mut check = |built: Result<String, String>, offered: bool| match built {
                Ok(config) if offered => config,
                Ok(_) => String::new(),
                Err(e) => {
                    first_error.get_or_insert(e);
                    String::new()
                }
            };
            let mcp_config = check(
                mcp_config_with(
                    &mcp_template,
                    if mcp.found { &mcp.path } else { "waylode-mcp" },
                ),
                mcp.found,
            );
            let hooks_config = match &hooks_template {
                Some(template) => check(
                    hooks_config_with(
                        template,
                        if hook.found {
                            &hook.path
                        } else {
                            "waylode-hook"
                        },
                        &plugin_path,
                    ),
                    hook.found,
                ),
                None => String::new(),
            };
            if let Some(error) = first_error {
                plugin_error = error;
            }
            (manifest, mcp_template, mcp_config, hooks_config)
        } else {
            (String::new(), String::new(), String::new(), String::new())
        };
    McpInfo {
        protocol_version: crate::mcp::PROTOCOL_VERSION.to_string(),
        server_name: crate::mcp::SERVER_NAME.to_string(),
        server_version: crate::mcp::server_version().to_string(),
        read_only: true,
        binary_found: mcp.found,
        binary_path: mcp.path,
        binary_error: mcp.error,
        binary_on_path: mcp.on_path,
        hook_found: hook.found,
        hook_path: hook.path,
        hook_error: hook.error,
        hook_on_path: hook.on_path,
        plugin_found,
        plugin_path,
        plugin_error,
        plugin_manifest_json,
        plugin_mcp_json,
        mcp_config_json,
        hooks_config_json,
        tools: crate::mcp::tool_catalog(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// Measurement, not a gate: the spawns one snapshot of `GP_MEASURE_REPO`
    /// makes, by argv, across every worktree directory.
    #[test]
    #[ignore = "measures a real repository named by GP_MEASURE_REPO"]
    fn measure_snapshot_spawns_on_a_real_repository() {
        let repo = std::env::var("GP_MEASURE_REPO").expect("GP_MEASURE_REPO");
        crate::test_support::trust_repo(std::path::Path::new(&repo));
        let dirs: Vec<std::path::PathBuf> = worktree::list_worktrees_lite(&repo)
            .expect("list")
            .iter()
            .map(|w| std::path::PathBuf::from(&w.path))
            .collect();
        for dir in &dirs {
            crate::test_support::trust_repo(dir);
        }
        let count = |dirs: &[std::path::PathBuf]| -> usize {
            dirs.iter()
                .map(|d| crate::engine::process::spawn_log::spawns_in(d).len())
                .sum()
        };
        for round in 0..3 {
            let before = count(&dirs);
            let started = Instant::now();
            let snap = snapshot(&repo);
            println!(
                "round {round}: {} worktrees, {} spawns, {:?}, ok(worktrees={}, changes={}, collisions={})",
                dirs.len(),
                count(&dirs) - before,
                started.elapsed(),
                snap.worktrees.ok,
                snap.changes.ok,
                snap.collisions.ok
            );
        }
        let mut by_argv: std::collections::BTreeMap<String, usize> = Default::default();
        for d in &dirs {
            for argv in crate::engine::process::spawn_log::spawns_in(d) {
                *by_argv
                    .entry(argv.join(" ").chars().take(70).collect())
                    .or_default() += 1;
            }
        }
        for (argv, n) in by_argv {
            println!("{n:5} {argv}");
        }
    }
    use serde_json::json;
    use std::fs;

    use crate::test_support::git_in;

    #[test]
    fn same_path_takes_strings_and_paths_and_sees_through_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        assert!(same_path(real.to_str().unwrap(), &real));
        assert!(!same_path(&real, dir.path()));
        // A removed directory cannot be canonicalised and compares literally.
        let gone = dir.path().join("gone");
        assert!(same_path(&gone, &gone));
        assert!(!same_path(&gone, &real));
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(same_path(&link, &real));
        }
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        fs::write(dir.path().join("shared.txt"), "seed").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "init"]);
        dir
    }

    /// A listing entry carrying exactly what an unlisted checkout is known
    /// to have: a path, its directory name, and nothing git would supply.
    fn bare_listing(path: &str, name: &str) -> WorktreeInfo {
        WorktreeInfo {
            path: path.into(),
            name: name.into(),
            head: String::new(),
            branch: None,
            is_bare: false,
            is_detached: false,
            is_main: false,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: None,
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        }
    }

    /// The snapshot row and the change-context row for an unlisted checkout
    /// come from one builder. Pinned to the bytes the two separate builders
    /// produced before they converged, so the convergence changed no output.
    #[test]
    fn listed_and_unlisted_worktree_rows_are_built_identically() {
        let path = "/repo/.gitpulse/worktrees/fix-1a2b3c4d";
        let pinned = r#"{"path":"/repo/.gitpulse/worktrees/fix-1a2b3c4d","name":"fix-1a2b3c4d","branch":null,"is_detached":false,"is_main":false,"is_bare":false,"dirty_files":null,"agent_kind":"gitpulse","session_slug":"fix-1a2b3c4d","operation_kind":"rebase","operation_ok":true,"head":null,"ahead":null,"behind":null,"commits_since_base":null}"#;
        let unlisted = unlisted_worktree(path, "rebase".into(), true);
        assert_eq!(serde_json::to_string(&unlisted).unwrap(), pinned);
        let listed = summarise_worktree(&bare_listing(path, "fix-1a2b3c4d"), "rebase".into(), true);
        assert_eq!(serde_json::to_string(&listed).unwrap(), pinned);
        // A path with no file name falls back to the path itself.
        // A collision party carries the same kind the row for that path does.
        assert_eq!(agent_labels(path).0, listed.agent_kind);
        assert_eq!(agent_labels("/repo"), (String::new(), String::new()));
        let root = unlisted_worktree("/", String::new(), false);
        assert_eq!(
            serde_json::to_string(&root).unwrap(),
            r#"{"path":"/","name":"/","branch":null,"is_detached":false,"is_main":false,"is_bare":false,"dirty_files":null,"agent_kind":"","session_slug":"","operation_kind":"","operation_ok":false,"head":null,"ahead":null,"behind":null,"commits_since_base":null}"#
        );
    }

    /// A running process registered as one Claude Code session in `cwd`.
    /// Killed when dropped, so a failing assertion leaves nothing behind.
    #[cfg(unix)]
    struct SimulatedSession(std::process::Child);

    #[cfg(unix)]
    impl Drop for SimulatedSession {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(unix)]
    fn simulate_session(registry: &Path, cwd: &Path) -> SimulatedSession {
        let child = std::process::Command::new("sleep")
            .arg("60")
            .spawn_locked()
            .expect("spawn a stand-in session process");
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        // The fields Claude Code writes, as observed in its registry.
        let entry = serde_json::json!({
            "pid": child.id(),
            "sessionId": format!("simulated-{}", child.id()),
            "cwd": cwd,
            "startedAt": now_ms,
            "kind": "interactive",
            "entrypoint": "cli",
            "status": "busy",
        });
        fs::write(
            registry.join(format!("{}.json", child.id())),
            entry.to_string(),
        )
        .unwrap();
        SimulatedSession(child)
    }

    /// Two live sessions in one worktree, the case `overlapping_files`
    /// cannot see: there is only one worktree, so nothing overlaps across
    /// worktrees, and both sessions are editing the same files.
    #[cfg(unix)]
    #[test]
    fn collision_risk_flags_a_file_dirty_while_two_sessions_share_one_worktree() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::write(main.path().join("shared.txt"), "edited").unwrap();
        let registry = tempfile::TempDir::new().unwrap();
        let _first = simulate_session(registry.path(), main.path());
        // The second session works from a subdirectory of the same checkout.
        fs::create_dir_all(main.path().join("src")).unwrap();
        let _second = simulate_session(registry.path(), &main.path().join("src"));
        let observation = live_sessions::observe_with(
            Some(registry.path()),
            &crate::workbench::process_birth::running_since,
        );
        let claude = observation.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.live.len(), 2, "both stand-ins are alive: {claude:?}");

        let risk = collision_risk_observed(repo, &observation);
        assert!(risk.ok, "{risk:?}");
        assert_eq!(risk.overlapping_files, 0, "one worktree overlaps nothing");
        assert_eq!(risk.shared_worktree_files, 1, "{risk:?}");
        let shared = &risk.shared_worktrees[0];
        assert!(same_path(&shared.path, repo), "{shared:?}");
        assert_eq!(shared.sessions.len(), 2, "{shared:?}");
        assert!(shared.scanned);
        assert_eq!(shared.files, ["shared.txt"]);
        // Codex cannot be observed, so the same-worktree half is never
        // reported as a clean, complete check.
        assert!(!risk.sessions_ok);
        assert!(
            risk.sessions_error.contains("codex"),
            "{}",
            risk.sessions_error
        );

        let snap = snapshot_observed(
            repo,
            SNAPSHOT_DEADLINE,
            MAX_SNAPSHOT_WORKTREES,
            &observation,
        );
        assert_eq!(snap.agents.live.sessions, 2, "{:?}", snap.agents.live);
        assert_eq!(snap.agents.live.worktrees.len(), 1);
        assert!(same_path(&snap.agents.live.worktrees[0].path, repo));
        assert_eq!(snap.collisions.shared_worktree_files, 1);
        // The layout count still sees no agent worktree, which is exactly why
        // it cannot stand for the number of running sessions.
        assert_eq!(snap.agents.sessions, 0);
    }

    /// M2. The snapshot is what `gitpulse_insights` returns and what the
    /// session brief reads. It used to build its collisions without the claim
    /// store, so a shared dirty file always read "owner unknown" even with a
    /// claim naming its holder.
    #[cfg(unix)]
    #[test]
    fn a_real_snapshot_carries_claims_and_the_session_brief_names_the_holder() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::write(main.path().join("shared.txt"), "edited").unwrap();
        let registry = tempfile::TempDir::new().unwrap();
        let _first = simulate_session(registry.path(), main.path());
        fs::create_dir_all(main.path().join("src")).unwrap();
        let _second = simulate_session(registry.path(), &main.path().join("src"));
        let observation = live_sessions::observe_with(
            Some(registry.path()),
            &crate::workbench::process_birth::running_since,
        );
        let before = snapshot_observed(
            repo,
            SNAPSHOT_DEADLINE,
            MAX_SNAPSHOT_WORKTREES,
            &observation,
        );
        let brief = crate::hooks::session_brief(&before, repo, "startup");
        assert!(brief.contains("owner unknown"), "{brief}");

        claims::record_observed(
            main.path(),
            "session-holder",
            "shared.txt",
            repo,
            claims::now_ms(),
        )
        .unwrap();
        let snap = snapshot_observed(
            repo,
            SNAPSHOT_DEADLINE,
            MAX_SNAPSHOT_WORKTREES,
            &observation,
        );
        assert_eq!(
            snap.collisions.file_claims.len(),
            1,
            "{:?}",
            snap.collisions
        );
        assert!(
            snap.collisions.claims_error.is_empty(),
            "{:?}",
            snap.collisions
        );
        let brief = crate::hooks::session_brief(&snap, repo, "startup");
        assert!(
            brief.contains("shared.txt holder: session session-holder"),
            "{brief}"
        );
        assert!(!brief.contains("owner unknown"), "{brief}");
    }

    /// M6. The repo-wide answer is bounded: past the cap the newest claims are
    /// kept, `claims_truncated` is set and `claims_total` says how many there
    /// were. A path query is already narrow and is not cut by the repo's total.
    #[test]
    fn the_repo_wide_claim_list_is_capped_and_says_so() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        let total = MAX_RETURNED_CLAIMS + 44;
        let now = claims::now_ms();
        for index in 0..total {
            claims::record_observed(
                main.path(),
                &format!("session-{}", index % 5),
                &format!("src/file_{index:04}.rs"),
                repo,
                now - (total - index) as u64,
            )
            .unwrap();
        }
        let risk = collision_risk_observed(repo, &Vec::new());
        assert!(risk.claims_truncated, "{} claims", risk.file_claims.len());
        assert_eq!(risk.claims_total as usize, total);
        assert_eq!(risk.file_claims.len(), MAX_RETURNED_CLAIMS);
        assert_eq!(
            risk.file_claims.last().map(|claim| claim.path.as_str()),
            Some(format!("src/file_{:04}.rs", total - 1).as_str()),
            "the newest rows are the ones kept"
        );
        let row = collision_row_for_path(repo, "src/file_0000.rs");
        assert!(
            !row.claims_truncated && row.file_claims.len() == 1,
            "{row:?}"
        );
    }

    /// M6. One session editing one file again and again is one claim.
    #[test]
    fn repeated_edits_of_one_file_are_one_claim_in_the_answer() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        let now = claims::now_ms();
        for offset in 0..30u64 {
            claims::record_observed(main.path(), "session-a", "a.rs", repo, now - 100 + offset)
                .unwrap();
        }
        let risk = collision_risk_observed(repo, &Vec::new());
        assert_eq!(risk.file_claims.len(), 1, "{:?}", risk.file_claims);
        assert!(!risk.claims_truncated);
    }

    /// Security and honesty of the read tools. `gitpulse_collision_risk` (with
    /// and without a path) and `gitpulse_insights` are advertised read-only, so a
    /// claim store with a torn line is reported as degraded and left exactly as
    /// it was: the repair belongs to the next claim write.
    #[test]
    fn the_read_tools_report_a_torn_claim_store_and_leave_its_bytes_alone() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        let common = crate::engine::git_cli::resolve_git_common_dir(main.path()).unwrap();
        let store = claims::store_path(&common);
        claims::record_observed(main.path(), "session-a", "a.rs", repo, claims::now_ms()).unwrap();
        let mut bytes = fs::read(&store).unwrap();
        bytes.extend_from_slice(b"{\"source\":\"observed\",\"sess\n{\"source\":\"obs");
        fs::write(&store, &bytes).unwrap();

        let risk = collision_risk_observed(repo, &Vec::new());
        let row = collision_row_for_path(repo, "a.rs");
        let snap = snapshot_observed(repo, SNAPSHOT_DEADLINE, MAX_SNAPSHOT_WORKTREES, &Vec::new());
        for (what, error) in [
            ("collision_risk", &risk.claims_error),
            ("collision_risk with a path", &row.claims_error),
            ("insights", &snap.collisions.claims_error),
        ] {
            assert!(
                error.contains("2 unreadable claim lines skipped"),
                "{what}: {error:?}"
            );
        }
        assert_eq!(risk.file_claims.len(), 1, "the good row is still served");
        assert_eq!(
            fs::read(&store).unwrap(),
            bytes,
            "a read tool changed the claim store"
        );
        // Only a write repairs it.
        claims::record_observed(main.path(), "session-b", "b.rs", repo, claims::now_ms()).unwrap();
        let after = collision_risk_observed(repo, &Vec::new());
        assert!(after.claims_error.is_empty(), "{:?}", after.claims_error);
        assert_eq!(after.file_claims.len(), 2);
    }

    /// `sessions_ok: false` always says why. Attribution that could not read
    /// the hook claims drops `ok`; before, the reason stayed on the live facet
    /// and the collision answer carried a bare `false`.
    #[test]
    fn sessions_error_carries_the_attribution_reason_that_made_sessions_ok_false() {
        let degraded = LiveSessionFacet {
            ok: false,
            sessions: 1,
            kinds: Vec::new(),
            worktrees: Vec::new(),
            attribution_error: "hook claims not read in full: 1 unreadable claim line skipped"
                .into(),
        };
        let reason = sessions_error(&degraded);
        assert!(
            reason.contains("attribution: hook claims not read in full"),
            "{reason}"
        );
        let list: Vec<WorktreeInfo> = Vec::new();
        let risk = collision_from_list(&list, &degraded, None);
        assert!(
            !risk.sessions_ok && !risk.sessions_error.is_empty(),
            "{risk:?}"
        );
        let clean = LiveSessionFacet {
            ok: true,
            attribution_error: String::new(),
            ..degraded
        };
        assert!(sessions_error(&clean).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn one_session_per_worktree_is_not_a_shared_worktree() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees/lane");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("lane"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);
        fs::write(main.path().join("shared.txt"), "edited").unwrap();
        let registry = tempfile::TempDir::new().unwrap();
        let _main_session = simulate_session(registry.path(), main.path());
        let _lane_session = simulate_session(registry.path(), &wt);
        let observation = live_sessions::observe_with(
            Some(registry.path()),
            &crate::workbench::process_birth::running_since,
        );

        let risk = collision_risk_observed(repo, &observation);
        assert!(risk.ok, "{risk:?}");
        assert!(risk.shared_worktrees.is_empty(), "{risk:?}");
        assert_eq!(risk.shared_worktree_files, 0);

        let snap = snapshot_observed(
            repo,
            SNAPSHOT_DEADLINE,
            MAX_SNAPSHOT_WORKTREES,
            &observation,
        );
        assert_eq!(snap.agents.live.sessions, 2);
        assert_eq!(
            snap.agents.live.worktrees.len(),
            2,
            "{:?}",
            snap.agents.live
        );
    }

    #[test]
    fn a_failed_listing_reports_every_session_kind_as_unknown() {
        let snap = snapshot_observed(
            "/no/such/gitpulse-insights-repo",
            SNAPSHOT_DEADLINE,
            MAX_SNAPSHOT_WORKTREES,
            &Vec::new(),
        );
        assert!(!snap.agents.live.ok);
        assert!(!snap.agents.live.kinds.is_empty());
        assert!(snap
            .agents
            .live
            .kinds
            .iter()
            .all(|k| !k.ok && !k.error.is_empty()));
        assert!(!snap.collisions.sessions_ok);
    }

    /// Walks a serialized payload and collects every object that says it
    /// failed (`ok: false`, or `recording: false`), keyed by its path.
    fn failed_facets<'a>(
        path: String,
        value: &'a serde_json::Value,
        out: &mut Vec<(String, &'a serde_json::Value)>,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("ok") == Some(&json!(false))
                    || map.get("recording") == Some(&json!(false))
                {
                    out.push((path.clone(), value));
                }
                for (key, child) in map {
                    failed_facets(format!("{path}.{key}"), child, out);
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    failed_facets(format!("{path}[{index}]"), child, out);
                }
            }
            _ => {}
        }
    }

    /// Under a spawn gate that sheds the read, every failed facet says it was a
    /// deferral, with when to ask again, and none calls it an invalid worktree.
    #[test]
    fn a_snapshot_under_a_forced_deferral_marks_every_failed_facet_deferred() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        let mut wire = crate::engine::process::with_forced_deferral(|| json!(snapshot(repo)));
        assert!(mark_deferrals(&mut wire), "{wire}");

        let mut failed = Vec::new();
        failed_facets("snapshot".to_string(), &wire, &mut failed);
        let named: Vec<&str> = failed.iter().map(|(path, _)| path.as_str()).collect();
        for facet in [
            "snapshot.worktrees",
            "snapshot.agents",
            "snapshot.changes",
            "snapshot.collisions",
            "snapshot.ledger",
        ] {
            assert!(named.contains(&facet), "{facet} did not fail: {named:?}");
        }
        for (path, facet) in &failed {
            assert_eq!(facet["deferred"], json!(true), "{path}: {facet}");
            assert_eq!(
                facet["retry_after_ms"],
                json!(deferral_retry_after_ms()),
                "{path}: {facet}"
            );
        }
        assert!(
            !wire.to_string().contains("invalid_worktree"),
            "a deferral was called invalid: {wire}"
        );
        assert_eq!(wire["ledger"]["error_code"], json!("deferred_worktree"));
    }

    /// A facet that ran keeps its exact shape, and a facet that failed for a
    /// real reason is never dressed up as a deferral, even beside one that was.
    #[test]
    fn deferral_marks_only_the_failures_that_were_deferrals() {
        let deferral = "git status deferred under load after 2.013s: the git spawn rate limit \
                        admitted nothing sooner";
        let mut payload = json!({
            "worktrees": { "ok": true, "error": "", "count": 3 },
            "changes": { "ok": false, "error": deferral },
            "collisions": { "ok": false, "error": "fatal: not a git repository",
                            "sessions_ok": false, "sessions_error": "" },
            "ledger": { "recording": false, "error": "[invalid_worktree] fatal: not a git repository",
                        "error_code": "invalid_worktree" }
        });
        let ran = payload["worktrees"].clone();
        assert!(mark_deferrals(&mut payload));
        assert_eq!(payload["worktrees"], ran, "a facet that ran is untouched");
        assert_eq!(payload["changes"]["deferred"], json!(true));
        assert_eq!(
            payload["changes"]["retry_after_ms"],
            json!(deferral_retry_after_ms())
        );
        for real in ["collisions", "ledger"] {
            assert!(
                payload[real].get("deferred").is_none(),
                "{real}: {}",
                payload[real]
            );
            assert!(payload[real].get("retry_after_ms").is_none(), "{real}");
        }
        assert_eq!(payload["ledger"]["error_code"], json!("invalid_worktree"));

        let mut clean = json!({ "worktrees": { "ok": true, "error": "" } });
        assert!(!mark_deferrals(&mut clean));
        assert_eq!(clean, json!({ "worktrees": { "ok": true, "error": "" } }));
    }

    /// The hint is the budget's own refill interval, not a magic number: 8
    /// tokens a second is one every 125 ms.
    #[test]
    fn the_retry_hint_is_one_refill_interval_of_the_spawn_budget() {
        let (_, per_sec) = crate::engine::process::production_spawn_rate();
        assert_eq!(
            deferral_retry_after_ms(),
            1000u64.div_ceil(u64::from(per_sec))
        );
        assert!(deferral_retry_after_ms() > 0);
    }

    #[test]
    fn snapshot_on_missing_repo_fails_facets_loudly() {
        let snap = snapshot("/no/such/gitpulse-insights-repo");
        assert!(!snap.worktrees.ok, "{snap:?}");
        assert!(!snap.worktrees.error.is_empty());
        assert!(!snap.changes.ok);
        assert!(!snap.collisions.ok);
        assert_eq!(snap.collisions.overlapping_files, 0);
        assert!(
            snap.collisions.items.is_empty(),
            "a collision scan that failed must not invent overlaps: {:?}",
            snap.collisions.items
        );
        // Zero overlapping files plus ok:false is "we did not look", not clean.
        assert!(!snap.worktrees.ok && snap.collisions.overlapping_files == 0);
    }

    #[test]
    fn collision_risk_reports_a_file_dirty_in_two_worktrees() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees/session-a");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("agent/session-a"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);

        fs::write(main.path().join("shared.txt"), "main-edit").unwrap();
        fs::write(wt.join("shared.txt"), "agent-edit").unwrap();

        let risk = collision_risk(repo);
        assert!(risk.ok, "{risk:?}");
        assert!(
            risk.items
                .iter()
                .any(|item| item.path == "shared.txt" && item.worktrees.len() >= 2),
            "expected shared.txt in two worktrees, got {risk:?}"
        );
        assert!(risk.worktrees_involved >= 2);
        let agent = risk
            .items
            .iter()
            .flat_map(|i| i.worktrees.iter())
            .find(|p| p.agent_kind == "claude");
        assert!(agent.is_some(), "agent worktree must be labelled: {risk:?}");
        // The repo-wide view classifies nothing: a verdict costs git diffs per
        // party, and it is the edited file's, which only a path-scoped read
        // knows. Asked about the file, the same overlap carries one (typically
        // file_level here: no DevMap store in the fixture).
        assert!(
            risk.items.iter().all(|item| item.entity.is_none()),
            "{risk:?}"
        );
        let scoped = collision_for_path(repo, "shared.txt", None);
        let first = scoped.items.first().expect("the row for shared.txt");
        assert_eq!(first.path, "shared.txt");
        let entity = first
            .entity
            .as_ref()
            .expect("the asked-about row is classified");
        assert_eq!(entity.path, first.path);
        assert!(
            matches!(
                entity.kind,
                EntityCollisionKind::FileLevel
                    | EntityCollisionKind::DisjointSymbols
                    | EntityCollisionKind::SharedSymbol
            ),
            "{entity:?}"
        );
    }

    /// S3-09, at the seam the app's memory reads through: full path lists (not
    /// path-limited reads) cut at the row cap, so the focus row has to be kept
    /// ahead of the alphabet or the fortieth file reads as "no collision".
    #[test]
    fn a_full_list_read_keeps_the_focus_row_past_the_row_cap() {
        let total = MAX_COLLISION_ITEMS + 8;
        let last = format!("f{:03}.txt", total - 1);
        let list = vec![
            bare_listing("/gp-test/a", "a"),
            bare_listing("/gp-test/b", "b"),
        ];
        let read = |_: &str, _: Option<&worktree::ScanDeadline>| -> PathsRead {
            Ok(((0..total).map(|n| format!("f{n:03}.txt")).collect(), false))
        };
        let live = live_in(&Vec::new(), &list);
        let focused = collision_from_list_reading(
            &list,
            &live,
            None,
            &read,
            CollisionScope {
                focus: Some(last.as_str()),
                involving: None,
            },
        );
        assert_eq!(focused.items.len(), MAX_COLLISION_ITEMS);
        assert_eq!(focused.overlapping_files, total as u32);
        assert!(focused.truncated);
        assert!(
            focused.items.iter().any(|item| item.path == last),
            "{focused:?}"
        );
        let unfocused =
            collision_from_list_reading(&list, &live, None, &read, CollisionScope::default());
        assert!(!unfocused.items.iter().any(|item| item.path == last));
    }

    /// `repo` and one linked worktree of it, both trusted, on a repository
    /// whose `shared.txt` is committed.
    fn repo_with_one_worktree(slug: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees").join(slug);
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some(&format!("agent/{slug}")),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);
        (main, wt)
    }

    /// S3-01. The editor's own worktree is clean, so the repo-wide overlap list
    /// (two dirty parties or none) is empty by construction while another
    /// worktree holds the file. The path-scoped read says who.
    #[test]
    fn a_file_one_other_worktree_holds_dirty_is_a_row_when_asked_about_that_file() {
        let (main, wt) = repo_with_one_worktree("holder");
        let repo = main.path().to_str().unwrap();
        fs::write(wt.join("shared.txt"), "theirs").unwrap();

        let wide = collision_risk(repo);
        assert!(wide.items.is_empty(), "no overlap: {wide:?}");

        let risk = collision_for_path(repo, "shared.txt", None);
        assert!(risk.ok, "{risk:?}");
        let row = risk.items.first().expect("a row for the held file");
        assert_eq!(row.path, "shared.txt");
        assert_eq!(row.worktrees.len(), 1, "{row:?}");
        assert!(same_path(&row.worktrees[0].path, &wt), "{row:?}");
        assert_eq!(risk.overlapping_files, 0, "one holder is not an overlap");
        assert!(row.entity.is_none(), "one holder has nothing to compare");

        let untouched = collision_for_path(repo, "not-held.txt", None);
        assert!(untouched.ok && untouched.items.is_empty(), "{untouched:?}");
    }

    /// S3-01/S3-08. A new file in a new directory, untracked in the holder and
    /// absent from the asker: the path is the file, not `new/`.
    #[test]
    fn an_untracked_file_in_a_new_directory_is_found_by_its_own_path() {
        let (main, wt) = repo_with_one_worktree("newdir");
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(wt.join("new/dir")).unwrap();
        fs::write(wt.join("new/dir/x.rs"), "fn x() {}").unwrap();

        let risk = collision_for_path(repo, "new/dir/x.rs", None);
        assert!(risk.ok, "{risk:?}");
        assert_eq!(risk.items.len(), 1, "{risk:?}");
        assert_eq!(risk.items[0].path, "new/dir/x.rs");
        assert!(same_path(&risk.items[0].worktrees[0].path, &wt));

        // Two worktrees each holding it: one row for the file, never `new/`.
        fs::create_dir_all(main.path().join("new/dir")).unwrap();
        fs::write(main.path().join("new/dir/x.rs"), "fn y() {}").unwrap();
        let wide = collision_risk(repo);
        let paths: Vec<&str> = wide.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, ["new/dir/x.rs"], "{wide:?}");
    }

    /// S3-08. A user's `status.showUntrackedFiles=no` must not hide a new file
    /// from the check.
    #[test]
    fn a_users_untracked_files_setting_does_not_hide_a_held_new_file() {
        let (main, wt) = repo_with_one_worktree("quiet");
        let repo = main.path().to_str().unwrap();
        git_in(main.path(), &["config", "status.showUntrackedFiles", "no"]);
        fs::write(wt.join("fresh.rs"), "fn f() {}").unwrap();
        let risk = collision_for_path(repo, "fresh.rs", None);
        assert_eq!(risk.items.len(), 1, "{risk:?}");
        let (paths, _) = changed_paths_within(wt.to_str().unwrap(), None).unwrap();
        assert_eq!(paths, ["fresh.rs"]);
    }

    /// S3-01. A worktree that was not read before the deadline, or could not be
    /// read at all, makes the answer partial: never an empty, clean-looking one.
    #[test]
    fn a_worktree_that_was_not_read_makes_the_path_answer_partial() {
        let (main, wt) = repo_with_one_worktree("late");
        let repo = main.path().to_str().unwrap();
        fs::write(wt.join("shared.txt"), "theirs").unwrap();

        let expired = worktree::ScanDeadline::after(Instant::now(), Duration::ZERO);
        let risk = collision_for_path(repo, "shared.txt", Some(&expired));
        assert!(!risk.ok, "{risk:?}");
        assert!(risk.truncated && risk.unscanned_worktrees > 0, "{risk:?}");
        assert!(risk.error.contains("ran out of time"), "{}", risk.error);
        assert!(risk.items.is_empty(), "nothing was read: {risk:?}");

        // One whose directory is gone has no files: it is named as missing,
        // not counted failed (see `a_missing_worktree_directory_is_reported_not_failed`).
        fs::remove_dir_all(&wt).unwrap();
        let gone = collision_for_path(repo, "shared.txt", None);
        assert!(gone.ok && gone.failed_worktrees == 0, "{gone:?}");
        assert_eq!(gone.missing_worktrees.len(), 1, "{gone:?}");
        assert!(!gone.truncated, "{gone:?}");
    }

    /// A registered worktree whose directory is gone has no files, so it
    /// cannot contend for any: it is reported by path, and the facet stays
    /// `ok` and untruncated when every worktree that exists was read.
    #[test]
    fn a_missing_worktree_directory_is_reported_not_failed() {
        let (main, wt) = repo_with_one_worktree("gone");
        let repo = main.path().to_str().unwrap();
        fs::remove_dir_all(&wt).unwrap();

        let list = worktree::list_worktrees(repo).expect("list");
        let risk = collision_from_list(&list, &live_in(&Vec::new(), &list), None);
        assert!(risk.ok, "{risk:?}");
        assert!(risk.error.is_empty(), "{}", risk.error);
        assert_eq!(risk.failed_worktrees, 0, "{risk:?}");
        assert_eq!(risk.unscanned_worktrees, 0, "{risk:?}");
        assert_eq!(risk.scanned_worktrees, 1, "{risk:?}");
        assert!(!risk.truncated, "{risk:?}");
        let wire = serde_json::to_value(&risk).unwrap();
        let missing: Vec<&str> = wire["missing_worktrees"]
            .as_array()
            .unwrap_or_else(|| panic!("no missing_worktrees on the wire: {wire}"))
            .iter()
            .filter_map(|p| p.as_str())
            .collect();
        assert_eq!(missing.len(), 1, "{wire}");
        assert!(missing[0].ends_with("gone"), "{wire}");

        // The same through the path-scoped read, whose listing has not read
        // any status yet.
        let focused = collision_for_path(repo, "shared.txt", None);
        assert!(focused.ok && !focused.truncated, "{focused:?}");
        assert_eq!(focused.failed_worktrees, 0, "{focused:?}");
    }

    /// Only a path that does not exist is missing: one where a file stands in
    /// for the checkout cannot be read, so it fails the facet rather than being
    /// set aside as gone.
    #[test]
    fn a_worktree_path_that_is_not_a_directory_is_failed_not_missing() {
        let (main, wt) = repo_with_one_worktree("filed");
        let repo = main.path().to_str().unwrap();
        fs::remove_dir_all(&wt).unwrap();
        fs::write(&wt, "not a checkout\n").unwrap();

        let list = worktree::list_worktrees(repo).expect("list");
        let risk = collision_from_list(&list, &live_in(&Vec::new(), &list), None);
        assert!(!risk.ok, "{risk:?}");
        assert_eq!(risk.failed_worktrees, 1, "{risk:?}");
        assert!(risk.missing_worktrees.is_empty(), "{risk:?}");
        assert!(risk.truncated, "{risk:?}");
        let focused = collision_for_path(repo, "shared.txt", None);
        assert!(
            !focused.ok && focused.missing_worktrees.is_empty(),
            "{focused:?}"
        );
    }

    /// A locked worktree with no directory may be on a volume that is not
    /// mounted (`git worktree lock` is how git keeps one from being pruned), so
    /// it is a read that could not be made, not a checkout that is gone.
    #[test]
    fn a_missing_locked_worktree_is_failed_not_missing() {
        let (main, wt) = repo_with_one_worktree("offline");
        let repo = main.path().to_str().unwrap();
        let out = std::process::Command::new("git")
            .args(["-C", repo, "worktree", "lock", wt.to_str().unwrap()])
            .output_locked()
            .expect("git runs");
        assert!(out.status.success(), "{out:?}");
        fs::remove_dir_all(&wt).unwrap();

        let list = worktree::list_worktrees(repo).expect("list");
        let risk = collision_from_list(&list, &live_in(&Vec::new(), &list), None);
        assert!(!risk.ok, "{risk:?}");
        assert_eq!(risk.failed_worktrees, 1, "{risk:?}");
        assert!(risk.missing_worktrees.is_empty(), "{risk:?}");
        assert!(risk.error.contains("locked"), "{}", risk.error);
        let focused = collision_for_path(repo, "shared.txt", None);
        assert!(
            !focused.ok && focused.missing_worktrees.is_empty(),
            "{focused:?}"
        );
    }

    /// The other side of the rule above: a worktree that exists and cannot be
    /// read still fails the facet, with its reason.
    #[test]
    fn an_unreadable_existing_worktree_still_fails_the_facet() {
        let (main, wt) = repo_with_one_worktree("broken");
        let repo = main.path().to_str().unwrap();
        fs::write(wt.join(".git"), "gitdir: /nonexistent/worktree\n").unwrap();

        let list = worktree::list_worktrees(repo).expect("list");
        let risk = collision_from_list(&list, &live_in(&Vec::new(), &list), None);
        assert!(!risk.ok, "{risk:?}");
        assert_eq!(risk.failed_worktrees, 1, "{risk:?}");
        assert!(!risk.error.is_empty(), "{risk:?}");
        assert!(risk.truncated, "{risk:?}");
        let wire = serde_json::to_value(&risk).unwrap();
        assert!(
            wire.get("missing_worktrees")
                .and_then(|v| v.as_array())
                .is_none_or(Vec::is_empty),
            "an existing worktree is not missing: {wire}"
        );
    }

    /// S3-09. Files past the row cap (`MAX_COLLISION_ITEMS + 8` dirty in both
    /// worktrees): the wide scan cuts at `MAX_COLLISION_ITEMS`, and the last
    /// file must still be found when it is the one being edited.
    #[test]
    fn the_file_being_edited_is_found_past_the_row_cap() {
        let total = MAX_COLLISION_ITEMS + 8;
        let last = format!("f{:03}.txt", total - 1);
        let (main, wt) = repo_with_one_worktree("forty");
        let repo = main.path().to_str().unwrap();
        for n in 0..total {
            fs::write(main.path().join(format!("f{n:03}.txt")), "m").unwrap();
            fs::write(wt.join(format!("f{n:03}.txt")), "w").unwrap();
        }
        let wide = collision_risk(repo);
        assert_eq!(wide.items.len(), MAX_COLLISION_ITEMS, "{wide:?}");
        assert!(
            wide.truncated && wide.overlapping_files == total as u32,
            "{wide:?}"
        );
        assert!(!wide.items.iter().any(|i| i.path == last));

        let risk = collision_for_path(repo, &last, None);
        assert!(risk.ok, "{risk:?}");
        assert_eq!(risk.items.len(), 1, "{risk:?}");
        assert_eq!(risk.items[0].path, last);
        assert_eq!(risk.items[0].worktrees.len(), 2);
    }

    /// The same cap, in a worktree's context: its own rows are chosen before
    /// the cut, so overlaps elsewhere filling the cap cannot hide its one.
    #[test]
    fn a_worktrees_context_keeps_its_own_collision_when_others_fill_the_cap() {
        let (main, wt) = repo_with_one_worktree("busy");
        let repo = main.path().to_str().unwrap();
        let third = main.path().join(".claude/worktrees/third");
        worktree::add_worktree(
            repo,
            third.to_str().unwrap(),
            Some("agent/third"),
            Some("main"),
            false,
        )
        .expect("add third");
        crate::test_support::trust_repo(&third);
        for n in 0..(MAX_COLLISION_ITEMS + 8) {
            fs::write(wt.join(format!("aa{n:03}.txt")), "w").unwrap();
            fs::write(third.join(format!("aa{n:03}.txt")), "t").unwrap();
        }
        fs::write(main.path().join("zz.txt"), "m").unwrap();
        fs::write(wt.join("zz.txt"), "w").unwrap();

        let context = change_context(repo, None);
        let paths: Vec<&str> = context
            .collisions
            .items
            .iter()
            .map(|i| i.path.as_str())
            .collect();
        assert_eq!(paths, ["zz.txt"], "{:?}", context.collisions);
    }

    #[test]
    fn dirty_elsewhere_lists_the_other_worktrees_files_and_says_what_it_cannot_establish() {
        let (main, wt) = repo_with_one_worktree("elsewhere");
        let repo = main.path().to_str().unwrap();
        fs::write(wt.join("theirs.txt"), "t").unwrap();
        fs::write(main.path().join("mine.txt"), "m").unwrap();
        let view = dirty_elsewhere(repo);
        assert!(view.ok, "{view:?}");
        assert_eq!(view.worktrees.len(), 1, "{view:?}");
        assert!(same_path(&view.worktrees[0].path, &wt));
        assert_eq!(view.worktrees[0].files, ["theirs.txt"]);
        assert!(view.establishes.contains("cannot know which file"));
        // A directory that is gone has no files: named, and `ok` stays true.
        // A worktree that exists and cannot be read is the failure.
        let link = fs::read(wt.join(".git")).unwrap();
        fs::write(wt.join(".git"), "gitdir: /nonexistent/worktree\n").unwrap();
        let broken = dirty_elsewhere(repo);
        assert!(!broken.ok && !broken.worktrees[0].scanned, "{broken:?}");
        fs::write(wt.join(".git"), link).unwrap();
        fs::remove_dir_all(&wt).unwrap();
        let gone = dirty_elsewhere(repo);
        assert!(gone.ok && gone.worktrees.is_empty(), "{gone:?}");
        assert_eq!(gone.missing_worktrees.len(), 1, "{gone:?}");
    }

    /// CARD 1's path query carries the claim sidecar for that path. A declared
    /// claim is not a dirty-file collision, and a store that cannot be read
    /// sets `claims_error` without turning the porcelain scan into a failure.
    #[test]
    fn a_path_query_names_a_declared_claim_and_a_failed_store_stays_off_ok() {
        let main = init_repo();
        let repo = main.path();
        let other = tempfile::tempdir().unwrap();
        let common = crate::engine::git_cli::resolve_git_common_dir(repo).unwrap();
        claims::declare(
            &common,
            "run-x",
            other.path().to_str().unwrap(),
            &["a.rs".to_string()],
            claims::now_ms(),
        )
        .unwrap();
        let row = collision_row_for_path(repo.to_str().unwrap(), "a.rs");
        assert!(row.ok, "{row:?}");
        assert!(
            row.items.is_empty(),
            "a claim is not a dirty overlap: {row:?}"
        );
        assert!(row.shared_worktrees.is_empty(), "{row:?}");
        assert!(row.claims_error.is_empty(), "{row:?}");
        assert_eq!(row.file_claims.len(), 1, "{row:?}");
        assert_eq!(row.file_claims[0].path, "a.rs");
        assert_eq!(row.file_claims[0].run_id.as_deref(), Some("run-x"));
        assert_eq!(row.file_claims[0].source, claims::ClaimSource::Declared);
        let elsewhere = collision_row_for_path(repo.to_str().unwrap(), "other.rs");
        assert!(elsewhere.file_claims.is_empty(), "{elsewhere:?}");

        let mut many = Vec::new();
        for index in 0..33 {
            many.push(format!("f{index}.rs"));
        }
        claims::declare(
            &common,
            "run-x",
            other.path().to_str().unwrap(),
            &many,
            claims::now_ms(),
        )
        .unwrap();
        let wide = collision_risk(repo.to_str().unwrap());
        assert!(wide.ok, "{wide:?}");
        assert!(
            wide.claims_error.is_empty(),
            "every live claim is returned, up to the store cap: {wide:?}"
        );
        assert_eq!(wide.file_claims.len(), 34, "{wide:?}");
        assert!(
            wide.file_claims.iter().any(|claim| claim.path == "a.rs"),
            "{wide:?}"
        );

        let blocked = init_repo();
        fs::write(blocked.path().join(".git").join("gitpulse"), b"x").unwrap();
        let failed = collision_row_for_path(blocked.path().to_str().unwrap(), "a.rs");
        assert!(failed.ok, "the porcelain scan still ran: {failed:?}");
        assert!(failed.file_claims.is_empty(), "{failed:?}");
        assert!(!failed.claims_error.is_empty(), "{failed:?}");
    }

    #[test]
    fn porcelain_collision_scan_does_not_embed_entity_verdicts() {
        // `collision_from_list` is the porcelain path scan. Enrichment is a
        // separate pass — putting git-diff or index opens inside the scan
        // would fight its bound.
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees/session-b");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("agent/session-b"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);
        fs::write(main.path().join("shared.txt"), "main-edit").unwrap();
        fs::write(wt.join("shared.txt"), "agent-edit").unwrap();

        let list = worktree::list_worktrees(repo).expect("list");
        let scanned = collision_from_list(&list, &live_in(&Vec::new(), &list), None);
        assert!(
            scanned.items.iter().all(|item| item.entity.is_none()),
            "porcelain scan must leave entity unset: {scanned:?}"
        );
    }

    #[test]
    fn snapshot_counts_an_agent_session() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".cursor/worktrees")).unwrap();
        let wt = main.path().join(".cursor/worktrees/fix-auth");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("cursor/fix-auth"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);

        let snap = snapshot(repo);
        assert!(snap.worktrees.ok, "{snap:?}");
        assert_eq!(snap.worktrees.count, 2);
        assert_eq!(snap.agents.sessions, 1);
        assert_eq!(snap.agents.kinds[0].kind, "cursor");
        assert_eq!(snap.branch.as_deref(), Some("main"));
        assert!(snap.changes.ok);
        assert!(snap.collisions.ok);
    }

    #[test]
    fn active_changes_on_missing_repo_is_a_failed_facet() {
        let changes = active_changes("/no/such/repo", None, None);
        assert!(!changes.ok);
        assert!(!changes.error.is_empty());
        assert!(changes.files.is_empty());
        assert_eq!(changes.total, 0);
    }

    /// 250 untracked files, a cap of 200 on rows: the totals cover all 250.
    /// They were rolled from the first 200 and read as exact.
    #[test]
    fn change_totals_cover_every_file_not_the_capped_list() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        for i in 0..250 {
            fs::write(main.path().join(format!("f{i}.txt")), "x\n").unwrap();
        }
        let snap = snapshot(repo);
        assert!(snap.changes.ok, "{:?}", snap.changes);
        assert_eq!(snap.changes.files, 250);
        assert_eq!(snap.changes.untracked, 250, "{:?}", snap.changes);
        assert!(!snap.changes.truncated, "{:?}", snap.changes);

        let listed = active_changes(repo, None, Some(10));
        assert_eq!(listed.files.len(), 10);
        assert_eq!(listed.total, 250);
        assert!(listed.truncated, "the row list is capped");
        assert_eq!(
            listed.untracked, 250,
            "totals are not the capped rows: {listed:?}"
        );
    }

    /// Commits an empty change stamped at an exact instant.
    ///
    /// `git_in` cannot carry environment, and a commit-rhythm test that lets
    /// git pick "now" for every commit can only ever assert on one bucket.
    fn commit_at(dir: &Path, message: &str, epoch: i64, email: &str) {
        let stamp = format!("@{epoch} +0000");
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=GitPulse",
                "-c",
                &format!("user.email={email}"),
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                message,
            ])
            .env("GIT_AUTHOR_DATE", &stamp)
            .env("GIT_COMMITTER_DATE", &stamp)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_EMAIL", email)
            .current_dir(dir)
            .output_locked()
            .expect("spawn git commit");
        assert!(
            output.status.success(),
            "commit {message} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn commit_stats_bucket_by_age_and_count_distinct_authors() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        // Two commits today from one author, one three days back from another.
        commit_at(dir.path(), "a", anchor - 100, "one@example.com");
        commit_at(dir.path(), "b", anchor - 200, "one@example.com");
        commit_at(
            dir.path(),
            "c",
            anchor - 3 * 86_400 - 100,
            "two@example.com",
        );

        let stats =
            fleet_commit_stats(dir.path(), anchor, FLEET_COMMIT_WINDOW_DAYS).expect("probe runs");
        assert_eq!(stats.window_days, FLEET_COMMIT_WINDOW_DAYS);
        assert_eq!(stats.anchor_epoch, anchor);
        assert_eq!(stats.daily.len(), FLEET_COMMIT_WINDOW_DAYS as usize);
        assert_eq!(stats.commits, 3);
        assert_eq!(stats.authors, 2, "two distinct emails");
        assert_eq!(stats.active_days, 2, "two buckets carry commits");
        // Newest bucket last: two today, one three buckets back.
        let last = stats.daily.len() - 1;
        assert_eq!(stats.daily[last], 2);
        assert_eq!(stats.daily[last - 3], 1);
        assert_eq!(stats.commits_7d, 3, "all three are inside the last week");
        assert_eq!(stats.commits_prior_7d, 0);
        assert!(!stats.truncated);
    }

    #[test]
    fn commit_stats_report_the_count_and_the_series_as_one_population() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        for day in [0i64, 1, 8, 30, 89] {
            commit_at(
                dir.path(),
                &format!("day-{day}"),
                anchor - day * 86_400 - 60,
                "one@example.com",
            );
        }
        // A commit older than the window must not be smeared into the oldest
        // bucket: it is outside what this report describes.
        commit_at(
            dir.path(),
            "ancient",
            anchor - 200 * 86_400,
            "old@example.com",
        );

        let stats =
            fleet_commit_stats(dir.path(), anchor, FLEET_COMMIT_WINDOW_DAYS).expect("probe runs");
        let summed: u32 = stats.daily.iter().sum();
        assert_eq!(
            stats.commits, summed,
            "the headline count and the series must describe the same commits"
        );
        assert_eq!(stats.commits, 5, "the out-of-window commit is excluded");
        assert_eq!(stats.commits_7d, 2, "day 0 and day 1");
        assert_eq!(stats.commits_prior_7d, 1, "day 8");
        assert!(
            !stats.daily.iter().any(|c| *c > 1),
            "no bucket collected more than the one commit stamped into it"
        );
    }

    /// Below git 2.37 the walk must not carry `--since-as-filter`, which that
    /// git rejects; at or above it the flag is the date bound.
    #[test]
    fn the_commit_walk_drops_since_as_filter_below_the_git_that_has_it() {
        let with = fleet_log_args(true, 1_700_000_000);
        assert!(
            with.contains(&"--since-as-filter=1700000000".to_string()),
            "{with:?}"
        );
        let without = fleet_log_args(false, 1_700_000_000);
        assert!(
            !without.iter().any(|arg| arg.contains("since")),
            "{without:?}"
        );
        let limit = (MAX_FLEET_COMMITS + 1).to_string();
        for args in [&with, &without] {
            assert!(args.windows(2).any(|w| w[0] == "-n" && w[1] == limit));
            assert_eq!(args.last().map(String::as_str), Some("--"));
        }
    }

    /// Both walks, run against real git, describe the same window; only the
    /// older git's `truncated` is allowed to differ (and does not on a small
    /// repository).
    #[test]
    fn the_count_bounded_commit_walk_matches_the_filtered_one_on_a_small_repository() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        for (i, days_ago) in [0i64, 1, 8].into_iter().enumerate() {
            commit_at(
                dir.path(),
                &format!("c{i}"),
                anchor - days_ago * 86_400,
                "one@example.com",
            );
        }
        commit_at(
            dir.path(),
            "ancient",
            anchor - 200 * 86_400,
            "old@example.com",
        );
        let walk = |filtered| {
            fleet_commit_stats_walking(dir.path(), anchor, FLEET_COMMIT_WINDOW_DAYS, filtered)
                .expect("probe runs")
        };
        let (filtered, counted) = (walk(true), walk(false));
        assert_eq!(counted.commits, 3, "the ancient commit is windowed out");
        assert_eq!(counted.daily, filtered.daily);
        assert_eq!(counted.authors, filtered.authors);
        assert_eq!(counted.last_commit_epoch, filtered.last_commit_epoch);
        assert!(!counted.truncated);
    }

    /// A sweep on the default window, which is what most of these assert on.
    fn fleet_snapshot_default(paths: &[String]) -> FleetSnapshot {
        fleet_snapshot(paths, None)
    }

    /// One `git log --format=%ct%x1f%ae` row.
    fn log_row(epoch: i64, email: &str) -> String {
        format!("{epoch}\u{1f}{email}\n")
    }

    #[test]
    fn a_corrupt_commit_stamp_cannot_overflow_the_bucket_arithmetic() {
        // Unreachable through git, which refuses to write a date near i64's
        // floor — which is exactly why it is tested here and not through a
        // repository. Before the saturating subtraction this panicked in debug
        // and wrapped into a real bucket in release.
        let anchor = 1_800_000_000i64;
        let text =
            log_row(anchor - 3600, "one@example.com") + &log_row(i64::MIN + 1, "two@example.com");
        let stats = bucket_commit_log(&text, anchor, FLEET_COMMIT_WINDOW_DAYS);
        assert_eq!(stats.commits, 1, "only the in-window commit is counted");
        assert_eq!(stats.authors, 1, "the corrupt row contributes no author");
    }

    #[test]
    fn a_commit_stamped_in_the_future_lands_in_the_newest_bucket() {
        // A skewed clock, which git will happily record. It belongs at the
        // recent end rather than off the array.
        let anchor = 1_800_000_000i64;
        let stats = bucket_commit_log(
            &log_row(anchor + 90_000, "one@example.com"),
            anchor,
            FLEET_COMMIT_WINDOW_DAYS,
        );
        assert_eq!(stats.commits, 1);
        assert_eq!(*stats.daily.last().unwrap(), 1);
        assert_eq!(stats.commits_7d, 1);
    }

    #[test]
    fn a_malformed_row_is_skipped_rather_than_counted() {
        let anchor = 1_800_000_000i64;
        let text = format!(
            "not-a-stamp\u{1f}one@example.com\nno-separator-at-all\n\n{}",
            log_row(anchor - 60, "one@example.com")
        );
        let stats = bucket_commit_log(&text, anchor, FLEET_COMMIT_WINDOW_DAYS);
        assert_eq!(stats.commits, 1);
        assert!(!stats.truncated);
    }

    #[test]
    fn a_row_with_no_author_email_still_counts_as_a_commit() {
        // The commit happened. Only the author is unknown, and inventing an
        // empty-string author would inflate the distinct-author count by one
        // for every repository with an unattributed commit.
        let anchor = 1_800_000_000i64;
        let text = log_row(anchor - 60, "") + &log_row(anchor - 120, "one@example.com");
        let stats = bucket_commit_log(&text, anchor, FLEET_COMMIT_WINDOW_DAYS);
        assert_eq!(stats.commits, 2);
        assert_eq!(stats.authors, 1);
    }

    #[test]
    fn hitting_the_commit_cap_marks_every_count_as_a_floor() {
        // The probe asks for one more than the cap precisely so this is
        // observable; a repository with exactly the cap is NOT truncated.
        let anchor = 1_800_000_000i64;
        let at_cap: String = (0..MAX_FLEET_COMMITS)
            .map(|i| log_row(anchor - (i as i64 % 80) * 86_400 - 60, "one@example.com"))
            .collect();
        assert!(!bucket_commit_log(&at_cap, anchor, FLEET_COMMIT_WINDOW_DAYS).truncated);

        let over_cap = at_cap + &log_row(anchor - 60, "one@example.com");
        let stats = bucket_commit_log(&over_cap, anchor, FLEET_COMMIT_WINDOW_DAYS);
        assert!(stats.truncated, "a walk that hit the cap reports a floor");
    }

    #[test]
    fn the_oldest_bucket_is_inclusive_and_the_one_past_it_is_not() {
        let anchor = 1_800_000_000i64;
        let window = FLEET_COMMIT_WINDOW_DAYS as i64;
        // Last second inside the window, and the first second outside it.
        let inside = anchor - (window * 86_400 - 1);
        let outside = anchor - window * 86_400;
        assert_eq!(
            bucket_commit_log(&log_row(inside, "a@b"), anchor, FLEET_COMMIT_WINDOW_DAYS).commits,
            1
        );
        assert_eq!(
            bucket_commit_log(&log_row(outside, "a@b"), anchor, FLEET_COMMIT_WINDOW_DAYS).commits,
            0
        );
    }

    #[test]
    fn commit_stats_survive_an_out_of_order_commit_date() {
        // The regression that chose the count-bounded walk. `git log --since`
        // prunes at the first commit older than the cutoff, so ONE inverted
        // committer date hides every in-window commit behind it — and reports
        // the short answer as a complete one. Verified against git 2.50: the
        // pruning form returned three of these four in-window commits.
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        commit_at(dir.path(), "d40", anchor - 40 * 86_400, "one@example.com");
        commit_at(
            dir.path(),
            "inverted",
            anchor - 200 * 86_400,
            "one@example.com",
        );
        commit_at(dir.path(), "d30", anchor - 30 * 86_400, "one@example.com");
        commit_at(dir.path(), "d3", anchor - 3 * 86_400, "one@example.com");
        commit_at(dir.path(), "today", anchor - 100, "one@example.com");

        let stats =
            fleet_commit_stats(dir.path(), anchor, FLEET_COMMIT_WINDOW_DAYS).expect("probe runs");
        assert_eq!(
            stats.commits, 4,
            "every in-window commit is counted, whatever order the dates arrive in"
        );
        assert_eq!(stats.active_days, 4);
    }

    /// More history than the cap, all of it older than the window except three
    /// commits: the window was fully covered, so nothing is a floor.
    #[test]
    fn a_long_history_older_than_the_window_is_not_truncated() {
        use std::io::Write;
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        let old_total = MAX_FLEET_COMMITS + 50;
        let mut stream = String::new();
        for i in 0..old_total + 3 {
            let stamp = if i < old_total {
                anchor - 400 * 86_400 + i as i64
            } else {
                anchor - 100 * (1 + (i - old_total) as i64)
            };
            stream.push_str(&format!(
                "commit refs/heads/main\nmark :{}\ncommitter A <a@example.com> {stamp} +0000\ndata 2\nc\n",
                i + 1
            ));
            if i > 0 {
                stream.push_str(&format!("from :{i}\n"));
            }
            stream.push('\n');
        }
        let file = dir.path().join("stream");
        fs::File::create(&file)
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
        let status = std::process::Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(dir.path())
            .stdin(fs::File::open(&file).unwrap())
            .status_locked()
            .expect("spawn git fast-import");
        assert!(status.success());

        let stats =
            fleet_commit_stats(dir.path(), anchor, FLEET_COMMIT_WINDOW_DAYS).expect("probe runs");
        assert_eq!(stats.commits, 3);
        assert!(
            !stats.truncated,
            "the window held 3 commits; history past the window must not spend the cap"
        );
    }

    #[test]
    fn commit_stats_on_an_empty_repository_are_measured_not_failed() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let stats = fleet_commit_stats(dir.path(), 1_800_000_000, FLEET_COMMIT_WINDOW_DAYS)
            .expect("no HEAD is an answer");
        assert_eq!(stats.commits, 0);
        assert_eq!(stats.last_commit_epoch, 0);
        assert_eq!(stats.daily.len(), FLEET_COMMIT_WINDOW_DAYS as usize);
        assert!(!stats.truncated);
    }

    #[test]
    fn a_quiet_repository_still_reports_its_last_commit() {
        // The window probe subsumes `git log -1` only when the window has a
        // commit. A repository last touched a year ago must not come back
        // looking like one whose last commit could not be read.
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        let long_ago = anchor - 400 * 86_400;
        commit_at(dir.path(), "old", long_ago, "one@example.com");

        let facet = fleet_facet(
            dir.path().to_str().unwrap(),
            anchor,
            FLEET_COMMIT_WINDOW_DAYS,
            &Vec::new(),
        );
        assert!(facet.commits_ok, "{facet:?}");
        let stats = facet.commits.as_ref().expect("ok implies Some");
        assert_eq!(stats.commits, 0, "nothing landed inside the window");
        assert!(facet.last_commit_ok, "the fallback probe still ran");
        assert_eq!(facet.last_commit_epoch, long_ago);
    }

    #[test]
    fn inprocess_fleet_commit_stats_match_git_log_and_invalidate_on_head_change() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let anchor = 1_800_000_000i64;
        let window = FLEET_COMMIT_WINDOW_DAYS;
        // Out-of-order dates, exact window boundary (inside vs outside), and multiple authors.
        commit_at(
            dir.path(),
            "outside",
            anchor - i64::from(window) * 86_400,
            "old@example.com",
        );
        commit_at(
            dir.path(),
            "inside-edge",
            anchor - (i64::from(window) * 86_400 - 1),
            "edge@example.com",
        );
        commit_at(
            dir.path(),
            "inverted",
            anchor - 200 * 86_400,
            "old@example.com",
        );
        commit_at(
            dir.path(),
            "recent-a",
            anchor - 2 * 86_400 - 10,
            "alice@example.com",
        );
        commit_at(dir.path(), "today", anchor - 60, "bob@example.com");

        let since_as_filter =
            crate::engine::git_cli::git_supports(crate::engine::git_cli::SINCE_AS_FILTER);
        let expected =
            fleet_commit_stats_walking(dir.path(), anchor, window, since_as_filter).expect("git");
        let actual = fleet_commit_stats(dir.path(), anchor, window).expect("inprocess");
        assert_eq!(actual.commits, expected.commits);
        assert_eq!(actual.authors, expected.authors);
        assert_eq!(actual.active_days, expected.active_days);
        assert_eq!(actual.commits_7d, expected.commits_7d);
        assert_eq!(actual.commits_prior_7d, expected.commits_prior_7d);
        assert_eq!(actual.last_commit_epoch, expected.last_commit_epoch);
        assert_eq!(actual.daily, expected.daily);
        assert_eq!(actual.truncated, expected.truncated);

        // Re-bucketing the cached sample with a narrower window hits the HEAD-OID cache.
        let hits_before = fleet_commit_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hits;
        let narrow = fleet_commit_stats(dir.path(), anchor, 7).expect("cached re-bucket");
        let hits_after = fleet_commit_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hits;
        assert!(
            hits_after > hits_before,
            "second probe on unchanged HEAD should hit the fleet commit cache"
        );
        assert_eq!(narrow.commits, 2);
        assert_eq!(narrow.daily.len(), 7);

        // Advancing HEAD invalidates the cached sample and picks up the new commit.
        commit_at(dir.path(), "after-head", anchor - 5, "carol@example.com");
        let refreshed = fleet_commit_stats(dir.path(), anchor, window).expect("after head move");
        assert_eq!(refreshed.commits, expected.commits + 1);
        assert_eq!(refreshed.authors, expected.authors + 1);
        assert_eq!(refreshed.last_commit_epoch, anchor - 5);
        assert_eq!(last_commit_epoch(dir.path()).unwrap(), anchor - 5);
    }

    #[test]
    fn last_commit_epoch_handles_unborn_and_quiet_repos_in_process() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        assert_eq!(last_commit_epoch(dir.path()).unwrap(), 0);

        let anchor = 1_800_000_000i64;
        let old = anchor - 500 * 86_400;
        commit_at(dir.path(), "old", old, "quiet@example.com");
        assert_eq!(last_commit_epoch(dir.path()).unwrap(), old);
    }

    #[test]
    fn an_unreadable_repository_reports_commits_as_unknown_never_as_quiet() {
        let facet = unreadable_facet("/no/such/gitpulse-fleet-repo", "gone".to_string());
        assert!(!facet.commits_ok);
        assert!(
            facet.commits.is_none(),
            "a probe that could not run must not arrive as a measured silence"
        );
    }

    #[test]
    fn fleet_snapshot_anchors_every_repository_at_one_instant() {
        // The fleet-wide activity chart sums the per-repository series bucket
        // for bucket. Two anchors a second apart would make bucket 40 of one
        // row cover a different span than bucket 40 of the next.
        let a = init_repo();
        let b = init_repo();
        let snap = fleet_snapshot_default(&[
            a.path().to_str().unwrap().to_string(),
            b.path().to_str().unwrap().to_string(),
        ]);
        assert_eq!(snap.repos.len(), 2);
        for facet in &snap.repos {
            let stats = facet
                .commits
                .as_ref()
                .expect("both repositories are readable");
            assert_eq!(
                stats.anchor_epoch, snap.anchor_epoch,
                "every facet shares the sweep's anchor"
            );
            assert_eq!(stats.window_days, FLEET_COMMIT_WINDOW_DAYS);
        }
    }

    #[test]
    fn a_requested_window_is_clamped_rather_than_refused() {
        // The window is a display preference. Failing a whole fleet sweep
        // because a stale client asked for ten thousand days would be a worse
        // answer than 180 — and the window actually used is reported back, so
        // the clamp is visible rather than silently substituted.
        assert_eq!(clamp_commit_window(None), FLEET_COMMIT_WINDOW_DAYS);
        assert_eq!(clamp_commit_window(Some(30)), 30);
        assert_eq!(
            clamp_commit_window(Some(0)),
            1,
            "zero buckets is not a window"
        );
        assert_eq!(
            clamp_commit_window(Some(10_000)),
            MAX_FLEET_COMMIT_WINDOW_DAYS
        );
    }

    #[test]
    fn a_shorter_window_reports_its_own_span_and_buckets_to_it() {
        let anchor = 1_800_000_000i64;
        let text = log_row(anchor - 60, "a@b") + &log_row(anchor - 40 * 86_400, "a@b");
        let stats = bucket_commit_log(&text, anchor, 30);
        assert_eq!(stats.window_days, 30);
        assert_eq!(stats.daily.len(), 30);
        assert_eq!(
            stats.commits, 1,
            "the 40-day-old commit is outside a 30-day window"
        );
    }

    #[test]
    fn every_facet_in_one_sweep_shares_the_requested_window() {
        // Rows on two different windows cannot be summed bucket for bucket,
        // which is exactly what the fleet activity chart does with them.
        let a = init_repo();
        let b = init_repo();
        let snap = fleet_snapshot(
            &[
                a.path().to_str().unwrap().to_string(),
                b.path().to_str().unwrap().to_string(),
            ],
            Some(30),
        );
        for facet in &snap.repos {
            let stats = facet
                .commits
                .as_ref()
                .expect("both repositories are readable");
            assert_eq!(stats.window_days, 30);
            assert_eq!(stats.daily.len(), 30);
        }
    }

    #[test]
    fn fleet_snapshot_isolates_one_bad_repository_from_the_rest() {
        let good = init_repo();
        let snap = fleet_snapshot_default(&[
            good.path().to_str().unwrap().to_string(),
            "/no/such/gitpulse-fleet-repo".to_string(),
        ]);
        assert_eq!(snap.requested, 2);
        assert_eq!(snap.repos.len(), 2);
        assert!(snap.repos[0].ok, "{:?}", snap.repos[0]);
        assert!(!snap.repos[1].ok);
        assert!(!snap.repos[1].error.is_empty());
        // One unreadable checkout must not cost the other repository its row.
        assert_eq!(snap.scanned, 1);
    }

    #[test]
    fn fleet_snapshot_reads_worktrees_agents_and_last_commit() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees/session-a");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("agent/session-a"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);

        let snap = fleet_snapshot_default(&[repo.to_string()]);
        let facet = &snap.repos[0];
        assert!(facet.worktrees_ok);
        assert_eq!(facet.worktrees, 2);
        assert_eq!(facet.agents.sessions, 1);
        assert_eq!(facet.agents.kinds[0].kind, "claude");
        assert!(facet.last_commit_ok);
        assert!(facet.last_commit_epoch > 0);
    }

    #[test]
    fn fleet_snapshot_collapses_a_repeated_path_to_one_facet() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap().to_string();
        // Two tabs can name the same repository; scanning it twice makes the
        // runs contend for the same .git lock for no gain.
        let snap = fleet_snapshot_default(&[repo.clone(), repo.clone(), String::new()]);
        assert_eq!(snap.requested, 3);
        assert_eq!(snap.repos.len(), 1);
    }

    #[test]
    fn fleet_snapshot_reports_no_commits_as_read_rather_than_failed() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let snap = fleet_snapshot_default(&[dir.path().to_str().unwrap().to_string()]);
        let facet = &snap.repos[0];
        assert!(facet.ok);
        // An empty repository has a readable answer — no commits — which is
        // not the same fact as a probe that could not run.
        assert!(facet.last_commit_ok);
        assert_eq!(facet.last_commit_epoch, 0);
    }

    #[test]
    fn fleet_snapshot_leaves_metrics_none_until_something_is_recorded() {
        let main = init_repo();
        let snap = fleet_snapshot_default(&[main.path().to_str().unwrap().to_string()]);
        let facet = &snap.repos[0];
        // The ledger read ran and found nothing. `metrics_ok` is what
        // separates that from a ledger we could not open at all.
        assert!(facet.metrics_ok, "{:?}", facet.metrics_error);
        assert!(facet.metrics.is_none());
    }

    #[test]
    fn fleet_snapshot_truncation_means_short_sweep_not_broken_repository() {
        let snap = fleet_snapshot_default(&["/no/such/gitpulse-fleet-repo".to_string()]);
        assert!(!snap.repos[0].ok);
        // A visited-and-failed repository is reported in its facet. Setting
        // `truncated` for it would leave a caller unable to tell a sweep that
        // stopped early from a checkout that is simply gone.
        assert!(!snap.truncated);
    }

    #[test]
    fn fleet_snapshot_over_the_cap_is_reported_as_truncated() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        let paths: Vec<String> = (0..MAX_FLEET_REPOS + 3)
            .map(|i| format!("{repo}/../nope-{i}"))
            .collect();
        let snap = fleet_snapshot_default(&paths);
        assert!(snap.truncated);
        assert_eq!(snap.repos.len(), MAX_FLEET_REPOS);
    }

    /// Makes an existing worktree unreadable (its `.git` link points nowhere),
    /// as opposed to deleting its directory, which leaves nothing to read.
    fn break_worktree_link(wt: &std::path::Path) {
        fs::write(wt.join(".git"), "gitdir: /nonexistent/worktree\n").unwrap();
    }

    /// Three worktrees, one of them unreadable: the fixture behind every
    /// "failed is not empty" assertion below. Returns the main checkout, the
    /// path of the worktree that will be broken, and the repository path.
    fn repo_with_a_worktree_to_break() -> (tempfile::TempDir, std::path::PathBuf) {
        let main = init_repo();
        let repo = main.path().to_str().unwrap().to_string();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        for name in ["a", "b"] {
            let wt = main.path().join(".claude/worktrees").join(name);
            worktree::add_worktree(
                &repo,
                wt.to_str().unwrap(),
                Some(&format!("agent/{name}")),
                Some("main"),
                false,
            )
            .expect("add worktree");
            crate::test_support::trust_repo(&wt);
        }
        // Two worktrees dirty the same file, so there is a real finding for a
        // partial scan to keep hold of.
        fs::write(main.path().join("shared.txt"), "main-edit").unwrap();
        fs::write(
            main.path().join(".claude/worktrees/a/shared.txt"),
            "agent-edit",
        )
        .unwrap();
        let doomed = main.path().join(".claude/worktrees/b");
        (main, doomed)
    }

    #[test]
    fn collision_risk_counts_a_worktree_it_could_not_scan_instead_of_reporting_ok() {
        let (main, doomed) = repo_with_a_worktree_to_break();
        let repo = main.path().to_str().unwrap();

        let whole = collision_risk(repo);
        assert!(whole.ok, "{whole:?}");
        assert_eq!(whole.scanned_worktrees, 3);
        assert_eq!(whole.failed_worktrees, 0);
        assert!(!whole.truncated);

        // git still lists the worktree; it just cannot be read any more.
        break_worktree_link(&doomed);
        let partial = collision_risk(repo);

        // The two payloads must not be readable as the same answer.
        assert!(!partial.ok, "a failed scan must not report ok: {partial:?}");
        assert_eq!(partial.failed_worktrees, 1, "{partial:?}");
        assert_eq!(partial.scanned_worktrees, 2, "{partial:?}");
        assert_eq!(partial.unscanned_worktrees, 0, "{partial:?}");
        assert!(partial.truncated, "{partial:?}");
        assert!(!partial.error.is_empty(), "{partial:?}");
        // ...and the finding it did make still stands on its own evidence.
        assert!(
            partial
                .items
                .iter()
                .any(|item| item.path == "shared.txt" && item.worktrees.len() >= 2),
            "a partial scan must keep what it did find: {partial:?}"
        );
    }

    #[test]
    fn snapshot_reports_an_unscanned_worktree_as_unknown_rather_than_clean() {
        let (main, doomed) = repo_with_a_worktree_to_break();
        let repo = main.path().to_str().unwrap();

        let measured = snapshot(repo);
        assert!(measured.worktrees.ok, "{:?}", measured.worktrees);
        assert_eq!(measured.worktrees.count, 3);
        assert_eq!(measured.worktrees.scanned, 3);
        assert_eq!(measured.worktrees.dirty_unknown, 0);
        assert_eq!(measured.worktrees.blocked_unknown, 0);

        fs::remove_dir_all(&doomed).unwrap();
        let partial = snapshot(repo);

        assert_eq!(partial.worktrees.count, 3, "{:?}", partial.worktrees);
        assert_eq!(partial.worktrees.scanned, 2, "{:?}", partial.worktrees);
        // The worktree nobody could read is NOT in `dirty`, and saying so is
        // the whole point: `dirty` alone would have counted it clean.
        assert_eq!(
            partial.worktrees.dirty_unknown, 1,
            "{:?}",
            partial.worktrees
        );
        assert_eq!(
            partial.worktrees.dirty + partial.worktrees.dirty_unknown,
            3,
            "{:?}",
            partial.worktrees
        );
        // The same gap in the parked-operation probe, which used to fail into
        // an empty string that read as "nothing parked".
        assert_eq!(
            partial.worktrees.blocked_unknown, 1,
            "{:?}",
            partial.worktrees
        );
        assert!(
            partial
                .worktrees
                .items
                .iter()
                .any(|w| !w.operation_ok && w.operation_kind.is_empty()),
            "{:?}",
            partial.worktrees
        );
    }

    #[test]
    fn snapshot_marks_agent_counts_unavailable_when_the_worktree_listing_fails() {
        let main = init_repo();
        let read = snapshot(main.path().to_str().unwrap());
        // A repository with no agent worktrees: looked, found none.
        assert!(read.agents.ok, "{:?}", read.agents);
        assert_eq!(read.agents.sessions, 0);

        let unread = snapshot("/no/such/gitpulse-agents-repo");
        // Same zero, opposite meaning — and now they are distinguishable.
        assert!(!unread.agents.ok, "{:?}", unread.agents);
        assert_eq!(unread.agents.sessions, 0);
        assert_ne!(read.agents.ok, unread.agents.ok);
        // Neither of those came from a capped sample, so neither may claim to.
        assert!(!read.agents.truncated, "{:?}", read.agents);
        assert!(!unread.agents.truncated, "{:?}", unread.agents);
    }

    #[test]
    fn a_capped_snapshot_reports_its_agent_count_as_a_floor() {
        // The agent counts are rolled from the *capped* worktree list. Without
        // the flag, a repository with three hundred worktrees reported the
        // first sixty-four of them as an exact total — a bounded sample
        // rendered as complete coverage, and a kind whose worktrees all fall
        // past the cap disappeared rather than being undercounted.
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        for (dir, kind) in [(".claude", "claude"), (".cursor", "cursor")] {
            fs::create_dir_all(main.path().join(dir).join("worktrees")).unwrap();
            let wt = main.path().join(dir).join("worktrees").join("s1");
            worktree::add_worktree(
                repo,
                wt.to_str().unwrap(),
                Some(&format!("{kind}/s1")),
                Some("main"),
                false,
            )
            .expect("add worktree");
            crate::test_support::trust_repo(&wt);
        }

        // Uncapped: both kinds visible, the count exact.
        let whole = snapshot_within(repo, SNAPSHOT_DEADLINE, MAX_SNAPSHOT_WORKTREES);
        assert!(!whole.worktrees.truncated, "{:?}", whole.worktrees);
        assert!(!whole.agents.truncated, "{:?}", whole.agents);
        assert_eq!(whole.agents.sessions, 2, "{:?}", whole.agents);
        assert_eq!(whole.agents.kinds.len(), 2, "{:?}", whole.agents);

        // Capped to the main checkout plus one: the second agent worktree is
        // past the cap, so the count is short AND its kind is absent. The
        // flag is the only thing standing between that and a confident lie.
        let capped = snapshot_within(repo, SNAPSHOT_DEADLINE, 2);
        assert!(capped.worktrees.truncated, "{:?}", capped.worktrees);
        assert!(capped.agents.truncated, "{:?}", capped.agents);
        assert!(capped.agents.ok, "{:?}", capped.agents);
        assert!(
            capped.agents.sessions < whole.agents.sessions,
            "the cap must actually bite: {:?}",
            capped.agents
        );
        assert!(
            capped.agents.kinds.len() < whole.agents.kinds.len(),
            "a kind past the cap is absent, not undercounted: {:?}",
            capped.agents
        );
    }

    #[test]
    fn agent_summary_counts_every_agent_checkout_slug_or_none() {
        // The same worktrees as the counts fixture in
        // src/lib/agents/plane.test.ts, which asserts that Fleet's facet, the
        // Work view and the Agents plane all report 3 for them. This is the
        // facet's side of that agreement, executed rather than transcribed.
        let info = |path: &str, is_main: bool| WorktreeInfo {
            path: path.to_string(),
            name: String::new(),
            head: String::new(),
            branch: None,
            is_bare: false,
            is_detached: false,
            is_main,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        };
        let items: Vec<WorktreeSummary> = [
            info("/repo", true),
            info("/repo/.claude/worktrees/alpha", false),
            info("/repo/.codex/worktrees/b", false),
            info("/repo/.claude/worktrees", false),
            info("/repo/feature", false),
        ]
        .iter()
        .map(|item| summarise_worktree(item, String::new(), true))
        .collect();
        assert_eq!(items[3].agent_kind, "claude");
        assert_eq!(
            items[3].session_slug, "",
            "the container has no slug and still counts"
        );
        let summary = agent_summary(
            true,
            false,
            &items,
            live_sessions::attribute(&Vec::new(), &[]),
        );
        assert_eq!(summary.sessions, 3, "{summary:?}");
    }

    #[test]
    fn agent_summary_never_infers_completeness_from_its_own_input() {
        // The rollup cannot see whether the slice it was handed is all of a
        // repository or the front of it, which is exactly why both facts are
        // arguments. An empty slice has three distinct meanings and this is
        // the function that must keep them apart.
        let none = agent_summary(true, false, &[], live_sessions::attribute(&Vec::new(), &[]));
        assert!(none.ok && !none.truncated && none.sessions == 0);

        let unreadable = agent_summary(
            false,
            false,
            &[],
            live_sessions::attribute(&Vec::new(), &[]),
        );
        assert!(!unreadable.ok && unreadable.sessions == 0);

        let capped = agent_summary(true, true, &[], live_sessions::attribute(&Vec::new(), &[]));
        assert!(capped.ok && capped.truncated && capped.sessions == 0);

        // Same zero, three different facts — and no two of them compare equal.
        assert_ne!(
            (none.ok, none.truncated),
            (unreadable.ok, unreadable.truncated)
        );
        assert_ne!((none.ok, none.truncated), (capped.ok, capped.truncated));
    }

    #[test]
    fn snapshot_separates_a_detached_head_from_a_branch_it_could_not_read() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        git_in(main.path(), &["checkout", "--detach"]);

        let detached = snapshot(repo);
        // The listing ran and reported a checkout on no branch.
        assert!(detached.branch_ok, "{detached:?}");
        assert!(detached.branch.is_none(), "{:?}", detached.branch);
        assert!(
            detached
                .worktrees
                .items
                .iter()
                .any(|w| w.is_main && w.is_detached),
            "{:?}",
            detached.worktrees.items
        );

        let unknown = snapshot("/no/such/gitpulse-branch-repo");
        assert!(!unknown.branch_ok, "{unknown:?}");
        assert!(unknown.branch.is_none());
        assert_ne!(detached.branch_ok, unknown.branch_ok);
    }

    #[test]
    fn snapshot_past_its_deadline_reports_partial_facets_rather_than_empty_ones() {
        let (main, _doomed) = repo_with_a_worktree_to_break();
        let repo = main.path().to_str().unwrap();

        let whole = snapshot(repo);
        assert!(!whole.deadline_expired, "{whole:?}");
        assert!(whole.collisions.ok, "{:?}", whole.collisions);
        assert!(whole.worktrees.items.iter().all(|w| w.operation_ok));
        assert_eq!(whole.worktrees.blocked_unknown, 0);

        // Zero budget: main_status and per-worktree status reads both respect
        // the deadline and report partial/expired honestly; the parked-operation
        // probe starts no process (it reads control files), so it still runs.
        let rushed = snapshot_within(repo, Duration::ZERO, MAX_SNAPSHOT_WORKTREES);
        assert!(rushed.deadline_expired, "{rushed:?}");
        assert!(rushed.worktrees.ok, "{:?}", rushed.worktrees);
        assert_eq!(rushed.worktrees.count, 3);
        assert!(!rushed.changes.ok, "{:?}", rushed.changes);
        assert!(
            rushed.changes.error.contains("deadline"),
            "{:?}",
            rushed.changes
        );
        assert!(
            rushed.worktrees.items.iter().all(|w| w.operation_ok),
            "{:?}",
            rushed.worktrees.items
        );
        assert_eq!(rushed.worktrees.blocked_unknown, 0);
        // A collision scan that never started must not arrive as "no overlaps".
        assert!(!rushed.collisions.ok, "{:?}", rushed.collisions);
        assert!(
            rushed.collisions.error.contains("time"),
            "{:?}",
            rushed.collisions
        );
        assert_eq!(rushed.collisions.scanned_worktrees, 0);
        assert!(whole.collisions.overlapping_files > 0);
        assert_eq!(rushed.collisions.overlapping_files, 0);
    }

    /// A clock that ran out after every status read had finished cut nothing,
    /// so the pass is not partial: every row keeps its parked-operation probe
    /// (control files, no process) and `deadline_expired` stays false. The
    /// app's answers were refused whole by every asker for exactly this
    /// (2026-11-17: all seven worktrees read, `operation_ok: false` on each).
    #[test]
    fn a_clock_spent_after_every_read_finished_is_not_a_partial_pass() {
        let (main, _doomed) = repo_with_a_worktree_to_break();
        let repo = main.path().to_str().unwrap();
        let generous = worktree::ScanDeadline::after(Instant::now(), SNAPSHOT_DEADLINE);
        let read = read_listing(repo, &generous, None);
        assert!(
            !read.deadline_expired,
            "the reads themselves ran out of time"
        );
        // Divergence is measured once with time to spare, so the spent pass
        // below finds it cached, as a repeated ask does.
        let warm = derive_facets(
            repo,
            &generous,
            MAX_SNAPSHOT_WORKTREES,
            &Vec::new(),
            &read.listed,
            false,
        );
        assert!(!warm.deadline_expired, "{:?}", warm.worktrees);

        let spent = worktree::ScanDeadline::after(Instant::now(), Duration::ZERO);
        let derived = derive_facets(
            repo,
            &spent,
            MAX_SNAPSHOT_WORKTREES,
            &Vec::new(),
            &read.listed,
            read.deadline_expired,
        );
        assert!(
            derived.worktrees.items.iter().all(|w| w.operation_ok),
            "{:?}",
            derived.worktrees.items
        );
        assert_eq!(derived.worktrees.blocked_unknown, 0);
        assert!(derived.collisions.ok, "{:?}", derived.collisions);
        assert_eq!(derived.collisions.unscanned_worktrees, 0);
        assert!(
            !derived.deadline_expired,
            "a pass that cut nothing was marked partial"
        );

        // The same spent clock over a listing whose statuses were never read
        // did cut the collision scan, and says so.
        let mut unread = read.listed.clone().expect("listed");
        for info in &mut unread {
            info.status_read = StatusRead::NotRead;
        }
        let cut = derive_facets(
            repo,
            &spent,
            MAX_SNAPSHOT_WORKTREES,
            &Vec::new(),
            &Ok(unread),
            false,
        );
        assert!(cut.deadline_expired, "{:?}", cut.collisions);
        assert!(!cut.collisions.ok, "{:?}", cut.collisions);

        // A read the clock killed mid-flight is recorded as failed, not cut:
        // under a spent clock it still marks the pass partial.
        let mut killed = read.listed.clone().expect("listed");
        killed[1].status_read = StatusRead::Failed(CommandError::from(
            "git status timed out after 3.37s".to_string(),
        ));
        let timed_out = derive_facets(
            repo,
            &spent,
            MAX_SNAPSHOT_WORKTREES,
            &Vec::new(),
            &Ok(killed),
            false,
        );
        assert!(timed_out.deadline_expired, "{:?}", timed_out.collisions);
    }

    /// A snapshot written before `stages_ms` existed (an older app or MCP)
    /// still reads, with every stage absent.
    #[test]
    fn a_snapshot_without_stage_timings_still_deserializes() {
        let main = init_repo();
        let mut old = serde_json::to_value(snapshot(main.path().to_str().unwrap())).unwrap();
        old.as_object_mut().unwrap().remove("stages_ms");
        let read: InsightsSnapshot = serde_json::from_value(old).expect("old shape");
        assert_eq!(read.stages_ms, StageTimings::default());
    }

    /// MCP-10: a file list with no commit beside it cannot be placed. The
    /// answer names the commit and branch it was read against, and when.
    #[test]
    fn active_changes_names_the_commit_the_branch_and_the_time_it_read() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::write(main.path().join("new.txt"), "x\n").unwrap();
        let before = claims::now_ms();

        let read = active_changes(repo, None, None);

        let head = git_text(main.path(), &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(read.head_oid.as_deref(), Some(head.trim()), "{read:?}");
        assert_eq!(read.branch.as_deref(), Some("main"));
        assert_eq!(read.head_note, None);
        assert!(
            (before..=claims::now_ms()).contains(&read.captured_at_ms),
            "{read:?}"
        );

        crate::test_support::git_in(main.path(), &["switch", "-q", "--detach"]);
        let detached = active_changes(repo, None, None);
        assert_eq!(detached.head_oid, read.head_oid);
        assert_eq!((detached.branch, detached.head_note), (None, None));
    }

    #[test]
    fn active_changes_before_the_first_commit_has_no_head_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        fs::write(dir.path().join("new.txt"), "x\n").unwrap();

        let read = active_changes(dir.path().to_str().unwrap(), None, None);

        assert!(read.ok, "{read:?}");
        assert_eq!((read.total, read.head_oid.as_deref()), (1, None));
        assert_eq!(read.branch.as_deref(), Some("main"));
        assert!(
            read.head_note.as_deref().unwrap().contains("no commit yet"),
            "{read:?}"
        );
    }

    /// A commit that lands between the status and HEAD would list as
    /// uncommitted the files HEAD already holds.
    #[test]
    fn a_commit_that_lands_during_the_status_read_is_read_again() {
        use std::cell::Cell;
        let at = |oid: usize| HeadReading {
            oid: Some(oid.to_string()),
            branch: Some("main".into()),
            note: None,
        };
        let commits = Cell::new(1);
        let reads = Cell::new(0);
        let (seen, head, _) = beside_a_still_head(
            || at(commits.get()),
            || {
                let seen = commits.get();
                reads.set(reads.get() + 1);
                if reads.get() == 1 {
                    commits.set(2);
                }
                seen
            },
        );
        assert_eq!((seen, head), (2, at(2)), "one commit, one list");

        // One that moves every time is not paired with a guess.
        let (_, never_still, _) =
            beside_a_still_head(|| at(commits.get()), || commits.set(commits.get() + 1));
        assert_eq!(never_still.oid, None);
        assert!(never_still.note.unwrap().contains("HEAD moved"));
    }

    #[test]
    fn active_changes_refuses_a_worktree_belonging_to_another_repository() {
        let here = init_repo();
        let elsewhere = init_repo();
        fs::write(elsewhere.path().join("shared.txt"), "other-repo-edit").unwrap();

        let changes = active_changes(
            here.path().to_str().unwrap(),
            Some(elsewhere.path().to_str().unwrap()),
            None,
        );
        // Reading it anyway stamped this repository's identity on another
        // repository's files.
        assert!(!changes.ok, "{changes:?}");
        assert!(
            changes.error.contains("does not belong"),
            "unexpected error: {}",
            changes.error
        );
        assert!(changes.files.is_empty(), "{changes:?}");
        assert_eq!(changes.total, 0);
    }

    #[test]
    fn change_context_refuses_a_worktree_belonging_to_another_repository() {
        let here = init_repo();
        let elsewhere = init_repo();
        fs::write(elsewhere.path().join("shared.txt"), "other-repo-edit").unwrap();

        let ctx = change_context(
            here.path().to_str().unwrap(),
            Some(elsewhere.path().to_str().unwrap()),
        );
        assert!(!ctx.worktree_ok, "{ctx:?}");
        assert!(!ctx.changes.ok, "{:?}", ctx.changes);
        assert!(!ctx.collisions.ok, "{:?}", ctx.collisions);
        assert!(!ctx.task_ok, "{ctx:?}");
        assert!(!ctx.operation_ok, "{ctx:?}");
        assert!(ctx.changes.files.is_empty(), "{:?}", ctx.changes);
        assert!(
            ctx.worktree_error.contains("does not belong"),
            "unexpected error: {}",
            ctx.worktree_error
        );
    }

    #[test]
    fn active_changes_still_reads_a_worktree_that_does_belong_to_the_repository() {
        let main = init_repo();
        let repo = main.path().to_str().unwrap();
        fs::create_dir_all(main.path().join(".claude/worktrees")).unwrap();
        let wt = main.path().join(".claude/worktrees/session-a");
        worktree::add_worktree(
            repo,
            wt.to_str().unwrap(),
            Some("agent/session-a"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);
        fs::write(wt.join("shared.txt"), "agent-edit").unwrap();

        let changes = active_changes(repo, Some(wt.to_str().unwrap()), None);
        assert!(changes.ok, "{changes:?}");
        assert_eq!(changes.repo_path, repo);
        assert_eq!(
            Path::new(&changes.worktree_path),
            fs::canonicalize(&wt).unwrap(),
            "the authenticated worktree is the one git registered"
        );
        assert!(
            changes.files.iter().any(|f| f.path == "shared.txt"),
            "{changes:?}"
        );
    }

    #[test]
    fn change_context_on_a_missing_repository_marks_every_probe_as_failed() {
        let read = {
            let main = init_repo();
            change_context(main.path().to_str().unwrap(), None)
        };
        // Looked, and found a clean repository with nothing bound to it.
        assert!(read.worktree_ok, "{read:?}");
        assert!(read.changes.ok, "{:?}", read.changes);
        assert!(read.collisions.ok, "{:?}", read.collisions);
        assert!(read.task_ok, "{}", read.task_error);
        assert!(read.operation_ok, "{}", read.operation_error);
        assert!(read.collisions.items.is_empty());
        assert!(read.task_id.is_empty());
        assert!(read.operation.is_none());

        let unread = change_context("/no/such/gitpulse-context-repo", None);
        // Same empty values, and not one of them was established. Before this
        // the two payloads agreed on every field but `changes.ok`.
        assert!(!unread.worktree_ok, "{unread:?}");
        assert!(!unread.changes.ok, "{:?}", unread.changes);
        assert!(!unread.collisions.ok, "{:?}", unread.collisions);
        assert!(!unread.task_ok, "{unread:?}");
        assert!(!unread.operation_ok, "{unread:?}");
        assert!(unread.collisions.items.is_empty());
        assert_eq!(unread.collisions.scanned_worktrees, 0);
        assert!(!unread.worktree_error.is_empty());
        assert!(!unread.collisions.error.is_empty());
        assert!(!unread.impact_ok, "{unread:?}");
        assert!(unread.impact.is_none());
        assert!(!unread.impact_error.is_empty());
    }

    #[test]
    fn change_context_is_fail_open_when_devmap_store_is_absent() {
        let main = init_repo();
        let ctx = change_context(main.path().to_str().unwrap(), None);
        assert!(ctx.worktree_ok, "{ctx:?}");
        assert!(ctx.changes.ok, "{:?}", ctx.changes);
        assert!(ctx.collisions.ok, "{:?}", ctx.collisions);
        assert!(ctx.task_ok, "{}", ctx.task_error);
        assert!(ctx.operation_ok, "{}", ctx.operation_error);
        assert!(!ctx.impact_ok, "unindexed repo must report impact_ok=false");
        assert!(ctx.impact.is_none());
        assert!(!ctx.impact_error.is_empty());
    }

    #[test]
    fn change_context_populates_bounded_impact_when_store_is_available() {
        let (dir, _c1, c2) = crate::codeintel::blast::tests::indexed_blast_fixture();
        let repo_str = dir.path().to_str().unwrap();

        // Dirty an indexed file in the working tree so the working-tree impact path runs.
        std::fs::write(
            dir.path().join("src/callee.rs"),
            "pub fn callee() -> i32 {\n    99\n}\n",
        )
        .unwrap();

        let ctx = change_context(repo_str, None);
        assert!(ctx.worktree_ok, "{}", ctx.worktree_error);
        assert!(ctx.changes.ok, "{}", ctx.changes.error);
        assert!(ctx.impact_ok, "impact_error: {}", ctx.impact_error);
        let impact = ctx.impact.as_ref().expect("impact summary present");
        assert_eq!(impact.indexed_head.as_deref(), Some(c2.as_str()));
        assert!(impact.impacted_files_count > 0, "{impact:?}");
        assert!(
            impact
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/caller.rs::caller"),
            "expected src/caller.rs::caller in impact: {impact:?}"
        );
        assert!(
            impact
                .affected_tests
                .iter()
                .any(|t| t.path == "tests/caller_test.rs"),
            "expected tests/caller_test.rs in affected_tests: {impact:?}"
        );
    }

    #[test]
    fn change_context_keeps_the_collision_scans_coverage_alongside_its_rows() {
        let (main, doomed) = repo_with_a_worktree_to_break();
        let repo = main.path().to_str().unwrap();
        break_worktree_link(&doomed);

        let ctx = change_context(repo, None);
        // The rows are narrowed to this worktree; the coverage fields describe
        // the scan that produced them and are what make an empty list readable.
        assert!(!ctx.collisions.ok, "{:?}", ctx.collisions);
        assert_eq!(ctx.collisions.failed_worktrees, 1, "{:?}", ctx.collisions);
        assert_eq!(ctx.collisions.scanned_worktrees, 2, "{:?}", ctx.collisions);
        assert!(
            ctx.collisions.items.iter().all(|item| item
                .worktrees
                .iter()
                .any(|p| Path::new(&p.path)
                    == crate::engine::process::canonicalize_plain(main.path()).unwrap())),
            "rows must involve the requested worktree: {:?}",
            ctx.collisions.items
        );
        assert_eq!(
            ctx.collisions.overlapping_files as usize,
            ctx.collisions.items.len(),
            "the row count must describe the rows that are here"
        );
    }

    fn status_row(path: &str, additions: usize, warnings: Vec<String>) -> FileStatus {
        FileStatus {
            path: path.to_string(),
            old_path: None,
            status_code: " M".to_string(),
            is_staged: false,
            is_conflicted: false,
            additions,
            deletions: 0,
            staged_additions: Some(0),
            staged_deletions: Some(0),
            unstaged_additions: Some(additions),
            unstaged_deletions: Some(0),
            warnings,
        }
    }

    #[test]
    fn a_changed_file_carries_its_churn_warning_instead_of_dropping_it() {
        let warned = status_row(
            "src/lib.rs",
            0,
            vec!["numstat record had unparseable counts".to_string()],
        );
        let row = to_changed(&warned);
        // 0/0 on an unreadable diff is not a measurement, and this is the only
        // thing on the row that says so.
        assert_eq!(row.additions, 0);
        assert_eq!(row.warnings, warned.warnings);

        // Additive on the wire: absent entirely while empty, exactly as
        // `FileStatus` does it.
        let clean = to_changed(&status_row("src/main.rs", 3, Vec::new()));
        let value = serde_json::to_value(&clean).unwrap();
        assert!(
            value.get("warnings").is_none(),
            "empty warnings must not appear on the wire: {value}"
        );
        let carried = serde_json::to_value(&row).unwrap();
        assert_eq!(
            carried["warnings"][0],
            "numstat record had unparseable counts"
        );
    }

    #[test]
    fn churn_counts_report_how_many_rows_could_not_be_measured() {
        let counts = count_statuses(&[
            status_row("a.rs", 5, Vec::new()),
            status_row(
                "b.rs",
                0,
                vec!["numstat record had unparseable counts".into()],
            ),
        ]);
        assert_eq!(counts.additions, 5);
        // The total is a floor: one row contributed a zero nobody measured.
        assert_eq!(counts.churn_warnings, 1);
        assert!(!counts.churn_overflowed);

        let facet = changes_from_status(
            &[status_row(
                "b.rs",
                0,
                vec!["numstat record had unparseable counts".into()],
            )],
            false,
        );
        assert_eq!(facet.churn_warnings, 1);
    }

    #[test]
    fn churn_totals_saturate_and_say_so_instead_of_wrapping() {
        // Two rows that overflow a u32 between them: the old `+=` panicked in
        // debug and wrapped silently in release, reporting a small fabricated
        // total as authoritative.
        let counts = count_statuses(&[
            status_row("huge.bin", u32::MAX as usize, Vec::new()),
            status_row("more.bin", 12, Vec::new()),
        ]);
        assert_eq!(counts.additions, u32::MAX);
        assert!(counts.churn_overflowed, "a saturated total must say so");

        // A row that does not even fit a u32 on its own is caught the same way.
        let single = count_statuses(&[status_row("vast.bin", u32::MAX as usize + 9, Vec::new())]);
        assert_eq!(single.additions, u32::MAX);
        assert!(single.churn_overflowed);

        let ordinary = count_statuses(&[status_row("small.rs", 12, Vec::new())]);
        assert_eq!(ordinary.additions, 12);
        assert!(!ordinary.churn_overflowed);
    }

    #[test]
    fn mcp_info_never_claims_a_binary_it_did_not_find() {
        // `GITPULSE_MCP_PATH` is process-global and `resolve_mcp_binary` reads
        // it, so this took no serial at all: a concurrent test calling
        // `mcp_info` saw the fake path, and this one raced whatever the
        // developer's environment held. The serial is the sidecar's, which is
        // the one every binary-path override in this crate takes.
        let serial = crate::harness::sidecar::test_serial();
        // Force the miss path: an explicit env that is not a file.
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_MCP_PATH")
            .set("WAYLODE_MCP_PATH", "/no/such/waylode-mcp");
        let info = mcp_info();
        assert!(!info.binary_found);
        assert!(!info.binary_error.is_empty());
        assert!(info.read_only);
        assert_eq!(info.protocol_version, crate::mcp::PROTOCOL_VERSION);
        assert!(!info.tools.is_empty());
    }

    fn shipped_plugin_root() -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../plugins/waylode")
            .canonicalize()
            .expect("the plugin package is in the tree")
            .to_string_lossy()
            .into_owned()
    }

    fn plugin_hooks_template() -> String {
        fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/waylode/hooks/hooks.json"),
        )
        .expect("the plugin ships a hooks manifest")
    }

    /// The commands of the generated hooks manifest, keyed by the subcommand
    /// they run.
    fn generated_commands(binary: &str) -> Vec<(String, String)> {
        let json = hooks_config_with(&plugin_hooks_template(), binary, &shipped_plugin_root())
            .expect("rewritten");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut found = Vec::new();
        for groups in value["hooks"].as_object().unwrap().values() {
            for group in groups.as_array().unwrap() {
                for handler in group["hooks"].as_array().unwrap() {
                    let command = handler["command"].as_str().unwrap().to_string();
                    let sub = command.rsplit(' ').next().unwrap_or_default().to_string();
                    found.push((sub, command));
                }
            }
        }
        found
    }

    /// The Windows copy has no launcher to fall back to plain git with, so it
    /// leaves the worktree hooks out and Claude Code makes those worktrees
    /// itself; every other hook is still there. Elsewhere both are kept, and
    /// run through the launcher by path.
    #[test]
    fn the_windows_settings_copy_leaves_the_worktree_hooks_to_claude_code() {
        let windows: serde_json::Value = serde_json::from_str(
            &hooks_config_for(
                &plugin_hooks_template(),
                r"C:\GitPulse\gitpulse-hook.exe",
                "C:/plugin",
                true,
            )
            .expect("rewritten"),
        )
        .unwrap();
        let hooks = windows["hooks"].as_object().unwrap();
        assert!(!hooks.contains_key("WorktreeCreate"), "{hooks:?}");
        assert!(!hooks.contains_key("WorktreeRemove"), "{hooks:?}");
        assert!(hooks.contains_key("PreToolUse"));
        assert!(hooks.contains_key("SessionStart"));

        let unix: serde_json::Value = serde_json::from_str(
            &hooks_config_for(
                &plugin_hooks_template(),
                "/opt/waylode-hook",
                "/plugin",
                false,
            )
            .expect("rewritten"),
        )
        .unwrap();
        for event in ["WorktreeCreate", "WorktreeRemove"] {
            let command = unix["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(
                command.starts_with(
                    "sh '/plugin/hooks/waylode-worktree.sh' '/opt/waylode-hook' worktree-"
                ),
                "{event}: {command}"
            );
        }
    }

    /// A released app has nothing on `PATH`, so the manifest it hands out must
    /// name the binary by path. The shipped one names it bare.
    #[test]
    fn the_generated_hooks_and_mcp_manifests_name_the_binary_by_absolute_path() {
        let commands = generated_commands("/Applications/Waylode.app/Contents/MacOS/waylode-hook");
        assert!(!commands.is_empty());
        for (_, command) in &commands {
            assert!(
                command.contains("/Applications/Waylode.app/Contents/MacOS/waylode-hook"),
                "{command}"
            );
            assert!(!command.starts_with("waylode-hook "), "{command}");
        }
        let mcp = mcp_config_with(
            r#"{"mcpServers":{"waylode":{"type":"stdio","command":"waylode-mcp"}}}"#,
            "/Applications/Waylode.app/Contents/MacOS/waylode-mcp",
        )
        .unwrap();
        assert!(
            mcp.contains("\"command\": \"/Applications/Waylode.app/Contents/MacOS/waylode-mcp\""),
            "{mcp}"
        );
        assert!(mcp_config_with("{}", "/x").is_err());
        assert!(hooks_config_with(
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"other x"}]}]}}"#,
            "/x",
            "/plugin"
        )
        .is_err());
        // The launcher is for the worktree events only, and they need it.
        let launched = format!(
            "{}waylode-hook notify turn_finished",
            crate::hooks::worktree::LAUNCHER_PREFIX
        );
        assert!(hooks_config_with(
            &serde_json::json!({"hooks":{"Stop":[{"hooks":[{"command": launched}]}]}}).to_string(),
            "/x",
            "/plugin"
        )
        .is_err());
        assert!(hooks_config_with(
            r#"{"hooks":{"WorktreeCreate":[{"hooks":[{"command":"waylode-hook worktree-create"}]}]}}"#,
            "/x",
            "/plugin"
        )
        .is_err());
    }

    /// A hook that cannot launch must not read as a hook that allowed the
    /// call. Run for real: with the binary missing, the deciding hooks exit 2
    /// (the host's "block") with the reason on stderr, session start says the
    /// hooks are off, and a present binary is simply run.
    #[cfg(unix)]
    #[test]
    fn a_missing_hook_binary_refuses_deciding_hooks_and_warns_at_session_start() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gitpulse hook's dir/gitpulse-hook");
        let run = |command: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(command)
                .output_locked()
                .expect("sh runs")
        };
        let commands = generated_commands(missing.to_str().unwrap());
        for (sub, command) in &commands {
            let out = run(command);
            match sub.as_str() {
                "collision-guard" | "command-gate" => {
                    assert_eq!(out.status.code(), Some(2), "{sub}: {command}");
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(stderr.contains("blocked this call"), "{sub}: {stderr}");
                }
                "session-brief" => {
                    assert_eq!(out.status.code(), Some(0), "{sub}");
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let value: serde_json::Value =
                        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
                    assert!(
                        value["hookSpecificOutput"]["additionalContext"]
                            .as_str()
                            .unwrap()
                            .contains("OFF"),
                        "{stdout}"
                    );
                }
                // The launcher falls back to plain git, which refuses the
                // empty payload this run hands it: proof it got that far.
                crate::hooks::worktree::CREATE | crate::hooks::worktree::REMOVE => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(stderr.contains("plain git will"), "{sub}: {stderr}");
                    assert_eq!(out.status.code(), Some(1), "{sub}: {stderr}");
                    assert!(out.stdout.is_empty(), "{sub} printed a path");
                }
                _ => {}
            }
        }
        assert!(commands.iter().any(|(sub, _)| sub == "command-gate"));
        assert!(commands.iter().any(|(sub, _)| sub == "session-brief"));
        assert!(commands
            .iter()
            .any(|(sub, _)| sub == crate::hooks::worktree::CREATE));

        // Present: the wrapper hands control to the binary with its arguments.
        // It answers `--version` as the real one does, so the worktree
        // launcher sees it serve those events.
        std::fs::create_dir_all(missing.parent().unwrap()).unwrap();
        std::fs::write(
            &missing,
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'gitpulse-hook 0\\nsubcommands: worktree-create, worktree-remove\\n'; exit 0; fi\necho \"ran $*\"\nexit 0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&missing, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (sub, command) in generated_commands(missing.to_str().unwrap()) {
            let out = run(&command);
            assert_eq!(out.status.code(), Some(0), "{sub}");
            assert!(
                String::from_utf8_lossy(&out.stdout).starts_with("ran "),
                "{sub}"
            );
        }
    }

    /// The Windows copy's handlers, keyed by the subcommand they run.
    fn windows_handlers(binary: &str) -> Vec<(String, serde_json::Value)> {
        let json = hooks_config_for(&plugin_hooks_template(), binary, "C:/plugin", true)
            .expect("rewritten");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut found = Vec::new();
        for groups in value["hooks"].as_object().unwrap().values() {
            for group in groups.as_array().unwrap() {
                for handler in group["hooks"].as_array().unwrap() {
                    let sub = match handler["args"].as_array() {
                        Some(args) => args[0].as_str().unwrap().to_string(),
                        // The one shell-form hook.
                        None => {
                            assert!(handler["command"]
                                .as_str()
                                .unwrap()
                                .ends_with(" session-brief; exit $LASTEXITCODE"));
                            "session-brief".to_string()
                        }
                    };
                    found.push((sub, handler.clone()));
                }
            }
        }
        found
    }

    /// The Windows copy used to be the quoted path alone, so a missing binary
    /// made a deciding hook fail to start, which the host treats as "allow".
    /// Then it was a PowerShell wrapper whose `exit $LASTEXITCODE` is exit 0
    /// when the file exists but never runs, and whose stdin hand-off no doc
    /// shows. Pinned now: every hook but `session-brief` is the documented exec
    /// form (`command` the executable, `args` the words, no shell, nothing to
    /// quote), and the deciding ones carry `onFailure: block`, so a missing or
    /// unrunnable executable blocks. Built by the cfg-independent function; not
    /// executed on Windows.
    #[test]
    fn the_windows_deciding_hooks_are_exec_form_that_blocks_when_the_binary_cannot_run() {
        let binary = r"C:\Program Files\GitPulse\gitpulse-hook.exe";
        let handlers = windows_handlers(binary);
        for (sub, handler) in &handlers {
            match sub.as_str() {
                "collision-guard" | "command-gate" => {
                    assert_eq!(handler["command"], binary, "{sub}");
                    assert_eq!(handler["args"], serde_json::json!([sub]), "{sub}");
                    assert_eq!(handler["onFailure"], "block", "{sub}");
                    assert!(handler.get("shell").is_none(), "{sub}");
                    // No script left that could exit 0 for a binary that never ran.
                    assert!(!handler.to_string().contains("LASTEXITCODE"), "{sub}");
                }
                "session-brief" => {}
                _ => {
                    assert_eq!(handler["command"], binary, "{sub}");
                    assert_eq!(handler["args"][0], sub.as_str(), "{sub}");
                    assert!(handler.get("shell").is_none(), "{sub}");
                    assert!(handler.get("onFailure").is_none(), "{sub}");
                }
            }
        }
        for sub in ["collision-guard", "command-gate", "session-brief"] {
            assert!(handlers.iter().any(|(s, _)| s == sub), "{sub} missing");
        }
        // `notify <matcher>` keeps its second word as its own argument.
        let notify: Vec<_> = handlers.iter().filter(|(s, _)| s == "notify").collect();
        assert!(!notify.is_empty());
        for (_, handler) in notify {
            assert_eq!(handler["args"].as_array().unwrap().len(), 2, "{handler}");
        }
    }

    /// One generator: every handler GitPulse injects into a launched claude
    /// session on Windows is the very object the Settings copy has for the same
    /// event, matcher and subcommand (command, args, onFailure, timeout and
    /// all), so the two cannot drift and no second Windows renderer exists.
    #[test]
    fn the_injected_windows_hooks_equal_the_settings_copy_handler_for_handler() {
        let binary = r"C:\Program Files\GitPulse\gitpulse-hook.exe";
        let copy: serde_json::Value = serde_json::from_str(
            &hooks_config_for(&plugin_hooks_template(), binary, "C:/plugin", true).unwrap(),
        )
        .unwrap();
        let injected =
            crate::workbench::claude_hook::settings_hooks_for(Path::new(binary), true).unwrap();
        let mut compared = 0;
        for (event, groups) in injected.as_object().unwrap() {
            for group in groups.as_array().unwrap() {
                for handler in group["hooks"].as_array().unwrap() {
                    let twin = copy["hooks"][event]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|g| g["matcher"] == group["matcher"])
                        .flat_map(|g| g["hooks"].as_array().unwrap())
                        .find(|h| h["args"] == handler["args"])
                        .unwrap_or_else(|| panic!("{event}: no Settings twin for {handler}"));
                    assert_eq!(twin, handler, "{event}");
                    compared += 1;
                }
            }
        }
        // Every hook of every injected event, none skipped.
        let expected: usize =
            crate::workbench::claude_hook::settings_hooks_for(Path::new(binary), false)
                .unwrap()
                .as_object()
                .unwrap()
                .values()
                .flat_map(|groups| groups.as_array().unwrap())
                .map(|group| group["hooks"].as_array().unwrap().len())
                .sum();
        assert_eq!(compared, expected);
        assert!(compared >= 9, "only {compared} handlers compared");
    }

    /// `session-brief` is the one hook that stays in shell form: a hook that
    /// cannot start says nothing to the session, so with the binary missing
    /// this prints the Unix warning (ASCII-escaped) and exits 0.
    #[test]
    fn the_windows_session_brief_warns_in_powershell_when_the_binary_is_missing() {
        let binary = r"C:\ünï–日本😀\it's\gitpulse-hook.exe";
        let (_, brief) = windows_handlers(binary)
            .into_iter()
            .find(|(s, _)| s == "session-brief")
            .unwrap();
        assert_eq!(brief["shell"], "powershell");
        assert!(brief.get("args").is_none() && brief.get("onFailure").is_none());
        let command = brief["command"].as_str().unwrap();
        let literal = format!("'{}'", binary.replace('\'', "''"));
        assert!(
            command.starts_with(&format!(
                "if (-not (Test-Path -LiteralPath {literal} -PathType Leaf)) {{ [Console]::Out.Write('{{"
            )),
            "{command}"
        );
        assert!(
            command.ends_with(&format!("& {literal} session-brief; exit $LASTEXITCODE")),
            "{command}"
        );
        assert!(command.contains("); exit 0 }; & "), "{command}");
        // What it prints is the Unix warning, as ASCII that decodes back to it.
        let printed = command
            .split("[Console]::Out.Write(")
            .nth(1)
            .unwrap()
            .split("); exit 0")
            .next()
            .unwrap();
        assert!(printed.is_ascii(), "{printed}");
        let decoded: serde_json::Value =
            serde_json::from_str(printed.trim_matches('\'').replace("''", "'").as_str()).unwrap();
        assert_eq!(
            decoded,
            serde_json::from_str::<serde_json::Value>(&hooks_off_warning(binary)).unwrap()
        );
    }

    /// Exec form puts the path in JSON, so nothing needs quoting: hostile paths
    /// must come back from the generated manifest byte for byte, as one
    /// `command`, with the arguments untouched.
    #[test]
    fn the_windows_exec_form_carries_hostile_paths_verbatim() {
        for path in [
            r"C:\Git Pulse\gitpulse-hook.exe",
            r"C:\a&b\x.exe",
            r"C:\%PATH%\x.exe",
            r"C:\^caret\x.exe",
            r#"C:\say "hi"\x.exe"#,
            r"C:\$env:TEMP\`x\x.exe",
            r"C:\it's\x.exe",
            "C:\\O\u{2019}Brien\\x.exe",
            r"C:\ünï–日本😀\x.exe",
            r"C:\trailing\",
            r"C:\a;b\x.exe",
        ] {
            let handlers = windows_handlers(path);
            for (sub, handler) in &handlers {
                if handler.get("shell").is_some() {
                    assert_eq!(sub, "session-brief");
                    continue;
                }
                assert_eq!(handler["command"], path, "{sub}");
                assert!(handler["args"].as_array().unwrap().iter().all(|a| {
                    a.as_str()
                        .unwrap()
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                }));
            }
        }
        // A typographic quote cannot be quoted for the PowerShell
        // session-brief, so that one hook falls back to exec form too.
        let (_, brief) = windows_handlers("C:\\O\u{2019}Brien\\x.exe")
            .into_iter()
            .find(|(s, _)| s == "session-brief")
            .unwrap();
        assert_eq!(brief["command"], "C:\\O\u{2019}Brien\\x.exe");
        assert_eq!(brief["args"], serde_json::json!(["session-brief"]));
    }

    /// A bare name is looked up on `PATH`, so there is no file whose absence the
    /// session could be warned of. A check for it would look in the session's own
    /// folder, warn every time that the hooks are off, and never run the hook.
    #[test]
    fn a_windows_session_brief_by_bare_name_is_exec_form() {
        let mut handler = serde_json::json!({"type": "command"});
        windows_hook_handler(&mut handler, "waylode-hook", "session-brief").unwrap();
        assert_eq!(
            handler,
            serde_json::json!({
                "type": "command", "command": "waylode-hook", "args": ["session-brief"]
            })
        );
    }

    /// A path with a control character, or arguments that are not plain
    /// words, are refused rather than put in a manifest.
    #[test]
    fn the_windows_hook_handler_refuses_what_it_cannot_carry() {
        for path in ["C:\\a\nb\\x.exe", "C:\\a\rb\\x.exe", "C:\\a\0b\\x.exe", ""] {
            let mut handler = serde_json::json!({"type": "command"});
            assert!(
                windows_hook_handler(&mut handler, path, "command-gate").is_err(),
                "{path:?}"
            );
            assert!(
                hooks_config_for(&plugin_hooks_template(), path, "C:/plugin", true).is_err(),
                "{path:?}"
            );
        }
        let mut handler = serde_json::json!({"type": "command"});
        assert!(windows_hook_handler(&mut handler, r"C:\x.exe", "command-gate; calc").is_err());
        assert!(windows_hook_handler(&mut handler, r"C:\x.exe", "").is_err());
        assert!(session_brief_powershell("C:\\a\u{2018}b.exe", "session-brief").is_err());
    }

    /// Fields the template sets (a timeout, `async`) survive the rewrite, and
    /// stale shell-form fields are dropped from the exec form.
    #[test]
    fn the_windows_hook_handler_keeps_the_templates_other_fields() {
        let mut handler = serde_json::json!({
            "type": "command", "command": "gitpulse-hook x", "timeout": 7,
            "shell": "bash", "onFailure": "continue"
        });
        windows_hook_handler(&mut handler, r"C:\x.exe", "command-gate").unwrap();
        assert_eq!(handler["timeout"], 7);
        assert_eq!(handler["onFailure"], "block");
        assert!(handler.get("shell").is_none());
        assert_eq!(handler["command"], r"C:\x.exe");
    }

    /// The bare command a plugin manifest names reaches nothing with an empty
    /// `PATH`; Settings says so instead of reporting the binary as fine.
    #[test]
    fn a_bare_command_is_not_reachable_on_an_empty_path() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "waylode-hook.exe"
        } else {
            "waylode-hook"
        };
        fs::write(dir.path().join(name), "").unwrap();
        assert!(on_path_in(
            "waylode-hook",
            Some(dir.path().as_os_str().to_owned())
        ));
        assert!(!on_path_in("waylode-hook", Some(std::ffi::OsString::new())));
        assert!(!on_path_in("waylode-hook", None));
        assert!(!on_path_in(
            "waylode-mcp",
            Some(dir.path().as_os_str().to_owned())
        ));
        assert!(looks_like_binary(
            "waylode-hook-aarch64-apple-darwin",
            "waylode-hook"
        ));
        assert!(looks_like_binary("waylode-hook.exe", "waylode-hook"));
        assert!(!looks_like_binary("waylode-hookah", "waylode-hook"));
    }

    /// With the hook binary unresolved nothing is offered to copy: a manifest
    /// naming a binary that is not there is the failure being fixed.
    #[test]
    fn mcp_info_offers_no_hooks_manifest_for_a_hook_binary_it_did_not_find() {
        let serial = crate::harness::sidecar::test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", "/no/such/waylode-hook");
        let info = mcp_info();
        assert!(!info.hook_found);
        assert!(
            info.hook_error.contains("WAYLODE_HOOK_PATH"),
            "{}",
            info.hook_error
        );
        assert!(info.hooks_config_json.is_empty());
    }

    fn plugin_package(mcp: &str, hooks: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".codex-plugin")).unwrap();
        fs::create_dir_all(root.path().join("hooks")).unwrap();
        fs::write(root.path().join(".codex-plugin/plugin.json"), "{}").unwrap();
        fs::write(root.path().join(".mcp.json"), mcp).unwrap();
        fs::write(root.path().join("hooks/hooks.json"), hooks).unwrap();
        root
    }

    /// A plugin template that cannot be turned into a config used to read as
    /// `plugin_error: ""` and an empty config: Settings showed a blank "copy
    /// this config" with no reason.
    #[test]
    fn mcp_info_reports_a_malformed_plugin_template() {
        let exe = std::env::current_exe().unwrap();
        let serial = crate::harness::sidecar::test_serial();

        let package = plugin_package("{}", r#"{"hooks":{}}"#);
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_PLUGIN_ROOT")
            .remove("GITPULSE_MCP_PATH")
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_PLUGIN_ROOT", package.path().to_str().unwrap())
            .set("WAYLODE_MCP_PATH", exe.to_str().unwrap())
            .set("WAYLODE_HOOK_PATH", "/no/such/waylode-hook");
        let info = mcp_info();
        assert!(info.plugin_found);
        assert!(info.binary_found);
        assert!(info.mcp_config_json.is_empty());
        assert!(
            info.plugin_error.contains("no waylode server"),
            "{:?}",
            info.plugin_error
        );
        drop(_env);

        // Not JSON at all, and the binary was not found: still reported.
        let package = plugin_package("not json", r#"{"hooks":{}}"#);
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_PLUGIN_ROOT")
            .remove("GITPULSE_MCP_PATH")
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_PLUGIN_ROOT", package.path().to_str().unwrap())
            .set("WAYLODE_MCP_PATH", "/no/such/waylode-mcp")
            .set("WAYLODE_HOOK_PATH", "/no/such/waylode-hook");
        let info = mcp_info();
        assert!(!info.binary_found);
        assert!(
            info.plugin_error.contains("is not JSON"),
            "{:?}",
            info.plugin_error
        );
        drop(_env);

        // A hooks manifest that is there but cannot be read is a read error,
        // not an empty file.
        let package = plugin_package(r#"{"mcpServers":{"waylode":{}}}"#, "{}");
        fs::remove_file(package.path().join("hooks/hooks.json")).unwrap();
        fs::create_dir(package.path().join("hooks/hooks.json")).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_PLUGIN_ROOT")
            .remove("GITPULSE_MCP_PATH")
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_PLUGIN_ROOT", package.path().to_str().unwrap())
            .set("WAYLODE_MCP_PATH", exe.to_str().unwrap())
            .set("WAYLODE_HOOK_PATH", "/no/such/waylode-hook");
        let info = mcp_info();
        assert!(
            info.plugin_error.contains("could not read"),
            "{:?}",
            info.plugin_error
        );
        assert!(
            !info.mcp_config_json.is_empty(),
            "a good template still yields a config"
        );
    }

    #[test]
    fn mcp_info_reads_the_native_codex_package() {
        // `WAYLODE_PLUGIN_ROOT` is process-global. A parallel test points it
        // at a temp package; reading it without the env serial reports that
        // temp dir as the native Codex package.
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_PLUGIN_ROOT")
            .remove("GITPULSE_PLUGIN_ROOT");
        let info = mcp_info();
        assert!(info.plugin_found, "{}", info.plugin_error);
        assert!(
            Path::new(&info.plugin_path).ends_with("plugins/waylode"),
            "unexpected plugin root: {}",
            info.plugin_path
        );
        assert!(info.plugin_manifest_json.contains("\"mcpServers\""));
        assert!(info.plugin_mcp_json.contains("\"waylode\""));
        assert!(!info.plugin_mcp_json.contains("$schema"));
    }

    /// The collision check, the change context and the snapshot read paths,
    /// branches and dirty counts. None of them may pay for the diff stats and
    /// divergence a full worktree listing measures: the collision check alone
    /// runs on every Work refresh.
    #[test]
    fn insight_reads_never_run_the_full_worktree_measurements() {
        let main = init_repo();
        let root = main.path().canonicalize().unwrap();
        let repo = root.to_str().unwrap();
        fs::create_dir_all(root.join(".claude/worktrees")).unwrap();
        let mut cwds = vec![root.clone()];
        for name in ["session-a", "session-b"] {
            let wt = root.join(".claude/worktrees").join(name);
            worktree::add_worktree(
                repo,
                wt.to_str().unwrap(),
                Some(&format!("agent/{name}")),
                Some("main"),
                false,
            )
            .expect("add worktree");
            crate::test_support::trust_repo(&wt);
            cwds.push(wt.canonicalize().unwrap());
        }
        fs::write(root.join("shared.txt"), "main-edit").unwrap();
        fs::write(cwds[1].join("shared.txt"), "agent-edit").unwrap();
        let measured = |cwds: &[std::path::PathBuf]| {
            cwds.iter()
                .flat_map(|cwd| crate::engine::process::spawn_log::spawns_in(cwd))
                .filter(|argv| {
                    argv.iter()
                        .any(|arg| arg == "--shortstat" || arg == "rev-list" || arg == "--verify")
                })
                .count()
        };

        let risk = collision_risk(repo);
        assert!(risk.ok, "{risk:?}");
        assert_eq!(risk.overlapping_files, 1, "{risk:?}");
        assert_eq!(measured(&cwds), 0, "collision_risk");

        let context = change_context(repo, cwds[1].to_str());
        assert!(context.worktree_ok, "{context:?}");
        assert_eq!(context.worktree.dirty_files, Some(1));
        assert_eq!(measured(&cwds), 0, "change_context");

        // The snapshot's one per-HEAD read (ahead/behind) is cached by the
        // immutable (head, base) pair: the first snapshot may spawn it for a
        // HEAD it has not seen, and a second, with nothing moved, spawns no
        // rev-list, no --shortstat and no --verify at all.
        let first = snapshot(repo);
        assert!(first
            .worktrees
            .items
            .iter()
            .all(|w| w.dirty_files.is_some()));
        let after_first = measured(&cwds);
        let second = snapshot(repo);
        assert!(second
            .worktrees
            .items
            .iter()
            .all(|w| w.dirty_files.is_some()));
        assert_eq!(measured(&cwds), after_first, "a steady-state snapshot");
    }

    /// A repository with `linked` extra worktrees, all trusted. Returns the
    /// main checkout, the directory holding the linked ones, and their
    /// canonical paths.
    fn repo_with_linked_worktrees(
        linked: usize,
    ) -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Vec<std::path::PathBuf>,
    ) {
        let main = init_repo();
        let parent = tempfile::TempDir::new().unwrap();
        let paths = (0..linked)
            .map(|i| {
                let path = parent.path().join(format!("wt-{i:02}"));
                git_in(
                    main.path(),
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        &format!("agent/{i:02}"),
                        path.to_str().unwrap(),
                    ],
                );
                crate::test_support::trust_repo(&path);
                path.canonicalize().unwrap()
            })
            .collect();
        (main, parent, paths)
    }

    /// Children that ran `git status` in `dir`, whichever way the path was
    /// spelled to the spawn.
    fn status_spawns_in(
        dir: &std::path::Path,
    ) -> Vec<(Vec<String>, crate::engine::process::Admission)> {
        crate::engine::process::spawn_log::classed_spawns_in(dir)
            .into_iter()
            .filter(|(argv, _)| argv.iter().any(|arg| arg == "status"))
            .collect()
    }

    /// One status read per worktree, shared by the worktree rows and the
    /// collision scan. The collision scan used to re-run the status the
    /// listing had already read, in every worktree it covered.
    #[test]
    fn a_snapshot_reads_each_worktrees_status_once() {
        use crate::engine::worktree::status_reads::{self, StatusBackend};
        let (main, _parent, linked) = repo_with_linked_worktrees(17);
        let root = main.path().canonicalize().unwrap();
        // Two worktrees dirty the same file, so the collision scan has a real
        // overlap to find from the statuses it is given.
        fs::write(linked[0].join("shared.txt"), "first").unwrap();
        fs::write(linked[1].join("shared.txt"), "second").unwrap();

        let snap = snapshot(root.to_str().unwrap());
        assert_eq!(snap.worktrees.count, 18, "{:?}", snap.worktrees);
        assert!(snap.collisions.ok, "{:?}", snap.collisions);
        assert_eq!(
            snap.collisions.overlapping_files, 1,
            "{:?}",
            snap.collisions
        );

        for dir in &linked {
            assert!(
                status_spawns_in(dir).is_empty(),
                "{} spawned git status unexpectedly: {:?}",
                dir.display(),
                status_spawns_in(dir)
            );
            let reads = status_reads::in_dir(dir);
            assert_eq!(
                reads.len(),
                1,
                "{} was read more than once: {reads:?}",
                dir.display()
            );
            assert_eq!(reads[0].0, StatusBackend::Gix);
        }
        // The main checkout is read by the listing and once more by
        // `get_status`, which needs per-file untracked rows (`-u`) and churn
        // the listing's count does not: the O(1) beside the N statuses.
        assert!(
            status_spawns_in(&root).is_empty(),
            "{:?}",
            status_spawns_in(&root)
        );
        let root_reads = status_reads::in_dir(&root);
        assert!((1..=2).contains(&root_reads.len()), "{root_reads:?}");
        for (backend, _) in &root_reads {
            assert_eq!(*backend, StatusBackend::Gix);
        }
    }

    /// The collision scan runs on rayon's pool, whose threads start in the
    /// default class. Under a caller that asked for background work, its
    /// statuses competed as refresh traffic.
    #[test]
    fn the_collision_scan_keeps_the_callers_admission_class() {
        use crate::engine::process::{with_admission, Admission};
        use crate::engine::worktree::status_reads::{self, StatusBackend};
        let (main, _parent, linked) = repo_with_linked_worktrees(10);
        let root = main.path().canonicalize().unwrap();
        let risk = with_admission(Admission::Background, || {
            collision_risk(root.to_str().unwrap())
        });
        assert!(risk.ok, "{risk:?}");
        assert_eq!(risk.scanned_worktrees, 11, "{risk:?}");

        let mut checked = 0;
        let mut escaped = Vec::new();
        for dir in linked.iter().chain(std::iter::once(&root)) {
            assert!(
                status_spawns_in(dir).is_empty(),
                "{} spawned git status unexpectedly: {:?}",
                dir.display(),
                status_spawns_in(dir)
            );
            for (backend, class) in status_reads::in_dir(dir) {
                assert_eq!(backend, StatusBackend::Gix);
                checked += 1;
                if class != Admission::Background {
                    escaped.push((dir.clone(), class));
                }
            }
        }
        assert_eq!(checked, 11, "every worktree was read once");
        assert!(
            escaped.is_empty(),
            "{} of {checked} status reads left the caller's class: {escaped:?}",
            escaped.len()
        );
    }

    /// The snapshot reports which operation is parked and nothing else about
    /// it, so reading the parked state is a look at control files. The full
    /// report also resolves the branch, describes the incoming commit and
    /// lists conflicts: three more children per parked worktree, run one
    /// worktree after another inside the deadline-bounded stage.
    #[test]
    fn a_parked_operation_is_named_without_starting_a_process() {
        let (main, _parent, linked) = repo_with_linked_worktrees(2);
        let root = main.path().canonicalize().unwrap();
        let parked = &linked[0];
        let head = git_text(parked, &["rev-parse", "HEAD"]).unwrap();
        let git_dir = fs::read_to_string(parked.join(".git")).unwrap();
        let git_dir = std::path::PathBuf::from(git_dir.trim().trim_start_matches("gitdir: "));
        fs::write(git_dir.join("MERGE_HEAD"), head).unwrap();
        let before = crate::engine::process::spawn_log::spawns_in(parked).len();

        let snap = snapshot(root.to_str().unwrap());
        let row = snap
            .worktrees
            .items
            .iter()
            .find(|w| same_path(&w.path, parked.to_str().unwrap()))
            .expect("the parked worktree is listed");
        assert_eq!(row.operation_kind, "Merge", "{row:?}");
        assert!(row.operation_ok, "{row:?}");
        assert_eq!(snap.worktrees.blocked, 1, "{:?}", snap.worktrees);

        let beyond_status: Vec<_> = crate::engine::process::spawn_log::spawns_in(parked)
            .into_iter()
            .skip(before)
            .filter(|argv| !argv.iter().any(|arg| arg == "status"))
            .collect();
        assert!(
            beyond_status.is_empty(),
            "probing the parked operation started: {beyond_status:?}"
        );
    }

    /// The deadline bounds the work, not only the gaps between stages: the
    /// worktree status reads ran to completion whatever it said, and the
    /// snapshot returned when they finished.
    #[test]
    fn a_snapshot_returns_within_its_deadline_when_every_status_is_slow() {
        let (main, _parent, linked) = repo_with_linked_worktrees(17);
        let root = main.path().canonicalize().unwrap();
        let mut everywhere = linked.clone();
        everywhere.push(root.clone());
        let deadline = Duration::from_secs(1);

        let started = Instant::now();
        let snap = crate::engine::worktree::status_probes::with_probe(
            &everywhere,
            |_| std::thread::sleep(Duration::from_millis(500)),
            || snapshot_within(root.to_str().unwrap(), deadline, MAX_SNAPSHOT_WORKTREES),
        );
        let took = started.elapsed();

        assert!(
            took < deadline + Duration::from_secs(1),
            "a 1 s deadline returned after {took:?} (the snapshot reports {} ms)",
            snap.duration_ms
        );
        assert!(snap.deadline_expired, "{snap:?}");
        // The reads that did not happen are unknown, never clean.
        assert_eq!(snap.worktrees.count, 18, "{:?}", snap.worktrees);
        assert!(snap.worktrees.dirty_unknown > 0, "{:?}", snap.worktrees);
        assert!(snap.worktrees.scanned < 18, "{:?}", snap.worktrees);
        assert!(!snap.collisions.ok, "{:?}", snap.collisions);
        assert!(snap.collisions.truncated, "{:?}", snap.collisions);
        assert!(
            snap.collisions.scanned_worktrees
                + snap.collisions.failed_worktrees
                + snap.collisions.unscanned_worktrees
                >= 18,
            "{:?}",
            snap.collisions
        );
    }

    fn row<'a>(snap: &'a InsightsSnapshot, dir: &std::path::Path) -> &'a WorktreeSummary {
        snap.worktrees
            .items
            .iter()
            .find(|w| same_path(&w.path, dir.to_str().unwrap()))
            .expect("the worktree is listed")
    }

    /// Committed-but-unmerged work is invisible to a `git status` scan. A
    /// detached worktree has no branch to name, so its divergence is measured
    /// from its HEAD commit.
    #[test]
    fn a_detached_worktrees_committed_work_is_ahead_and_a_stale_one_behind() {
        use crate::test_support::{git_in, write};
        let (main, _parent, linked) = crate::test_support::repo_with_worktrees(2);
        let root = main.path().canonicalize().unwrap();
        // Lane 0 detaches and commits twice; lane 1 stays on its branch.
        git_in(&linked[0], &["switch", "-q", "--detach"]);
        for n in 0..2 {
            write(&linked[0], &format!("lane{n}.txt"), "work\n");
            git_in(&linked[0], &["add", "-A"]);
            git_in(&linked[0], &["commit", "-q", "-m", &format!("lane {n}")]);
        }
        // The base moves on by one commit.
        write(&root, "base.txt", "base\n");
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-q", "-m", "base moves"]);

        let snap = snapshot(root.to_str().unwrap());

        let lane = row(&snap, &linked[0]);
        assert!(lane.is_detached, "{lane:?}");
        assert!(lane.branch.is_none());
        assert_eq!(lane.ahead, Some(2), "{lane:?}");
        assert_eq!(lane.behind, Some(1), "{lane:?}");
        assert_eq!(lane.commits_since_base, Some(2));
        assert_eq!(lane.divergence_note, None);
        let head = git_text(&linked[0], &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(lane.head.as_deref(), Some(head.trim()));
        // The clean-status lane that never committed is behind, not ahead.
        let idle = row(&snap, &linked[1]);
        assert_eq!((idle.ahead, idle.behind), (Some(0), Some(1)), "{idle:?}");
        let primary = row(&snap, &root);
        assert_eq!((primary.ahead, primary.behind), (Some(0), Some(0)));
    }

    /// A row whose divergence was not measured says why; it never reads as 0.
    #[test]
    fn unmeasured_divergence_is_absent_with_a_reason_never_zero() {
        let (main, _parent, linked) = crate::test_support::repo_with_worktrees(1);
        let root = main.path().canonicalize().unwrap();
        let mut rows: Vec<WorktreeSummary> = worktree::list_worktrees_lite(root.to_str().unwrap())
            .unwrap()
            .iter()
            .map(|info| summarise_worktree(info, String::new(), false))
            .collect();
        assert_eq!(rows.len(), 1 + linked.len());
        // A deadline that has already passed measures nothing.
        let passed = worktree::ScanDeadline::after(Instant::now(), Duration::ZERO);
        fill_head_divergence(root.to_str().unwrap(), &mut rows, &passed);
        for row in &rows {
            assert!(row.head.is_some(), "{row:?}");
            assert_eq!(
                (row.ahead, row.behind, row.commits_since_base),
                (None, None, None)
            );
            let note = row.divergence_note.as_deref().unwrap_or_default();
            assert!(note.contains("deadline"), "{row:?}");
        }
        // The fleet and context rows never pay for the read: unmeasured too.
        let unlisted = summarise_worktree(&unlisted_info("/nowhere"), String::new(), false);
        assert_eq!(
            (unlisted.ahead, unlisted.behind, unlisted.head),
            (None, None, None)
        );
    }

    /// An edit made while the snapshot is running is reported when it lands
    /// before that worktree is read: the read is the last git stage, after the
    /// listing and the main checkout's status, and the rows and the collision
    /// scan both come out of it.
    #[test]
    fn an_edit_made_mid_snapshot_before_its_worktrees_read_is_reported() {
        let (main, _parent, linked) = repo_with_linked_worktrees(9);
        let root = main.path().canonicalize().unwrap();
        let first = linked.first().unwrap().clone();
        let last = linked.last().unwrap().clone();
        fs::write(first.join("shared.txt"), "first").unwrap();

        // The main checkout is in the first wave and the last worktree in the
        // third: the edit lands after the snapshot began and before the last
        // worktree's turn. Relies on a fan-out of 4: with 10 worktrees, main is
        // read in wave 1 and the last in wave 3, so a change to
        // DIRTY_SCAN_FAN_OUT that put them in one wave would make this vacuous.
        let edited = last.clone();
        let snap = crate::engine::worktree::status_probes::with_probe(
            std::slice::from_ref(&root),
            move |_| fs::write(edited.join("shared.txt"), "mid-snapshot").unwrap(),
            || snapshot(root.to_str().unwrap()),
        );

        assert!(snap.collisions.ok, "{:?}", snap.collisions);
        assert_eq!(
            snap.collisions.overlapping_files, 1,
            "{:?}",
            snap.collisions
        );
        assert_eq!(snap.collisions.items[0].path, "shared.txt");
        assert_eq!(
            row(&snap, &last).dirty_files,
            Some(1),
            "{:?}",
            snap.worktrees
        );
    }

    /// One read per worktree means the rows and the collision scan can only
    /// disagree about a worktree if they read it at different moments. An edit
    /// that lands after a worktree was read is in neither facet of that
    /// snapshot, and in both of the next one: the snapshot is a point-in-time
    /// read of each worktree, bounded by its own `duration_ms`, and says the
    /// same thing in both places. Before, the listing said "clean" and the
    /// collision scan, reading again later, said "dirty".
    #[test]
    fn the_rows_and_the_collision_scan_describe_one_read_of_each_worktree() {
        let (main, _parent, linked) = repo_with_linked_worktrees(9);
        let root = main.path().canonicalize().unwrap();
        let last = linked.last().unwrap().clone();
        fs::write(linked[0].join("late.txt"), "first").unwrap();

        // The last worktree is read in the third wave; the main checkout, read
        // in the first, is edited just before it. Relies on the same fan-out of 4
        // as the test above.
        let edited = root.clone();
        let snap = crate::engine::worktree::status_probes::with_probe(
            std::slice::from_ref(&last),
            move |_| fs::write(edited.join("late.txt"), "after main was read").unwrap(),
            || snapshot(root.to_str().unwrap()),
        );
        assert_eq!(
            row(&snap, &root).dirty_files,
            Some(0),
            "{:?}",
            snap.worktrees
        );
        assert_eq!(
            snap.collisions.overlapping_files, 0,
            "the collision scan saw an edit the row did not: {:?}",
            snap.collisions
        );

        let next = snapshot(root.to_str().unwrap());
        assert_eq!(
            row(&next, &root).dirty_files,
            Some(1),
            "{:?}",
            next.worktrees
        );
        assert_eq!(
            next.collisions.overlapping_files, 1,
            "{:?}",
            next.collisions
        );
    }

    #[test]
    fn clean_target_collisions_involving_reports_not_truncated_and_names_truncated_worktree() {
        let (main, _parent, linked) = repo_with_linked_worktrees(1);
        let huge = &linked[0];
        for i in 0..(worktree::MAX_CHANGED_PATHS + 10) {
            fs::write(huge.join(format!("untracked_{i:04}.txt")), "x").unwrap();
        }
        let repo_str = main.path().to_str().unwrap();
        let huge_canon = crate::engine::process::canonicalize_plain(huge).unwrap();

        // Repo-wide scan is honestly truncated and names the truncated worktree.
        let wide = collision_risk(repo_str);
        assert!(wide.truncated, "{wide:?}");
        assert!(
            wide.truncated_worktrees
                .iter()
                .any(|w| same_path(w, &huge_canon)),
            "truncated_worktrees must name huge worktree: {:?}",
            wide.truncated_worktrees
        );

        // Clean target `change_context` -> `collisions_involving` is NOT poisoned by `huge`.
        let ctx = change_context(repo_str, Some(repo_str));
        assert!(ctx.collisions.ok, "{:?}", ctx.collisions);
        assert!(
            !ctx.collisions.truncated,
            "clean target must report truncated: false even when another worktree is truncated: {:?}",
            ctx.collisions
        );
        assert_eq!(ctx.collisions.overlapping_files, 0);
        assert!(
            ctx.collisions
                .truncated_worktrees
                .iter()
                .any(|w| same_path(w, &huge_canon)),
            "truncated_worktrees must still name huge worktree: {:?}",
            ctx.collisions.truncated_worktrees
        );

        // Dirty target fails closed with `truncated: true` because `huge`'s truncated tail could overlap it.
        fs::write(main.path().join("dirty.txt"), "y").unwrap();
        let dirty_ctx = change_context(repo_str, Some(repo_str));
        assert!(dirty_ctx.collisions.truncated, "{:?}", dirty_ctx.collisions);
    }

    /// `main_status` in `read_listing` passes `Some(clock)` to
    /// `read_status_since` and skips `git diff --numstat -z` on summary
    /// insights snapshots so large dirty trees cannot outrun the snapshot
    /// deadline.
    #[test]
    fn main_status_propagates_deadline_and_skips_numstat() {
        let (main, _parent, _linked) = repo_with_linked_worktrees(2);
        let root = main.path().canonicalize().unwrap();
        // Create both staged and unstaged changes in main checkout; normally
        // `get_status_since` would spawn `git diff --numstat -z` and
        // `git diff --cached --numstat -z`.
        fs::write(root.join("staged.txt"), "staged\n").unwrap();
        git_text(&root, &["add", "staged.txt"]).unwrap();
        fs::write(root.join("staged.txt"), "staged+unstaged\n").unwrap();
        fs::write(root.join("untracked.txt"), "hello\n").unwrap();

        let mark = crate::engine::process::spawn_log::spawns_in(&root).len();
        let snap = snapshot(root.to_str().unwrap());
        assert!(snap.changes.ok, "{:?}", snap.changes);
        assert_eq!(snap.changes.files, 2, "{:?}", snap.changes);
        assert_eq!(snap.changes.staged, 1, "{:?}", snap.changes);
        assert_eq!(snap.changes.untracked, 1, "{:?}", snap.changes);

        let diff_spawns: Vec<_> = crate::engine::process::spawn_log::spawns_in(&root)
            .into_iter()
            .skip(mark)
            .filter(|argv| argv.iter().any(|a| a == "diff"))
            .collect();
        assert!(
            diff_spawns.is_empty(),
            "summary insights snapshot must skip `git diff --numstat`: {diff_spawns:?}"
        );

        // When the main checkout's status read itself blocks past `deadline`,
        // `main_status` respects the snapshot deadline instead of hanging.
        let deadline = Duration::from_millis(250);
        let started = Instant::now();
        let slow_snap = crate::engine::worktree::status_probes::with_probe(
            std::slice::from_ref(&root),
            |_| std::thread::sleep(Duration::from_millis(400)),
            || snapshot_within(root.to_str().unwrap(), deadline, MAX_SNAPSHOT_WORKTREES),
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
            "slow main_status should stop near deadline, took {elapsed:?}"
        );
        assert!(slow_snap.deadline_expired, "{slow_snap:?}");
        assert!(!slow_snap.changes.ok, "{:?}", slow_snap.changes);
    }

    #[test]
    fn change_context_omits_blast_fields_when_include_blast_is_false() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());

        let ctx = change_context_with_options(root, None, false);
        assert!(ctx.blast.is_none());
        assert!(ctx.blast_ok.is_none());
        assert!(ctx.blast_error.is_none());

        let serialized = serde_json::to_value(&ctx).unwrap();
        assert!(serialized.get("blast").is_none(), "{serialized}");
        assert!(serialized.get("blast_ok").is_none(), "{serialized}");
        assert!(serialized.get("blast_error").is_none(), "{serialized}");
    }

    #[test]
    fn change_context_include_blast_fails_open_when_store_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());

        let ctx = change_context_with_options(root, None, true);
        assert!(ctx.worktree_ok);
        assert!(ctx.blast.is_none());
        assert_eq!(ctx.blast_ok, Some(false));
        assert!(
            ctx.blast_error
                .as_deref()
                .is_some_and(|err| !err.is_empty()),
            "{ctx:?}"
        );
    }

    #[test]
    fn change_context_include_blast_returns_bounded_summary_and_freshness_on_indexed_repo() {
        let dir = crate::codeintel::tests::freshness_audit_matching_source_fixture();
        crate::codeintel::tests::stamp_current_payload_identity(dir.path());
        fs::write(dir.path().join(".gitignore"), ".devmap/\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", ".gitignore", "src/caller.rs"]);
        crate::test_support::git_in(
            dir.path(),
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let head = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let root = dir.path().to_str().unwrap();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(root))
            .expect("open fixture db");
        conn.execute("UPDATE generations SET head_sha = ?1 WHERE id = 1", [&head])
            .expect("set head_sha");
        conn.close().expect("close fixture db");

        let clean = change_context_with_options(root, None, true);
        assert_eq!(clean.blast_ok, Some(true), "{clean:?}");
        assert!(clean.blast_error.is_none());
        let blast = clean.blast.expect("expected blast summary");
        assert!(blast.complete, "{blast:?}");
        assert!(!blast.truncated, "{blast:?}");
        assert!(blast.freshness.available, "{blast:?}");
        assert_eq!(blast.freshness.is_fresh, Some(true), "{blast:?}");
        assert!(blast.freshness.generation_id.is_some(), "{blast:?}");

        // Dirtying an unindexed file surfaces in `unattributed` and marks
        // `complete: false` while still returning freshness metadata.
        fs::write(dir.path().join("README.unindexed.txt"), "hello\n").unwrap();
        let dirty = change_context_with_options(root, None, true);
        assert_eq!(dirty.blast_ok, Some(true), "{dirty:?}");
        let dirty_blast = dirty.blast.expect("expected dirty blast summary");
        assert!(!dirty_blast.complete, "{dirty_blast:?}");
        assert!(
            dirty_blast
                .unattributed
                .iter()
                .any(|u| u.path == "README.unindexed.txt"),
            "expected unindexed dirty file in unattributed: {dirty_blast:?}"
        );
        assert!(dirty_blast.freshness.available, "{dirty_blast:?}");
    }

    #[test]
    fn change_context_default_returns_impact_freshness_and_include_blast_runs_single_walk() {
        let (dir, _head) = crate::codeintel::blast::tests::multi_symbol_indexed_fixture();
        let root = dir.path().to_str().unwrap();

        // 1-line edit inside `alpha`, leaving `beta` untouched.
        let edited = "pub fn alpha() -> i32 {\n    2\n}\n\npub fn beta() -> i32 {\n    10\n}\n";
        fs::write(dir.path().join("src/multi.rs"), edited).unwrap();

        let default_ctx = change_context_with_options(root, None, false);
        assert!(default_ctx.impact_ok, "{default_ctx:?}");
        assert!(default_ctx.blast.is_none());
        assert!(default_ctx.blast_ok.is_none());
        let impact = default_ctx
            .impact
            .as_ref()
            .expect("default call must populate impact");
        assert_eq!(impact.seed_count, 1, "{impact:?}");
        let freshness = impact
            .freshness
            .as_ref()
            .expect("default call must populate impact.freshness");
        assert!(freshness.available, "{freshness:?}");
        assert!(freshness.is_fresh.is_some(), "{freshness:?}");
        assert!(freshness.source_freshness.is_some(), "{freshness:?}");
        assert!(freshness.analyzer_freshness.is_some(), "{freshness:?}");
        assert!(freshness.pending_count.is_some(), "{freshness:?}");
        assert_eq!(freshness.generation_id, Some(1), "{freshness:?}");

        let walks_before = crate::codeintel::blast::blast_walk_count();
        let with_blast = change_context_with_options(root, None, true);
        let walks_after = crate::codeintel::blast::blast_walk_count();
        assert_eq!(
            walks_after - walks_before,
            1,
            "include_blast: true must run exactly one DevMap blast walk"
        );
        assert!(with_blast.impact_ok, "{with_blast:?}");
        assert_eq!(with_blast.blast_ok, Some(true), "{with_blast:?}");
        let wb_impact = with_blast.impact.as_ref().expect("impact");
        let wb_blast = with_blast.blast.as_ref().expect("blast");
        assert_eq!(wb_blast.seeds_count, wb_impact.seed_count);
        assert_eq!(wb_blast.impacted_count, wb_impact.impacted_symbols_total);
        assert_eq!(wb_blast.unattributed_count, wb_impact.unattributed_count);
        assert_eq!(wb_blast.impacted, wb_impact.impacted);
        assert_eq!(wb_blast.affected_tests, wb_impact.affected_tests);
        assert_eq!(
            Some(&wb_blast.freshness),
            wb_impact.freshness.as_ref(),
            "blast.freshness must match impact.freshness"
        );
    }

    #[test]
    fn hundred_branch_fleet_fits_within_collision_and_snapshot_caps() {
        const { assert!(MAX_COLLISION_SCANS >= 100) };
        const { assert!(MAX_SNAPSHOT_WORKTREES >= 100) };
        let list: Vec<WorktreeInfo> = (0..100)
            .map(|i| WorktreeInfo {
                path: format!("/tmp/synthetic-wt-{i:03}"),
                name: format!("wt-{i:03}"),
                head: "0123456789abcdef0123456789abcdef01234567".to_string(),
                branch: Some(format!("feat/lane-{i:03}")),
                is_bare: false,
                is_detached: false,
                is_main: i == 0,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(0),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: StatusRead::Read {
                    paths: Vec::new(),
                    truncated: false,
                },
            })
            .collect();
        let clock = ScanDeadline::after(Instant::now(), Duration::from_secs(10));
        let observation = live_sessions::Observation::default();
        let derived = derive_facets(
            "/tmp/synthetic-wt-000",
            &clock,
            crate::tool_config::fleet_limits().max_snapshot_worktrees,
            &observation,
            &Ok(list),
            false,
        );
        assert!(derived.worktrees.ok, "{:?}", derived.worktrees);
        assert!(!derived.worktrees.truncated);
        assert_eq!(derived.worktrees.items.len(), 100);
        assert!(derived.collisions.ok, "{:?}", derived.collisions);
        assert_eq!(derived.collisions.unscanned_worktrees, 0);
    }
}

#[cfg(test)]
#[path = "adv_l1_tests.rs"]
mod adv_l1_tests;
