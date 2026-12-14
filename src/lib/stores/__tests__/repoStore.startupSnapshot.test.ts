import { afterEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { IpcError } from "../../ipc/invoke";
import {
  MAX_PERSISTED_SUMMARY_BYTES,
  STORAGE_KEY_WORKSPACE,
  WORKSPACE_VERSION,
  loadPersistedWorkspace,
  memoryStorage,
  savePersistedWorkspace,
  type PersistedTabSummary,
  type StorageLike,
} from "../../repos/persist";
import { cancelPrompt } from "../modalStore";

function deferred<T = void>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeDeps(invoke: InvokeFn, storage: StorageLike) {
  return {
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
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  };
}

function makeSummary(
  path: string,
  overrides: Partial<PersistedTabSummary> = {},
): PersistedTabSummary {
  return {
    path,
    name: path.split("/").pop() ?? path,
    commonDir: `${path}/.git`,
    isBare: false,
    currentBranch: "main",
    changedCount: 3,
    conflictedCount: 1,
    sync: { ahead: 2, behind: 1 },
    fetchedAt: 1_700_000_000_000,
    ...overrides,
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  cancelPrompt();
});

describe("persistent startup snapshot cache & deferred reconcile", () => {
  it("persists additive startup summaries without bumping WORKSPACE_VERSION and enforces byte budget + quota fallback", () => {
    const storage = memoryStorage();
    const tabs = Array.from({ length: 200 }, (_, i) => ({
      path: `/code/workspace/repo-${i}-${"x".repeat(60)}`,
      pinned: i === 0,
      viewTab: "work" as const,
      searchQuery: "",
      selectedBranch: null,
      summary: makeSummary(`/code/workspace/repo-${i}-${"x".repeat(60)}`, {
        currentBranch: `feature/branch-${i}-${"b".repeat(80)}`,
      }),
    }));

    expect(
      savePersistedWorkspace(storage, {
        version: WORKSPACE_VERSION,
        tabs,
        activePath: tabs[150].path,
        recents: [],
        lastClosed: [],
      }),
    ).toBe(true);

    const raw = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE)!) as {
      version: number;
      tabs: Array<{ path: string; summary?: PersistedTabSummary }>;
    };
    expect(raw.version).toBe(1);
    const totalSummaryBytes = raw.tabs.reduce(
      (sum, tab) => sum + (tab.summary ? JSON.stringify(tab.summary).length : 0),
      0,
    );
    expect(totalSummaryBytes).toBeLessThanOrEqual(MAX_PERSISTED_SUMMARY_BYTES);
    // Active tab is prioritized within the summary budget.
    expect(raw.tabs[150].summary).toBeDefined();

    // Round-trip through loader preserves sanitized summaries.
    const loaded = loadPersistedWorkspace(storage, { caseInsensitive: true });
    expect(loaded.tabs[150].summary?.currentBranch).toBe(tabs[150].summary.currentBranch);

    // Quota fallback: if setItem throws when summaries are present, retry without summaries.
    const writes: string[] = [];
    const quotaStorage: StorageLike = {
      getItem: () => null,
      setItem: (key, value) => {
        writes.push(key);
        if (key === STORAGE_KEY_WORKSPACE && value.includes('"summary"')) {
          throw new Error("QuotaExceededError");
        }
      },
      removeItem: () => {},
    };
    expect(
      savePersistedWorkspace(quotaStorage, {
        version: WORKSPACE_VERSION,
        tabs: [tabs[0]],
        activePath: tabs[0].path,
        recents: [],
        lastClosed: [],
      }),
    ).toBe(true);
    expect(writes.filter((k) => k === STORAGE_KEY_WORKSPACE)).toHaveLength(2);
  });

  it("renders all tabs and cached badge summaries synchronously before any cmd_resolve_repo completes", async () => {
    const storage = memoryStorage();
    const paths = ["/code/alpha", "/code/beta", "/code/gamma"];
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: paths.map((path, idx) => ({
        path,
        pinned: idx === 0,
        viewTab: "work" as const,
        searchQuery: "",
        selectedBranch: null,
        summary: makeSummary(path, {
          currentBranch: `branch-${idx}`,
          changedCount: idx + 1,
          conflictedCount: idx === 1 ? 2 : 0,
          sync: { ahead: idx, behind: idx + 1 },
          fetchedAt: 1_700_000_000_000 + idx,
        }),
      })),
      activePath: "/code/beta",
      recents: [],
      lastClosed: [],
    });

    const resolveGate = deferred<void>();
    const calls: Array<{ cmd: string; path: string }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      calls.push({ cmd, path });
      if (cmd === "cmd_resolve_repo") {
        await resolveGate.promise;
        return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
      }
      if (cmd === "cmd_get_status") return [] as never;
      if (cmd === "cmd_list_branches") {
        return [{ name: "live-main", is_current: true, is_default: true, ahead_count: 0, behind_count: 0 }] as never;
      }
      if (cmd === "cmd_list_tags") return { tags: [], truncated: false } as never;
      if (cmd === "cmd_stash_list") return { entries: [], truncated: false } as never;
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "live-main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
      }
      if (cmd === "cmd_repo_operation") return null as never;
      if (cmd === "cmd_last_fetch_at") return 1_700_000_999_000 as never;
      return undefined as never;
    };

    const store = createRepoStore(makeDeps(invoke, storage));
    const restoring = store.restoreWorkspace();

    // Immediately — before cmd_resolve_repo resolves — all 3 tabs and their
    // cached summaries are already painted on the strip.
    const initial = get(store);
    expect(initial.openTabs.map((t) => t.path)).toEqual(paths);
    expect(initial.currentPath).toBe("/code/beta");
    expect(initial.openTabs[0].currentBranch).toBe("branch-0");
    expect(initial.openTabs[0].changedCount).toBe(1);
    expect(initial.openTabs[0].countsKnown).toBe(true);
    expect(initial.openTabs[1].currentBranch).toBe("branch-1");
    expect(initial.openTabs[1].changedCount).toBe(2);
    expect(initial.openTabs[1].conflictedCount).toBe(2);
    expect(initial.openTabs[1].sync).toEqual({ ahead: 1, behind: 2 });

    // Only the active tab (/code/beta) issued cmd_resolve_repo during startup.
    expect(calls.filter((c) => c.cmd === "cmd_resolve_repo").map((c) => c.path)).toEqual([
      "/code/beta",
    ]);

    resolveGate.resolve();
    await restoring;

    // Active tab live hydration overwrote stale cached counts and branch.
    const afterRestore = get(store);
    const activeTab = afterRestore.openTabs.find((t) => t.path === "/code/beta")!;
    expect(activeTab.currentBranch).toBe("live-main");
    expect(activeTab.changedCount).toBe(0);
    expect(activeTab.conflictedCount).toBe(0);

    // Background tabs did NOT run eager full hydration or cmd_branch_stats during startup.
    const bgFullCalls = calls.filter(
      (c) =>
        c.path !== "/code/beta" &&
        (c.cmd === "cmd_list_branches" ||
          c.cmd === "cmd_branch_stats" ||
          c.cmd === "cmd_list_tags" ||
          c.cmd === "cmd_stash_list"),
    );
    expect(bgFullCalls).toHaveLength(0);
  });

  it("cancels queued idle revalidation and runs live resolve + full hydration when user activates a cached background tab", async () => {
    vi.useFakeTimers();
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        {
          path: "/code/active",
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
          summary: makeSummary("/code/active", { currentBranch: "old-active" }),
        },
        {
          path: "/code/bg",
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
          summary: makeSummary("/code/bg", { currentBranch: "old-bg", changedCount: 4 }),
        },
      ],
      activePath: "/code/active",
      recents: [],
      lastClosed: [],
    });

    const calls: Array<{ cmd: string; path: string }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      calls.push({ cmd, path });
      if (cmd === "cmd_resolve_repo") {
        return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
      }
      if (cmd === "cmd_get_status") return [] as never;
      if (cmd === "cmd_list_branches") {
        return [{ name: "fresh-bg", is_current: true, is_default: true, ahead_count: 0, behind_count: 0 }] as never;
      }
      if (cmd === "cmd_list_tags") return { tags: [], truncated: false } as never;
      if (cmd === "cmd_stash_list") return { entries: [], truncated: false } as never;
      if (cmd === "cmd_branch_stats") {
        return { compared_to: "fresh-bg", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
      }
      if (cmd === "cmd_repo_operation") return null as never;
      if (cmd === "cmd_last_fetch_at") return null as never;
      return undefined as never;
    };

    const store = createRepoStore(makeDeps(invoke, storage));
    await store.restoreWorkspace();

    // Before idle timer fires, /code/bg has not resolved yet.
    expect(calls.filter((c) => c.path === "/code/bg")).toHaveLength(0);

    const bgTab = get(store).openTabs.find((t) => t.path === "/code/bg")!;
    await store.activateTab(bgTab.id);

    // Activating /code/bg resolved it, watched it, and ran full live hydration.
    expect(calls.some((c) => c.cmd === "cmd_resolve_repo" && c.path === "/code/bg")).toBe(true);
    expect(calls.some((c) => c.cmd === "cmd_watch_repo" && c.path === "/code/bg")).toBe(true);
    expect(calls.some((c) => c.cmd === "cmd_list_branches" && c.path === "/code/bg")).toBe(true);
    const updatedBg = get(store).openTabs.find((t) => t.path === "/code/bg")!;
    expect(updatedBg.currentBranch).toBe("fresh-bg");
    expect(updatedBg.changedCount).toBe(0);

    // Advancing timers must not trigger a duplicate idle resolve for /code/bg.
    const resolvesBeforeIdle = calls.filter(
      (c) => c.cmd === "cmd_resolve_repo" && c.path === "/code/bg",
    ).length;
    await vi.advanceTimersByTimeAsync(500);
    const resolvesAfterIdle = calls.filter(
      (c) => c.cmd === "cmd_resolve_repo" && c.path === "/code/bg",
    ).length;
    expect(resolvesAfterIdle).toBe(resolvesBeforeIdle);
  });

  it("clears cached summary fields when live revalidation reports a missing path or refused trust", async () => {
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: [
        {
          path: "/code/revoked",
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
          summary: makeSummary("/code/revoked", {
            currentBranch: "secret-branch",
            changedCount: 7,
            conflictedCount: 2,
          }),
        },
        {
          path: "/code/deleted",
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
          summary: makeSummary("/code/deleted", {
            currentBranch: "gone-branch",
            changedCount: 5,
            conflictedCount: 1,
          }),
        },
      ],
      activePath: "/code/revoked",
      recents: [],
      lastClosed: [],
    });

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_resolve_repo") {
        if (path === "/code/revoked") {
          throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: approval required");
        }
        throw new Error("Repository path does not exist");
      }
      throw new Error(`unexpected ${cmd}`);
    };

    const store = createRepoStore(makeDeps(invoke, storage));
    await store.restoreWorkspace();

    // Active tab (/code/revoked) failed trust: cached fields must be cleared.
    const revoked = get(store).openTabs.find((t) => t.path === "/code/revoked")!;
    expect(revoked.trustRequired).toBe(true);
    expect(revoked.currentBranch).toBeNull();
    expect(revoked.family).toBeNull();
    expect(revoked.changedCount).toBe(0);
    expect(revoked.conflictedCount).toBe(0);
    expect(revoked.countsKnown).toBe(false);
    expect(revoked.sync).toBeNull();

    // Wait for background idle revalidation on /code/deleted: cached fields must be cleared too.
    await vi.waitFor(() => {
      const deleted = get(store).openTabs.find((t) => t.path === "/code/deleted")!;
      expect(deleted.error).toBeTruthy();
      expect(deleted.trustRequired).toBe(false);
      expect(deleted.currentBranch).toBeNull();
      expect(deleted.family).toBeNull();
      expect(deleted.changedCount).toBe(0);
      expect(deleted.conflictedCount).toBe(0);
      expect(deleted.countsKnown).toBe(false);
    });
  });

  it("hydrates branches when activating a background tab whose idle status revalidation ran after an earlier openRepo + restoreWorkspace", async () => {
    const storage = memoryStorage();
    let betaBranchesCalls = 0;
    const invoke = (async (cmd: string, args?: Record<string, unknown>) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_resolve_repo") {
        return { path, name: path.split("/").pop()!, is_bare: false, common_dir: `${path}/.git` };
      }
      if (cmd === "cmd_list_branches") {
        if (path === "/code/beta") betaBranchesCalls += 1;
        return [
          {
            name: "main",
            is_current: true,
            is_remote: false,
            ahead_count: 0,
            behind_count: 0,
            tip_commit_id: "111",
          },
          {
            name: path === "/code/beta" ? "fix/beta-only" : "feat/alpha-only",
            is_current: false,
            is_remote: false,
            ahead_count: 0,
            behind_count: 0,
            tip_commit_id: "222",
          },
        ];
      }
      if (cmd === "cmd_get_status") {
        return [{ path: `${path}/file.ts`, status_code: "M", is_staged: false, is_conflicted: false }];
      }
      if (cmd === "cmd_list_tags") return { tags: [], truncated: false };
      if (cmd === "cmd_repo_operation") return null;
      if (cmd === "cmd_stash_list") return { entries: [], truncated: false };
      if (cmd === "cmd_last_fetch_at") return null;
      if (cmd === "cmd_branch_stats") {
        return { updates: [], capped: false, compute_failures: 0, compared_to: "main" };
      }
      if (cmd === "cmd_watch_repo" || cmd === "cmd_unwatch_repo" || cmd === "cmd_note_tab_activated") {
        return null;
      }
      throw new Error(`unexpected ${cmd}`);
    }) as InvokeFn;

    const store = createRepoStore(makeDeps(invoke, storage));
    await store.openRepo("/code/alpha", { activate: true });
    await store.openRepo("/code/beta", { activate: false });
    expect(betaBranchesCalls).toBe(1);

    // Simulates boot-time restoreWorkspace() running after tabs were already
    // opened and persisted: prior hydratedAt timestamps must be cleared so
    // background status-only revalidation does not trick activateTab() into
    // skipping full branch hydration.
    betaBranchesCalls = 0;
    await store.restoreWorkspace();

    await vi.waitFor(() => {
      const betaTab = get(store).openTabs.find((t) => t.path === "/code/beta")!;
      expect(betaTab.watch).toBe("watching");
      expect(betaTab.changedCount).toBe(1);
    });
    expect(betaBranchesCalls).toBe(0);

    const betaTab = get(store).openTabs.find((t) => t.path === "/code/beta")!;
    await store.activateTab(betaTab.id);

    expect(betaBranchesCalls).toBe(1);
    expect(get(store).branches.map((b) => b.name)).toContain("fix/beta-only");
  });
});
