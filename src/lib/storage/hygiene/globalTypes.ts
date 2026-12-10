/** Opt-in reclaim scopes. Omitted from the wire while every field is at its default. */
export interface ReclaimScopes { worktree_caches: boolean; per_tree_vetoes: boolean; prune_worktrees: boolean; worktree_idle_days: number; agent_scratch_builds?: boolean; agent_scratch_days?: number; shared_build_caches?: boolean; build_cache_max_bytes?: number; prune_internal_refs?: boolean; internal_ref_retention_days?: number; max_proposals_per_branch?: number; max_backup_refs_per_repo?: number; }
/** The build-cache clone budget; 0 is no limit for both fields. Omitted from the wire at its default. */
export interface CloneBudget { max_target_clones: number; max_private_bytes: number; }
export interface CleanerConfig {
  version: number;
  revision: number;
  roots: string[];
  exclusions: string[];
  enabled: boolean;
  run_when_closed: boolean;
  interval_hours: number;
  next_run_at: number;
  retention_days: number;
  max_run_bytes: number;
  max_targets: number;
  scopes?: ReclaimScopes;
  clone_budget?: CloneBudget;
  /** Absolute directories listed (never cleaned) in the preview's long-lived data section. Omitted from the wire while empty. */
  long_lived_paths?: string[];
}
/** `scope` is "repository", "worktree-cache", "prune-worktree", "build-cache", "internal-refs", "agent-session-scratch", "agent-repo-scratch" or "agent-claude-target"; for "build-cache" and the three agent scopes `path` is absolute. `evidence` says who made an agent scratch build or build cache and why it is eligible, or which internal Git refs qualify. */
export interface CleanerCandidate { repo_path: string; path: string; provider: string; bytes: number; scope: string; private_bytes?: number; evidence?: string[]; }
/** An agent scratch folder the preview left alone, and why. */
export interface KeptItem { path: string; scope: string; reason: string; }
/** A temp directory nobody can account for. Reported, never removed; `bytes` is null when the walk did not finish. */
export interface LeakedTemp { path: string; bytes: number | null; age_days: number; reason: string; }
/** Data GitPulse does not clean. `bytes` is logical size, a floor when `at_least`; `error` is set instead of `bytes` when the path could not be read (not zero). */
export interface LongLivedItem { label: string; path: string; bytes?: number | null; at_least?: boolean; error?: string | null; }
/** Per-repository `.devcouncil` SQLite store (`ledger.sqlite` or `transcript_fts.sqlite`), reporting total on-disk bytes and reclaimable freelist bytes. */
export interface SqliteStoreInfo { repo_path: string; store: string; path: string; bytes: number; reclaimable_bytes: number; page_count: number; freelist_pages: number; error?: string; }
export interface CleanerInventory { candidates: CleanerCandidate[]; repositories: number; visited_entries: number; partial: boolean; issues: string[]; kept?: KeptItem[]; leaked_temp?: LeakedTemp[]; long_lived?: LongLivedItem[]; sqlite_stores?: SqliteStoreInfo[]; }
export interface CleanerItem { repo_path: string; path: string; status: string; message: string; bytes_before: number; bytes_after: number | null; }
export interface CleanerRun { id: string; trigger: string; started_at: number; finished_at: number; status: string; repositories: number; partial: boolean; issues: string[]; items: CleanerItem[]; unlisted?: number; unexamined?: number; }
export interface CleanerState { config: CleanerConfig; history: CleanerRun[]; running: boolean; supported: boolean; background_supported: boolean; background_error: string | null; agent_rules: string; scopes_previewed: boolean; scheduled_wait?: string; }
