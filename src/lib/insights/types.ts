// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Wire shapes matching `src-tauri/src/insights/mod.rs`.
 */

import type { CodeintelStatus } from "../codeintel/types";
import type { Freshness, LedgerStatus } from "../ledger/types";
import type { RepoOperation } from "../repos/operation";

export interface WorktreeSummary {
  path: string;
  name: string;
  /** Null when the branch could not be read; `is_detached` says which. */
  branch: string | null;
  /** True only when HEAD is genuinely detached, not when the read failed. */
  is_detached: boolean;
  is_main: boolean;
  is_bare: boolean;
  /** Null when this worktree was never scanned. Never treat null as clean. */
  dirty_files: number | null;
  agent_kind: string;
  session_slug: string;
  operation_kind: string;
  /** False when the parked-operation probe did not run. */
  operation_ok: boolean;
  /** The commit this checkout is on, detached or not. Null when none was named. */
  head?: string | null;
  /**
   * Commits on `head` that the default base lacks: committed-but-unmerged
   * work, which `dirty_files` stops showing once a lane commits. Null is
   * "not measured" (see `divergence_note`), never zero.
   */
  ahead?: number | null;
  /** Commits on the default base that `head` lacks. Null when not measured. */
  behind?: number | null;
  /** Commits since `head` left the default base; the same count as `ahead`. */
  commits_since_base?: number | null;
  /** Why the three counts are absent for a checkout that has a `head`. */
  divergence_note?: string;
}

export interface AgentKindCount {
  kind: string;
  sessions: number;
}

/** One running agent session, as its agent registered it. */
export interface LiveSession {
  kind: string;
  pid: number;
  /** How the session was started (`cli`, `claude-desktop`, …), verbatim. */
  entrypoint: string;
  /** The agent's own last-reported state (`busy`, `idle`, …), verbatim. */
  status: string;
  cwd: string;
  /** `session:<terminal id>` or `run:<attempt id>`: the GitPulse launch this process is in. Absent when none was observed. */
  tree?: string;
  /** The task attempt that launched it. */
  run_id?: string;
  /**
   * The nearest agent session above this one in the process tree. Absent is
   * "none the scan could see", not "started by a person".
   */
  parent_pid?: number;
  /** The agent's own session id, when its registry named one. Hook claims join on it. */
  session_id?: string;
  /** Claude Code's `procStart` string; a worktree lock matches only when pid and this agree. */
  proc_start?: string;
  /** The cwd the registry recorded; differs from `cwd` for an isolation worktree. */
  registry_cwd?: string;
  /** Kernel-reported start time in microseconds since the Unix epoch. */
  start_us?: number;
  /** True when this session is an ancestor of the process answering the query. */
  is_caller?: boolean;
}

/** A session nested under another in the same worktree. */
export interface LiveSessionNode {
  pid: number;
  kind: string;
  children: LiveSessionNode[];
}

export interface LiveWorktree {
  path: string;
  /** Every session in the worktree, flat; nesting changes none of the counts. */
  sessions: LiveSession[];
  /** Sessions that sit under another session of this worktree, as a forest rooted at the parents. */
  children?: LiveSessionNode[];
  /** True when `children` stopped at its depth bound. */
  children_truncated?: boolean;
}

export interface LiveKindStatus {
  kind: string;
  /** False when this kind cannot be observed. `sessions: 0` then means unknown. */
  ok: boolean;
  error: string;
  sessions: number;
  /** Entries that may be live here but could not be verified; makes `sessions` a floor. */
  unverified: number;
  truncated: boolean;
}

/** Running agent sessions per worktree path, from each agent's own registry. */
export interface LiveSessionFacet {
  /** True only when every kind was observed completely. Otherwise `sessions` is a floor. */
  ok: boolean;
  sessions: number;
  kinds: LiveKindStatus[];
  worktrees: LiveWorktree[];
  /**
   * Set when attribution by worktree lock or hook claim could not be read in
   * full, so a session may be filed under its process cwd. Omitted when empty;
   * `ok` is false while it is set.
   */
  attribution_error?: string;
}

export interface AgentSummary {
  /** False when the session listing failed. `sessions: 0` then means unknown. */
  ok: boolean;
  /** Worktrees laid out for an agent, by layout — not running sessions; see `live`. */
  sessions: number;
  kinds: AgentKindCount[];
  live: LiveSessionFacet;
  /**
   * True when these numbers came from a capped sample of the repository's
   * worktrees.
   *
   * `sessions` is then a floor, and a kind whose only worktrees fall past the
   * cap is absent from `kinds` rather than undercounted. Render the count as
   * "at least n" — a bounded sample shown as an exact total is the reporting
   * bug this field exists to prevent.
   */
  truncated: boolean;
}

