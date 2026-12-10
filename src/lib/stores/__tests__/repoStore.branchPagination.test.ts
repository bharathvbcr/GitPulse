import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createRepoStore } from "../repoStore";
import type { BranchCounts, BranchInfo, BranchPage } from "../../branches/types";
import type { InvokeFn } from "../graphStore";

function makeBranch(name: string, isRemote: boolean, remoteName: string | null = null): BranchInfo {
  return {
    name,
    is_current: !isRemote && name === "main",
    is_remote: isRemote,
    remote_name: remoteName,
    tip_commit_id: `oid-${name}`,
    ahead_count: 0,
    behind_count: 0,
    upstream: null,
    is_default: !isRemote && name === "main",
    is_gone: false,
    last_commit_timestamp: Math.floor(Date.now() / 1000) - 60,
    last_author: "Ada",
    last_summary: `commit for ${name}`,
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    compared_to: "main",
  };
}

function create533Harness() {
  const localBranches = [makeBranch("main", false), makeBranch("feat/local", false)];
  const remoteBranches = Array.from({ length: 533 }, (_, i) =>
    makeBranch(`origin/branch-${String(i + 1).padStart(3, "0")}`, true, "origin"),
  );
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];

  const invoke: InvokeFn = (async (cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    switch (cmd) {
      case "cmd_resolve_repo":
        return { path: "/repo/large", name: "large", is_bare: false, common_dir: "/repo/large/.git" };
      case "cmd_get_status":
        return [];
      case "cmd_list_tags":
        return { tags: [], truncated: false };
      case "cmd_repo_operation":
        return null;
      case "cmd_stash_list":
        return { entries: [], truncated: false };
      case "cmd_last_fetch_at":
        return null;
      case "cmd_branch_stats":
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      case "cmd_count_branches": {
        const counts: BranchCounts = {
          local_total: localBranches.length,
          remote_total: remoteBranches.length,
          remote_totals_by_remote: { origin: remoteBranches.length },
          ref_generation: "gen-533",
        };
        return counts;
      }
      case "cmd_list_branches": {
        const scope = (args?.scope as string | undefined) ?? "all";
        const remote = args?.remote as string | undefined;
        const offset = (args?.offset as number | undefined) ?? 0;
        const limit = args?.limit as number | undefined;
        const query = ((args?.query as string | undefined) ?? "").trim().toLowerCase();

        let pool: BranchInfo[] =
          scope === "local"
            ? localBranches
            : scope === "remote"
              ? remoteBranches.filter((b) => !remote || b.remote_name === remote)
              : [...localBranches, ...remoteBranches];

        if (query) {
          pool = pool.filter((b) => b.name.toLowerCase().includes(query));
        }

        const total = pool.length;
        const end = limit !== undefined ? Math.min(total, offset + limit) : total;
        const page: BranchPage = {
          branches: pool.slice(offset, end),
          total,
          has_more: end < total,
          next_offset: end < total ? end : null,
          ref_generation: "gen-533",
        };
        return page;
      }
      default:
        return null;
    }
  }) as InvokeFn;

  const store = createRepoStore({
    invoke,
    storage: null,
    graph: {
      showRepo: vi.fn(),
      loadGraph: vi.fn().mockResolvedValue(undefined),
      evict: vi.fn(),
    },
  });

  return { store, calls, localBranches, remoteBranches };
}

describe("repoStore paginated remote branches (533 remotes)", () => {
  it("hydrates exact counts (533) while bounding initial remote rows to 50", async () => {
    const { store, calls } = create533Harness();
    await store.openRepo("/repo/large");

    const state = get(store);
    expect(state.branchCounts).toEqual({
      local_total: 2,
      remote_total: 533,
      remote_totals_by_remote: { origin: 533 },
      ref_generation: "gen-533",
    });

    const localLoaded = state.branches.filter((b) => !b.is_remote);
    const remoteLoaded = state.branches.filter((b) => b.is_remote);
    expect(localLoaded).toHaveLength(2);
    expect(remoteLoaded).toHaveLength(50);

    expect(state.remoteBranchPagination.origin).toEqual({
      loadedCount: 50,
      totalCount: 533,
      hasMore: true,
      nextOffset: 50,
      loadingMore: false,
      error: null,
    });

    expect(calls.some((c) => c.cmd === "cmd_count_branches")).toBe(true);
    expect(
      calls.some(
        (c) =>
          c.cmd === "cmd_list_branches" &&
          c.args?.scope === "remote" &&
          c.args?.remote === "origin" &&
          c.args?.offset === 0 &&
          c.args?.limit === 50,
      ),
    ).toBe(true);
  });

  it("loads subsequent pages and all 533 remote branches without duplicates", async () => {
    const { store } = create533Harness();
    await store.openRepo("/repo/large");

    // Load next 50 (50 -> 100)
    await store.loadMoreRemoteBranches("origin");
    let state = get(store);
    expect(state.branches.filter((b) => b.is_remote)).toHaveLength(100);
    expect(state.remoteBranchPagination.origin).toMatchObject({
      loadedCount: 100,
      totalCount: 533,
      hasMore: true,
      nextOffset: 100,
      loadingMore: false,
      error: null,
    });

    // Load all remaining (100 -> 533)
    await store.loadAllRemoteBranches("origin");
    state = get(store);
    const remotes = state.branches.filter((b) => b.is_remote);
    expect(remotes).toHaveLength(533);
    expect(new Set(remotes.map((b) => b.name)).size).toBe(533);
    expect(state.remoteBranchPagination.origin).toEqual({
      loadedCount: 533,
      totalCount: 533,
      hasMore: false,
      nextOffset: null,
      loadingMore: false,
      error: null,
    });
  });

  it("queries backend for branch 533 while sidebar holds only 50 remote rows", async () => {
    const { store, calls } = create533Harness();
    await store.openRepo("/repo/large");

    // Only 50 remote branches are in memory initially.
    expect(get(store).branches.some((b) => b.name === "origin/branch-533")).toBe(false);

    const page = await store.searchBranches("branch-533", { scope: "all", limit: 200 });
    expect(page.total).toBe(1);
    expect(page.branches).toHaveLength(1);
    expect(page.branches[0].name).toBe("origin/branch-533");
    expect(
      calls.some(
        (c) => c.cmd === "cmd_list_branches" && c.args?.query === "branch-533",
      ),
    ).toBe(true);
  });
});
