import type { CleanerConfig, CloneBudget, ReclaimScopes } from "./globalTypes";

/** The backend's defaults (policy version 4: worktree caches, agent scratch builds, shared build caches and internal Git refs on; the rest off). The wire omits `scopes` and `clone_budget` while they sit at them, and omits default-on fields while they are at default, so an explicit `false` is always present on the wire. A default is never a run's approval: no run uses a scope until a person has previewed the set. */
export type ResolvedScopes = Required<ReclaimScopes>;
export const DEFAULT_SCOPES: ResolvedScopes = Object.freeze({
  worktree_caches: true,
  per_tree_vetoes: false,
  prune_worktrees: false,
  worktree_idle_days: 7,
  agent_scratch_builds: true,
  agent_scratch_days: 7,
  shared_build_caches: true,
  build_cache_max_bytes: 4 * 1024 ** 3,
  prune_internal_refs: true,
  internal_ref_retention_days: 7,
  max_proposals_per_branch: 20,
  max_backup_refs_per_repo: 50,
});
export const DEFAULT_CLONE_BUDGET: CloneBudget = Object.freeze({ max_target_clones: 0, max_private_bytes: 50 * 1024 ** 3 });

/** A config's scopes, with a missing field read as the default rather than as undefined. */
export function scopesOf(config: Pick<CleanerConfig, "scopes">): ResolvedScopes {
  return { ...DEFAULT_SCOPES, ...(config.scopes ?? {}) };
}
export function cloneBudgetOf(config: Pick<CleanerConfig, "clone_budget">): CloneBudget {
  return { ...DEFAULT_CLONE_BUDGET, ...(config.clone_budget ?? {}) };
}
/** Whether any scope that widens what the cleaner may delete is on. */
export function anyScopeOn(scopes: ReclaimScopes): boolean {
  return scopes.worktree_caches || scopes.per_tree_vetoes || scopes.prune_worktrees || scopes.agent_scratch_builds === true || scopes.shared_build_caches === true || scopes.prune_internal_refs === true;
}
/** Sum of `private_bytes` over the worktrees that were sized; unsized ones add nothing. */
export function privateBytesTotal(worktrees: ReadonlyArray<{ private_bytes?: number }>): { total: number; sized: number } {
  let total = 0, sized = 0;
  for (const w of worktrees) if (w.private_bytes !== undefined) { total += w.private_bytes; sized++; }
  return { total, sized };
}
/** The scope tag an inventory row shows. */
export function scopeLabel(scope: string): string {
  if (scope === "worktree-cache") return "worktree cache";
  if (scope === "prune-worktree") return "stale worktree";
  if (scope === "build-cache") return "shared build cache";
  if (scope === "internal-refs") return "internal Git refs";
  if (scope === "agent-session-scratch") return "agent scratchpad";
  if (scope === "agent-repo-scratch") return "scratch build";
  if (scope === "agent-claude-target") return "build folder under .claude";
  return scope || "repository";
}
