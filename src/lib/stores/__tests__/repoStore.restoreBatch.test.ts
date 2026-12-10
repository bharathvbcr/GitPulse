/**
 * Persisted tab metadata snapshot + batched Rust reconciliation tests.
 *
 * Verifies:
 * 1. Frame-1 tab strip fidelity from cached `name`, `isBare`, and `commonDir`
 *    with zero upfront IPC calls for background tabs.
 * 2. Active-only critical boot path (`cmd_watch_repo` + `loadSnapshot` run
 *    only for the active tab).
 * 3. Post-boot `cmd_resolve_repos_batch` reconciling 100 parked tabs in one
 *    IPC call, surfacing canonical paths, `commonDir`, trust refusal, and
 *    missing checkouts without calling `cmd_watch_repo` or `loadSnapshot`.
 * 4. Safe alias deduplication without evicting active Git state.
 * 5. Backward compatibility with older persisted blobs lacking cached metadata.
 * 6. On-demand resolution, watch acquisition, and hydration in `activateTab`.
 */
import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import {
  memoryStorage,
  savePersistedWorkspace,
  STORAGE_KEY_WORKSPACE,
  WORKSPACE_VERSION,
  type StorageLike,
} from "../../repos/persist";
import type { BatchResolveEntry, OpenRepoTab } from "../../repos/storeTypes";
import { IpcError } from "../../ipc/invoke";

function makeStore(invoke: InvokeFn, storage: StorageLike = memoryStorage()) {
  return createRepoStore({
    invoke,
    storage,
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
  });
}