export interface WorktreeFacet {
  ok: boolean;
  error: string;
  count: number;
  /** Worktrees actually scanned. `dirty` is only meaningful against this. */
  scanned: number;
  dirty: number;
  /** Scanned-but-unknown. Counting these as clean is the bug this exists for. */
  dirty_unknown: number;
  blocked: number;
  blocked_unknown: number;
  truncated: boolean;
  items: WorktreeSummary[];
}

export interface ChangesFacet {
  ok: boolean;
  error: string;
  files: number;
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  additions: number;
  deletions: number;
  /** Rows whose churn could not be parsed; their 0/0 is not a measurement. */
  churn_warnings: number;
  /** True when the churn totals saturated, so they understate reality. */
  churn_overflowed: boolean;
  truncated: boolean;
}

export interface CollisionParty {
  path: string;
  branch: string | null;
  agent_kind: string;
}

export type EntityCollisionKind = "shared_symbol" | "contended_line" | "disjoint_symbols" | "file_level";

export interface EntityCollisionVerdict {
  path: string;
  kind: EntityCollisionKind;
  reason: string;
  shared_symbols: string[];
  /** Closed [start, end] line-boundary intervals where the parties' edits touch or overlap. */
  contended_lines?: [number, number][];
}

export interface CollisionItem {
  path: string;
  worktrees: CollisionParty[];
  /** Present on the first overlapping row when symbol classification ran. */
  entity?: EntityCollisionVerdict;
}

/** A worktree two or more live sessions share, and the files dirty there. */
export interface SharedWorktree {
  path: string;
  branch: string | null;
  sessions: LiveSession[];
  files: string[];
  /** False when this worktree's dirty files were not read. Empty `files` then means unknown. */
  scanned: boolean;
  truncated: boolean;
}

/** `insights::claims::ClaimSource`. */
export type ClaimSource = "declared" | "observed";

/** One file claim. A declared claim names the run that planned the path. An observed claim names the session the edit hook let through. */
export interface FileClaim {
  source: ClaimSource;
  session_id?: string;
  run_id?: string;
  path: string;
  worktree: string;
  ts_ms: number;
  cwd?: string;
}

export interface CollisionRisk {
  ok: boolean;
  error: string;
  overlapping_files: number;
  worktrees_involved: number;
  scanned_worktrees: number;
  /** Never attempted (past the scan cap). */
  unscanned_worktrees: number;
  /** Attempted and errored. Absent from `items` despite possibly colliding. */
  failed_worktrees: number;
  /** Registered, unlocked worktrees whose directory is gone (prunable). They hold no files, so they are neither failed nor unscanned and do not set `truncated`. A locked one whose directory is gone counts in `failed_worktrees`. Absent from older answers. */
  missing_worktrees?: string[];
  truncated: boolean;
  items: CollisionItem[];
  /** Dirty files in worktrees two live sessions share — invisible to `overlapping_files`. */
  shared_worktree_files: number;
  shared_worktrees: SharedWorktree[];
  /** False when some agent kind could not be observed, or attribution by hook claim could not be read in full; empty `shared_worktrees` is then not clean. */
  sessions_ok: boolean;
  /** Why `sessions_ok` is false: each kind that could not be observed, and `attribution: …` when claims were not read. */
  sessions_error: string;
  /**
   * Declared and observed claims for this repository. Omitted when empty.
   * Empty means none only when `claims_error` is also empty.
   */
  file_claims?: FileClaim[];
  /**
   * Set when the claim store was not read, or read with unreadable lines
   * skipped. Omitted when empty. A cut list is said by `claims_truncated`.
   */
  claims_error?: string;
  /** How many claims matched before `file_claims` was cut to its cap. Omitted when it was not cut. */
  claims_total?: number;
  /** True when `file_claims` holds only the newest rows up to its cap. Omitted when it was not cut. */
  claims_truncated?: boolean;
  /** Worktrees whose uncommitted-path scan stopped at `MAX_CHANGED_PATHS`. Omitted when empty. */
  truncated_worktrees?: string[];
}

/**
 * Milliseconds spent in each stage of one snapshot (Rust `StageTimings`). A
 * stage that did not run in this process is absent, never 0.
 */
