import { describe, expect, it } from "vitest";
import { anyScopeOn, cloneBudgetOf, privateBytesTotal, scopeLabel, scopesOf } from "./reclaimConfig";

describe("reclaim config helpers", () => {
  it("reads a missing scopes and clone_budget as the backend defaults", () => {
    expect(scopesOf({})).toEqual({ worktree_caches: true, per_tree_vetoes: false, prune_worktrees: false, worktree_idle_days: 7, agent_scratch_builds: true, agent_scratch_days: 7, shared_build_caches: true, build_cache_max_bytes: 4 * 1024 ** 3, prune_internal_refs: true, internal_ref_retention_days: 7, max_proposals_per_branch: 20, max_backup_refs_per_repo: 50 });
    expect(cloneBudgetOf({})).toEqual({ max_target_clones: 0, max_private_bytes: 50 * 1024 ** 3 });
  });
  it("keeps what is present and fills only what is missing", () => {
    const s = scopesOf({ scopes: { worktree_caches: false, per_tree_vetoes: false, prune_worktrees: false, worktree_idle_days: 30, agent_scratch_builds: false, agent_scratch_days: 7, shared_build_caches: false, build_cache_max_bytes: 2 * 1024 ** 3, prune_internal_refs: false } });
    expect(s.worktree_caches).toBe(false);
    expect(s.agent_scratch_builds).toBe(false);
    expect(s.shared_build_caches).toBe(false);
    expect(s.build_cache_max_bytes).toBe(2 * 1024 ** 3);
    expect(s.prune_internal_refs).toBe(false);
    expect(s.worktree_idle_days).toBe(30);
    expect(cloneBudgetOf({ clone_budget: { max_target_clones: 0, max_private_bytes: 5 } })).toEqual({ max_target_clones: 0, max_private_bytes: 5 });
  });
  it("does not hand out the shared default object", () => {
    const a = scopesOf({}); a.prune_worktrees = true; a.worktree_caches = false;
    expect(scopesOf({}).prune_worktrees).toBe(false);
    expect(scopesOf({}).worktree_caches).toBe(true);
  });
  it("reads an omitted agent_scratch_builds, shared_build_caches or prune_internal_refs as on and an explicit false as off", () => {
    const wire = { worktree_caches: false, per_tree_vetoes: false, prune_worktrees: false, worktree_idle_days: 7 };
    expect(scopesOf({ scopes: wire }).agent_scratch_builds).toBe(true);
    expect(scopesOf({ scopes: { ...wire, agent_scratch_builds: false } }).agent_scratch_builds).toBe(false);
    expect(scopesOf({ scopes: wire }).shared_build_caches).toBe(true);
    expect(scopesOf({ scopes: { ...wire, shared_build_caches: false } }).shared_build_caches).toBe(false);
    expect(scopesOf({ scopes: wire }).prune_internal_refs).toBe(true);
    expect(scopesOf({ scopes: { ...wire, prune_internal_refs: false } }).prune_internal_refs).toBe(false);
  });
  it("anyScopeOn ignores the idle-days and byte-cap settings", () => {
    // Retired by owner decision: the defaults are no longer all off, so the
    // default set counts as on and "all off" is spelled out.
    const allOff = { ...scopesOf({}), worktree_caches: false, agent_scratch_builds: false, shared_build_caches: false, prune_internal_refs: false };
    expect(anyScopeOn(scopesOf({}))).toBe(true);
    expect(anyScopeOn(allOff)).toBe(false);
    expect(anyScopeOn({ ...allOff, worktree_idle_days: 90 })).toBe(false);
    expect(anyScopeOn({ ...allOff, per_tree_vetoes: true })).toBe(true);
    expect(anyScopeOn({ ...allOff, agent_scratch_days: 90 })).toBe(false);
    expect(anyScopeOn({ ...allOff, agent_scratch_builds: true })).toBe(true);
    expect(anyScopeOn({ ...allOff, worktree_caches: true })).toBe(true);
    expect(anyScopeOn({ ...allOff, build_cache_max_bytes: 1024 })).toBe(false);
    expect(anyScopeOn({ ...allOff, shared_build_caches: true })).toBe(true);
    expect(anyScopeOn({ ...allOff, internal_ref_retention_days: 30 })).toBe(false);
    expect(anyScopeOn({ ...allOff, prune_internal_refs: true })).toBe(true);
  });
  it("sums only the sized worktrees and counts them", () => {
    expect(privateBytesTotal([{ private_bytes: 10 }, {}, { private_bytes: 5 }])).toEqual({ total: 15, sized: 2 });
    expect(privateBytesTotal([])).toEqual({ total: 0, sized: 0 });
  });
  it("labels scopes, falling back to repository", () => {
    expect(scopeLabel("worktree-cache")).toBe("worktree cache");
    expect(scopeLabel("prune-worktree")).toBe("stale worktree");
    expect(scopeLabel("build-cache")).toBe("shared build cache");
    expect(scopeLabel("internal-refs")).toBe("internal Git refs");
    expect(scopeLabel("agent-session-scratch")).toBe("agent scratchpad");
    expect(scopeLabel("agent-repo-scratch")).toBe("scratch build");
    expect(scopeLabel("agent-claude-target")).toBe("build folder under .claude");
    expect(scopeLabel("repository")).toBe("repository");
    expect(scopeLabel("")).toBe("repository");
  });
});
