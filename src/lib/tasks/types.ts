/**
 * Wire types for DevCouncil task and lease data.
 *
 * Manvi owns the schema (`crates/dc-store/src/schema.rs`); GitPulse reads it
 * and never writes. These live in their own module because
 * `wire-type-locality-contract` forbids snake_case payload shapes inside
 * `.svelte` files, where `check:types` cannot reach them.
 *
 * Mirrors `src-tauri/src/tasks/mod.rs`.
 */

/** A task's declared scope, as much of it as the gate needs. */
export interface TaskScope {
  id: string;
  title: string;
  status: string;
  /** Paths the plan authorises, repo-relative. */
  planned_files: string[];
  /**
   * Of those, the ones an executor added to its own scope while working.
   *
   * Kept apart from `planned_files` rather than merged: one is what the
   * planner authorised, the other is what the worker authorised for itself.
   * Merging them is what makes a self-granted widening read as an ordinary
   * planned write.
   */
  agent_appended_files: string[];
  forbidden_changes: string[];
  allowed_commands: string[];
}

/** An active lease, as the UI shows it. */
export interface TaskLease {
  task_id: string;
  owner: string;
  agent: string | null;
  branch: string | null;
  status: string;
  created_at: string;
  /**
   * ISO-8601, or null when this lease does not expire.
   *
   * Null means *never expires* — not "expired", not "unknown". Anything
   * computing "safe to reclaim" from expiry must treat null as never
   * reclaimable on that basis.
   */
  expires_at: string | null;
  /**
   * Set when the stored expiry is not a timestamp: the lease is still marked
   * active but cannot be judged live or lapsed, so it is listed with the stored
   * text. Null for every readable lease.
   */
  expiry_error: string | null;
}

export interface TaskEvidence {
  id: number;
  kind: string;
  task_id: string | null;
  requirement_id: string | null;
  acceptance_criterion_id: string | null;
  data_json: string;
}

/** Every field dc-store keeps for a gap; null where it was not recorded. */
export interface TaskGap {
  id: string;
  severity: string;
  gap_type: string;
  requirement_id: string | null;
  task_id: string | null;
  description: string;
  evidence_json: string;
  recommended_fix: string;
  blocking: boolean;
  file: string | null;
  line: number | null;
  suggested_command: string | null;
  acceptance_criterion_id: string | null;
  expected_verification_method: string | null;
  /** Where a failed verification command's captured output was written. */
  stdout_path: string | null;
  stderr_path: string | null;
}

export interface DevCouncilRun {
  id: string;
  task_id: string;
  sandbox: string;
  status: string;
  started_at: string;
  finished_at: string | null;
  commands_json: string;
}

/**
 * Lease-only snapshot of a repository's DevCouncil state.
 *
 * Returned by `cmd_task_view` so desktop refreshes avoid reading and
 * serializing unused `evidence`, `gaps`, and `verification_runs` rows.
 */
export interface TaskLeasesView {
  /**
   * False when this repository has no DevCouncil store — the ordinary case,
   * and not a failure.
   */
  available: boolean;
  store_path: string;
  leases: TaskLease[];
  /**
   * Empty when the store could be read; otherwise why it could not.
   *
   * Separate from `available` so that "no store here" and "a store we failed
   * to read" render differently. Only the second is a problem.
   */
  error: string;
}

/** What GitPulse can see of a repository's DevCouncil state. */
export interface TaskView {
  /**
   * False when this repository has no DevCouncil store — the ordinary case,
   * and not a failure.
   */
  available: boolean;
  store_path: string;
  leases: TaskLease[];
  evidence: TaskEvidence[];
  evidence_truncated: boolean;
  gaps: TaskGap[];
  gaps_truncated: boolean;
  runs: DevCouncilRun[];
  runs_truncated: boolean;
  /**
   * Empty when the store could be read; otherwise why it could not.
   *
   * Separate from `available` so that "no store here" and "a store we failed
   * to read" render differently. Only the second is a problem.
   */
  error: string;
}