export interface StageTimings {
  /** Asking the running app before scanning here (MCP only). */
  app_ask?: number;
  /** The process-table and session-registry observation of live agents. */
  observe?: number;
  /** `git worktree list`. */
  listing?: number;
  /** The main checkout's status, for `changes`. */
  main_status?: number;
  /** Every worktree's status, under the snapshot clock. */
  worktree_status?: number;
  /** Rows, operation probes, HEAD divergence, the collision scan and claims. */
  derive?: number;
  ledger?: number;
  codeintel?: number;
}

export interface InsightsSnapshot {
  repo_path: string;
  branch: string | null;
  /** False when the branch could not be read, as opposed to detached HEAD. */
  branch_ok: boolean;
  /** True when the snapshot hit its deadline, so facets below may be partial. */
  deadline_expired: boolean;
  /** From before the live-session observation to the end of the snapshot. */
  duration_ms: number;
  /** Milliseconds per stage; a stage that did not run in this process is absent. */
  stages_ms?: StageTimings;
  worktrees: WorktreeFacet;
  agents: AgentSummary;
  changes: ChangesFacet;
  collisions: CollisionRisk;
  ledger: LedgerStatus;
  codeintel: CodeintelStatus;
}

export interface ChangedFile {
  path: string;
  status_code: string;
  is_staged: boolean;
  is_conflicted: boolean;
  additions: number;
  deletions: number;
  /**
   * Non-empty when additions/deletions may understate this row's real churn.
   * Omitted from the wire entirely while empty, so absent and `[]` mean the
   * same thing: nothing was wrong with this row.
   */
  warnings?: string[];
}

export interface ActiveChanges {
  repo_path: string;
  worktree_path: string;
  /** The commit `files` is measured against; null, with `head_note`, when there is none to name. */
  head_oid: string | null;
  /** Null when HEAD is detached or could not be read. */
  branch: string | null;
  /** Why `head_oid` is null. */
  head_note?: string;
  /** When the read began, in epoch milliseconds. */
  captured_at_ms: number;
  ok: boolean;
  error: string;
  files: ChangedFile[];
  total: number;
  shown: number;
  truncated: boolean;
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  additions: number;
  deletions: number;
  churn_warnings: number;
  churn_overflowed: boolean;
}

export interface CodeintelBlastImpactedSymbol {
  qualified_name: string;
  file_path: string;
  distance: number;
  confidence: number;
}

export interface CodeintelBlastTest {
  path: string;
  distance: number;
}

export interface CodeintelBlastUnattributed {
  path: string;
  start_line: number;
  end_line: number | null;
  reason_kind: string;
  reason: string;
  nearest_symbol?: string;
  lines_away?: number;
}

export interface ChangeImpactSummary {
  change: string;
  complete: boolean;
  truncated: boolean;
  depth: number;
  seed_count: number;
  impacted_symbols_total: number;
  impacted_files_count: number;
  unattributed_count: number;
  impacted: CodeintelBlastImpactedSymbol[];
  affected_tests: CodeintelBlastTest[];
  unattributed: CodeintelBlastUnattributed[];
  walk_incomplete?: string;
  indexed_head?: string;
  stacked_overlay: boolean;
  freshness?: ChangeContextBlastFreshness;
}

/**
 * Six independent probes, each reporting whether it ran.
 *
 * Only `changes` used to carry an `ok`; the other four failed into empty
 * values, so a context read against an unreachable repository was
 * indistinguishable from a clean one with nothing bound to it.
 */
export interface ChangeContextBlastFreshness {
  available: boolean;
  is_fresh: boolean | null;
  source_freshness: boolean | null;
  analyzer_freshness: boolean | null;
  pending_count: number | null;
  generation_id: number | null;
  freshness_reason?: string | null;
  reason?: string | null;
}

export interface ChangeContextBlastImpactedSymbol {
  qualified_name: string;
  file_path: string;
  distance: number;
  confidence: number;
}

export interface ChangeContextBlastUnattributed {
  path: string;
  start_line: number;
  end_line: number | null;
  reason_kind: string;
  reason: string;
  nearest_symbol?: string | null;
  lines_away?: number | null;
}

export interface ChangeContextBlastTest {
  path: string;
  distance: number;
}

export interface ChangeContextBlast {
  change: string;
  complete: boolean;
  truncated: boolean;
  seeds_count: number;
  impacted_count: number;
  unattributed_count: number;
  impacted: ChangeContextBlastImpactedSymbol[];
  unattributed: ChangeContextBlastUnattributed[];
  affected_tests: ChangeContextBlastTest[];
  walk_incomplete?: string | null;
  freshness: ChangeContextBlastFreshness;
}