describe("persisted tab metadata snapshot with batched resolution", () => {
  it("renders cached names and worktree family stacks on frame 1 with zero background IPC", async () => {
    const storage = memoryStorage();
    const MAIN = "/code/devtools/GitPulse";
    const WT_A = "/code/devtools/GitPulse/.claude/worktrees/a";
    const WT_B = "/code/devtools/GitPulse/.claude/worktrees/b";
    const BARE = "/code/mirrors/core.git";
    const COMMON = "/code/devtools/GitPulse/.git";

    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        {
          path: MAIN,
          name: "GitPulse",
          commonDir: COMMON,
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
        },
        {
          path: WT_A,
          name: "a",
          commonDir: COMMON,
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
        },
        {
          path: WT_B,
          name: "b",
          commonDir: COMMON,
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
        },
        {
          path: BARE,
          name: "core.git",
          isBare: true,
          commonDir: BARE,
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
        },
      ],
      activePath: MAIN,
      recents: [MAIN],
      lastClosed: [],
    });

    const singleResolves: string[] = [];
    const watches: string[] = [];
    const statusReads: string[] = [];
    let frameOneTabs: OpenRepoTab[] | null = null;

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          singleResolves.push(path);
          return { path, name: path.split("/").pop(), is_bare: false, common_dir: COMMON } as never;
        case "cmd_watch_repo":
          watches.push(path);
          return path as never;
        case "cmd_get_status":
          statusReads.push(path);
          return [] as never;
        case "cmd_list_branches":
          return [{ name: "main", is_current: true, is_default: true, is_remote: false, tip_commit_id: "abc" }] as never;
        case "cmd_list_tags":
          return { tags: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
        default:
          return undefined as never;
      }
    };

    const store = makeStore(invoke, storage);
    const unsub = store.subscribe((state) => {
      if (!frameOneTabs && state.openTabs.length === 4) {
        frameOneTabs = state.openTabs;
      }
    });

    await store.restoreWorkspace();
    unsub();

    // Frame 1 rendered all 4 tabs with cached names, isBare, and worktree family stacks
    expect(frameOneTabs).not.toBeNull();
    expect(frameOneTabs!.map((t) => t.name)).toEqual(["GitPulse", "a", "b", "core.git"]);
    expect(frameOneTabs![3].isBare).toBe(true);
    expect(frameOneTabs![0].family).toBeTruthy();
    expect(frameOneTabs![1].family).toBe(frameOneTabs![0].family);
    expect(frameOneTabs![2].family).toBe(frameOneTabs![0].family);

    // Only the active tab ran cmd_resolve_repo, cmd_watch_repo, and loadSnapshot
    expect(singleResolves).toEqual([MAIN]);
    expect(watches).toEqual([MAIN]);
    expect(statusReads).toEqual([MAIN]);

    // Parked tabs never claim countsKnown until hydrated
    const after = get(store).openTabs;
    expect(after[0].countsKnown).toBe(true);
    for (const parked of after.slice(1)) {
      expect(parked.watch).toBe("parked");
      expect(parked.countsKnown).toBe(false);
      expect(parked.isLoading).toBe(false);
    }
  });

  it("reconciles 100 parked tabs in one batched IPC call, surfacing missing and untrusted tabs without watching or hydrating", async () => {
    const storage = memoryStorage();
    const total = 100;
    const tabs = Array.from({ length: total }, (_, i) => ({
      path: `/repos/r${i}`,
      pinned: false,
      viewTab: "work" as const,
      searchQuery: "",
      selectedBranch: null,
    }));
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs,
      activePath: "/repos/r0",
      recents: [],
      lastClosed: [],
    });

    const batchCalls: string[][] = [];
    const watches: string[] = [];
    const statusReads: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
        case "cmd_resolve_repos_batch": {
          const repoPaths = (args?.repoPaths as string[]) ?? [];
          batchCalls.push(repoPaths);
          return repoPaths.map((input_path): BatchResolveEntry => {
            if (input_path === "/repos/r10") {
              return {
                input_path,
                error: { kind: "unclassified", message: "Cannot access path", missing: true },
              };
            }
            if (input_path === "/repos/r20") {
              return {
                input_path,
                error: {
                  kind: "repository_trust_required",
                  message: "Repository requires trust approval",
                  missing: false,
                },
              };
            }
            return {
              input_path,
              resolved: {
                path: input_path,
                name: input_path.split("/").pop() ?? "repo",
                is_bare: input_path === "/repos/r30",
                common_dir: `${input_path}/.git`,
              },
            };
          }) as never;
        }
        case "cmd_watch_repo":
          watches.push(path);
          return path as never;
        case "cmd_get_status":
          statusReads.push(path);
          return [] as never;
        case "cmd_list_branches":
          return [] as never;
        case "cmd_list_tags":
          return { tags: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
        default:
          return undefined as never;
      }
    };

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();

    // Critical path finished with only active tab watched/read
    expect(watches).toEqual(["/repos/r0"]);
    expect(statusReads).toEqual(["/repos/r0"]);

    // Wait for scheduled post-boot batch reconciliation
    await store.reconcileParkedTabs();

    expect(batchCalls).toHaveLength(1);
    expect(batchCalls[0]).toHaveLength(total - 1);

    // No extra watches or snapshots were triggered by batch reconciliation
    expect(watches).toEqual(["/repos/r0"]);
    expect(statusReads).toEqual(["/repos/r0"]);

    const openTabs = get(store).openTabs;
    const missingTab = openTabs.find((t) => t.path === "/repos/r10")!;
    expect(missingTab.missing).toBe(true);
    expect(missingTab.countsKnown).toBe(false);

    const untrustedTab = openTabs.find((t) => t.path === "/repos/r20")!;
    expect(untrustedTab.trustRequired).toBe(true);
    expect(untrustedTab.missing).toBe(false);
    expect(untrustedTab.countsKnown).toBe(false);

    const bareTab = openTabs.find((t) => t.path === "/repos/r30")!;
    expect(bareTab.isBare).toBe(true);
    expect(bareTab.family).toBeTruthy();
    expect(bareTab.countsKnown).toBe(false);
  });

  it("deduplicates a parked alias onto an active canonical tab without evicting active Git state", async () => {
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        { path: "/real/repo", name: "repo", commonDir: "/real/repo/.git", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
        { path: "/symlink/repo", name: "repo", commonDir: "/real/repo/.git", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      ],
      activePath: "/real/repo",
      recents: [],
      lastClosed: [],
    });

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path: "/real/repo", name: "repo", is_bare: false, common_dir: "/real/repo/.git" } as never;
        case "cmd_resolve_repos_batch": {
          const repoPaths = (args?.repoPaths as string[]) ?? [];
          return repoPaths.map((input_path): BatchResolveEntry => ({
            input_path,
            resolved: { path: "/real/repo", name: "repo", is_bare: false, common_dir: "/real/repo/.git" },
          })) as never;
        }
        case "cmd_watch_repo":
          return path as never;
        case "cmd_get_status":
          return [{ path: "dirty.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 3, deletions: 1 }] as never;
        case "cmd_list_branches":
          return [{ name: "feat/wip", is_current: true, is_default: false, is_remote: false, tip_commit_id: "123" }] as never;
        case "cmd_list_tags":
          return { tags: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
        default:
          return undefined as never;
      }
    };

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();
    expect(get(store).statuses).toHaveLength(1);
    expect(get(store).currentBranch).toBe("feat/wip");

    await store.reconcileParkedTabs();

    // Alias tab was deduplicated while active tab's live Git state stayed intact
    expect(get(store).openTabs).toHaveLength(1);
    expect(get(store).openTabs[0].path).toBe("/real/repo");
    expect(get(store).statuses).toHaveLength(1);
    expect(get(store).statuses[0].path).toBe("dirty.ts");
    expect(get(store).currentBranch).toBe("feat/wip");
  });

  it("restores older v1 blobs lacking cached metadata and resolves parked tabs on demand when activated", async () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [
          { path: "/code/alpha", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
          { path: "/code/beta", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
        ],
        activePath: "/code/alpha",
        recents: ["/code/alpha", "/code/beta"],
        lastClosed: [],
      }),
    });

    const resolvedCalls: string[] = [];
    const watches: string[] = [];
    const statusReads: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          resolvedCalls.push(path);
          return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
        case "cmd_watch_repo":
          watches.push(path);
          return path as never;
        case "cmd_get_status":
          statusReads.push(path);
          return [] as never;
        case "cmd_list_branches":
          return [{ name: "main", is_current: true, is_default: true, is_remote: false, tip_commit_id: "abc" }] as never;
        case "cmd_list_tags":
          return { tags: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
        default:
          // Simulate batch command not yet run / unavailable so activateTab must resolve on demand
          return undefined as never;
      }
    };

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();

    // Beta restored with fallback display name and parked status
    const betaBefore = get(store).openTabs.find((t) => t.path === "/code/beta")!;
    expect(betaBefore.name).toBe("beta");
    expect(betaBefore.watch).toBe("parked");
    expect(betaBefore.countsKnown).toBe(false);
    expect(resolvedCalls).toEqual(["/code/alpha"]);

    // Activating beta resolves it on demand, acquires a watch slot, and loads fresh snapshot
    await store.activateTab(betaBefore.id);
    const betaAfter = get(store).openTabs.find((t) => t.path === "/code/beta")!;
    expect(resolvedCalls).toEqual(["/code/alpha", "/code/beta"]);
    expect(watches).toEqual(["/code/alpha", "/code/beta"]);
    expect(statusReads).toEqual(["/code/alpha", "/code/beta"]);
    expect(betaAfter.watch).toBe("watching");
    expect(betaAfter.countsKnown).toBe(true);
    expect(betaAfter.family).toBeTruthy();
  });

  it("handles trust refusal on active tab during restore without throwing", async () => {
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        { path: "/code/untrusted", name: "untrusted", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      ],
      activePath: "/code/untrusted",
      recents: [],
      lastClosed: [],
    });

    const watches: string[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_resolve_repo") {
        throw new IpcError("repository_trust_required", "Trust required");
      }
      if (cmd === "cmd_watch_repo") {
        watches.push(String(args?.repoPath ?? ""));
      }
      return undefined as never;
    };

    const store = makeStore(invoke, storage);
    await store.restoreWorkspace();
    expect(get(store).openTabs[0].trustRequired).toBe(true);
    expect(watches).toEqual([]);
  });
});