export interface ChangeContext {
  repo_path: string;
  worktree: WorktreeSummary;
  worktree_ok: boolean;
  worktree_error: string;
  task_id: string;
  task_ok: boolean;
  task_error: string;
  changes: ActiveChanges;
  /** The whole scan, not just its rows: an empty `items` needs its coverage. */
  collisions: CollisionRisk;
  operation: RepoOperation | null;
  operation_ok: boolean;
  operation_error: string;
  /**
   * How current the ledger this context read is. `as_of` is the `ts_utc` of the
   * newest row it could see; `stale` is true when nothing shows a recorder ran
   * within `stale_after_secs`, or when freshness could not be read.
   */
  ledger_freshness: Freshness;
  /** Bounded DevMap blast impact summary, or null when the probe could not run. */
  impact: ChangeImpactSummary | null;
  impact_ok: boolean;
  impact_error: string;
  /** Legacy bounded DevMap blast projection derived from `impact`; omitted unless `include_blast: true`. */
  blast?: ChangeContextBlast;
  /** Whether the opt-in blast probe ran cleanly; omitted unless `include_blast: true`. */
  blast_ok?: boolean;
  /** Error reason when `blast_ok` is false; omitted otherwise. */
  blast_error?: string;
}

export interface McpToolInfo {
  name: string;
  title: string;
  description: string;
}

export interface McpInfo {
  protocol_version: string;
  server_name: string;
  server_version: string;
  read_only: boolean;
  binary_found: boolean;
  binary_path: string;
  binary_error: string;
  /** The bare `gitpulse-mcp` the plugin manifest names resolves on PATH. */
  binary_on_path: boolean;
  hook_found: boolean;
  hook_path: string;
  hook_error: string;
  hook_on_path: boolean;
  plugin_found: boolean;
  plugin_path: string;
  plugin_error: string;
  plugin_manifest_json: string;
  plugin_mcp_json: string;
  /** MCP manifest to install: `command` is the resolved absolute path; empty when not found. */
  mcp_config_json: string;
  /** Hooks manifest to install: absolute path, deciding hooks refuse when the binary is missing; empty when not found. */
  hooks_config_json: string;
  tools: McpToolInfo[];
}

/**
 * What merging two commits would do (`MergeCandidate`): three states, and
 * `unknown` is never to be read as `clean`.
 */
export type MergeCandidate =
  | { state: "clean"; tree?: string }
  | { state: "conflict"; paths: string[]; paths_total: number }
  | { state: "unknown"; reason: string };

/** One pair of checkouts and what merging their HEADs would do. */
export interface PairVerdict {
  a_path: string;
  b_path: string;
  a_head: string;
  b_head: string;
  verdict: MergeCandidate;
}

/** One branch another clone pushed, as this clone last fetched it. */
export interface RemoteBranch {
  /** The full ref name, `refs/remotes/<remote>/<branch>`. */
  ref_name: string;
  head: string;
  tip_age_ms: number;
}

/** The unmerged remote-tracking branches no checkout here already stands for. */
export interface RemoteBranches {
  /** False when the refs could not be read: an empty `items` is then not "none". */
  ok: boolean;
  error: string;
  total: number;
  /** Of `total`, those whose newest commit is over thirty days old. */
  left_out_old: number;
  /** Of `total`, those recent enough that did not fit. */
  left_out_cap: number;
  /** Null when no fetch is on record. */
  last_fetch_age_ms: number | null;
  items: RemoteBranch[];
}

/** `gitpulse_merge_conflicts`: wire shape of `insights::merge_conflicts::MergeConflicts`. */
export interface MergeConflicts {
  /** False when the answer is incomplete (past the pair cap) or unavailable. */
  ok: boolean;
  error: string;
  worktrees: number;
  pairs_total: number;
  pairs_checked: number;
  /** How many of `unknown` the time ran out for before a merge was begun. */
  not_tried: number;
  /** Distinct-HEAD pairs proven path-disjoint from a verified common base and skipped before ODB merge-tree. */
  disjoint_skipped: number;
  same_head_pairs: number;
  clean: number;
  conflict: number;
  unknown: number;
  /** True when `pairs_checked + disjoint_skipped < pairs_total`: the counts are a floor. */
  truncated: boolean;
  /**
   * The pairs that conflict or are unknown. Clean ones are only counted, so a
   * pair that is not here merges cleanly only if `truncated` is false.
   */
  items: PairVerdict[];
  /** Absent when the caller chose the lanes itself. */
  remote_branches?: RemoteBranches;
}
