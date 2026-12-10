import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { DEFAULT_FAN_OUT } from "../../async/pool";
import { runBootSequence } from "../../boot/bootSequence";
import { createHydrationController } from "../../repos/hydration";
import {
  memoryStorage,
  savePersistedWorkspace,
  STORAGE_KEY_WORKSPACE,
  WORKSPACE_VERSION,
  type StorageLike,
} from "../../repos/persist";
import { createSession } from "../../repos/projection";
import { createSessionBook } from "../../repos/sessionBook";
import { sameRepo } from "../../repos/paths";
import type { RepoSession } from "../../repos/storeTypes";
import { createRepoStore, type InvokeFn } from "../repoStore";

function deferred<T = void>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeFilter() {
  const store = writable({ searchQuery: "", selectedBranch: null as string | null });
  return {
    subscribe: store.subscribe,
    setSearch: (searchQuery: string) => store.update((s) => ({ ...s, searchQuery })),
    selectBranch: (selectedBranch: string | null) =>
      store.update((s) => ({ ...s, selectedBranch })),
    clear: () => store.set({ searchQuery: "", selectedBranch: null }),
  };
}

function defaultInvokeResponse(cmd: string, args?: Record<string, unknown>) {
  const path = String(args?.repoPath ?? "");
  switch (cmd) {
    case "cmd_resolve_repo":
      return {
        path,
        name: path.split("/").pop() ?? path,
        is_bare: false,
        common_dir: `${path}/.git`,
      };
    case "cmd_watch_repo":
      return path;
    case "cmd_unwatch_repo":
    case "cmd_note_tab_activated":
      return undefined;
    case "cmd_get_status":
    case "cmd_list_branches":
      return [];
    case "cmd_list_tags":
      return { tags: [], truncated: false };
    case "cmd_repo_operation":
      return null;
    case "cmd_stash_list":
      return { entries: [], truncated: false };
    case "cmd_branch_stats":
      return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false };
    case "cmd_last_fetch_at":
      return null;
    default:
      return undefined;
  }
}

function persistTabs(
  storage: StorageLike,
  paths: string[],
  activePath: string,
  droppedPaths: readonly string[] = [],
) {
  savePersistedWorkspace(
    storage,
    {
      version: WORKSPACE_VERSION,
      tabs: paths.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        terminalOpen: false,
        searchQuery: "",
        selectedBranch: null,
      })),
      activePath,
      recents: [],
      lastClosed: [],
    },
    droppedPaths,
  );
}

describe("bounded parallel frontend IPC orchestration", () => {
  it("resolves 24 saved tabs with concurrency bounded by DEFAULT_FAN_OUT and preserves exact persisted order", async () => {
    const paths = Array.from({ length: 24 }, (_, i) => `/work/repo-${String(i).padStart(2, "0")}`);
    const storage = memoryStorage();
    persistTabs(storage, paths, paths[12]);

    let inflight = 0;
    let peakInflight = 0;
    const gates = new Map<string, ReturnType<typeof deferred<void>>>();
    for (const p of paths) gates.set(p, deferred<void>());

    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_resolve_repo") {
        const path = String(args?.repoPath ?? "");
        inflight += 1;
        peakInflight = Math.max(peakInflight, inflight);
        await gates.get(path)!.promise;
        inflight -= 1;
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    const restoring = store.restoreWorkspace();

    // First wave must hit DEFAULT_FAN_OUT concurrently (fails if serial).
    await vi.waitFor(() => expect(inflight).toBe(DEFAULT_FAN_OUT));
    expect(peakInflight).toBe(DEFAULT_FAN_OUT);

    // Release in reverse order within waves so completion order differs from persisted order.
    for (let start = 0; start < paths.length; start += DEFAULT_FAN_OUT) {
      const wave = paths.slice(start, start + DEFAULT_FAN_OUT);
      await vi.waitFor(() => expect(inflight).toBeGreaterThan(0));
      for (const p of [...wave].reverse()) {
        gates.get(p)!.resolve();
      }
    }

    await restoring;
    expect(peakInflight).toBe(DEFAULT_FAN_OUT);
    expect(get(store).openTabs.map((t) => t.path)).toEqual(paths);
    expect(get(store).currentPath).toBe(paths[12]);
  });

  it("lets runBootSequence reach open-pending, recent-menu, and repo-changed-listen before background hydrations finish", async () => {
    const paths = ["/boot/bg-1", "/boot/active", "/boot/bg-2", "/boot/bg-3"];
    const storage = memoryStorage();
    persistTabs(storage, paths, "/boot/active");

    const bgGate = deferred<void>();
    const bgStarted = new Set<string>();
    const bgFinished = new Set<string>();

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_get_status" && path !== "/boot/active") {
        bgStarted.add(path);
        await bgGate.promise;
        bgFinished.add(path);
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    const log: string[] = [];
    await runBootSequence(
      {
        subscribeNativeShell: async () => {
          log.push("native-shell");
          return () => {};
        },
        takePendingOpen: async () => {
          log.push("pending-open");
          return "/boot/external";
        },
        restoreWorkspace: async () => {
          await store.restoreWorkspace();
          log.push("workspace-restore");
        },
        safeMode: async () => false,
        openRepo: async (p) => {
          log.push(`open-pending:${p}`);
        },
        syncRecentMenu: async () => {
          log.push("recent-menu");
        },
        handleRepoChanged: () => {},
        listenRepoChanged: async () => {
          log.push("repo-changed-listen");
          return () => {};
        },
        track: () => {},
        onError: (step, err) => {
          throw new Error(`unexpected boot error in ${step}: ${String(err)}`);
        },
      },
      [],
      {} as never,
    );

    // Boot finished all steps while background tabs are still blocked on bgGate.
    expect(log).toEqual([
      "native-shell",
      "pending-open",
      "workspace-restore",
      "open-pending:/boot/external",
      "recent-menu",
      "repo-changed-listen",
    ]);
    expect(get(store).currentPath).toBe("/boot/active");
    expect(bgFinished.size).toBe(0);

    // Background tabs started in parallel and complete once unblocked.
    await vi.waitFor(() => expect(bgStarted.size).toBe(3));
    bgGate.resolve();
    await vi.waitFor(() => expect(bgFinished.size).toBe(3));
  });

  it("runs openRepo watch acquisition and snapshot hydration concurrently after noteTabActivated while preserving onReady guards", async () => {
    const watchGate = deferred<void>();
    const events: string[] = [];
    let statusStartedWhileWatchPending = false;
    let watchResolved = false;

    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_note_tab_activated") {
        events.push("note-activated");
      } else if (cmd === "cmd_watch_repo") {
        events.push("watch-start");
        await watchGate.promise;
        watchResolved = true;
        events.push("watch-end");
      } else if (cmd === "cmd_get_status") {
        events.push("status-start");
        if (!watchResolved) statusStartedWhileWatchPending = true;
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    const onReady = vi.fn();
    const opening = store.openRepo("/repo/open-parallel", { onReady });

    // Hydration must start without waiting for cmd_watch_repo to resolve.
    await vi.waitFor(() => expect(statusStartedWhileWatchPending).toBe(true));
    expect(events.indexOf("note-activated")).toBeGreaterThanOrEqual(0);
    expect(events.indexOf("note-activated")).toBeLessThan(events.indexOf("status-start"));
    // onReady must wait until both watch and hydration settle.
    expect(onReady).not.toHaveBeenCalled();

    watchGate.resolve();
    expect(await opening).toBe(true);
    expect(onReady).toHaveBeenCalledTimes(1);
    expect(onReady).toHaveBeenCalledWith("/repo/open-parallel");
  });

  it("runs activateTab watch acquisition and snapshot hydration concurrently after noteTabActivated", async () => {
    const watchGate = deferred<void>();
    let gateAlpha = false;
    let watchResolved = false;
    let statusStartedWhileWatchPending = false;
    const events: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (gateAlpha && path === "/repo/alpha") {
        if (cmd === "cmd_note_tab_activated") {
          events.push("note-activated");
        } else if (cmd === "cmd_watch_repo") {
          events.push("watch-start");
          await watchGate.promise;
          watchResolved = true;
          events.push("watch-end");
        } else if (cmd === "cmd_get_status") {
          events.push("status-start");
          if (!watchResolved) statusStartedWhileWatchPending = true;
        }
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    await store.openRepo("/repo/alpha");
    const alphaId = get(store).activeTabId!;
    await store.openRepo("/repo/beta");

    // Force alpha to need hydration (stale/forced) and gate its watch call.
    gateAlpha = true;
    // Mark alpha stale by advancing past ACTIVATION_FRESH_MS via fake clock? Simpler:
    // use a date spy or activate with force=false after aging hydratedAt via Date.now.
    const realNow = Date.now();
    const nowSpy = vi.spyOn(Date, "now").mockReturnValue(realNow + 10_000);
    try {
      const activating = store.activateTab(alphaId);
      await vi.waitFor(() => expect(statusStartedWhileWatchPending).toBe(true));
      expect(events.indexOf("note-activated")).toBeGreaterThanOrEqual(0);
      expect(events.indexOf("note-activated")).toBeLessThan(events.indexOf("status-start"));

      watchGate.resolve();
      await activating;
    } finally {
      nowSpy.mockRestore();
    }
  });

  it("starts graph.loadGraph in parallel with hydration.hydrate during refresh for active all/branches facets", async () => {
    const statusGate = deferred<void>();
    let gateStatus = false;
    let statusResolved = false;
    let graphStartedWhileHydratePending = false;
    const loadGraphCalls: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      if (gateStatus && cmd === "cmd_get_status") {
        await statusGate.promise;
        statusResolved = true;
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: {
        showRepo: () => {},
        loadGraph: async (path) => {
          loadGraphCalls.push(path);
          if (gateStatus && !statusResolved) {
            graphStartedWhileHydratePending = true;
          }
        },
        evict: () => {},
      },
      filter: makeFilter(),
    });

    await store.openRepo("/repo/graph-parallel");
    loadGraphCalls.length = 0;

    gateStatus = true;
    const refreshing = store.refresh(undefined, "all");
    // graph.loadGraph must start without waiting for hydration.hydrate to settle.
    await vi.waitFor(() => expect(graphStartedWhileHydratePending).toBe(true));
    expect(loadGraphCalls).toEqual(["/repo/graph-parallel"]);

    statusGate.resolve();
    await refreshing;

    // Status-only facet must NOT trigger loadGraph.
    loadGraphCalls.length = 0;
    gateStatus = false;
    await store.refresh(undefined, "status");
    expect(loadGraphCalls).toEqual([]);
  });

  it("runs learnFamily in parallel with loadSnapshot in hydrateFacet and guards against stale snapshotRuns", async () => {
    const resolveGate = deferred<void>();
    let resolveFinished = false;
    let statusStartedWhileResolvePending = false;

    const sessionBook = createSessionBook((a, b) =>
      sameRepo(a, b, { caseInsensitive: false }),
    );
    const id = "/repo/family-parallel";
    let session: RepoSession = createSession({ id, path: id, pinned: false });
    sessionBook.familyUnknown.add(id);

    let resolveCount = 0;
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_resolve_repo") {
        resolveCount += 1;
        if (resolveCount === 1) {
          await resolveGate.promise;
          resolveFinished = true;
          return {
            path: id,
            name: "stale-name",
            is_bare: true,
            common_dir: "/stale/.git",
          } as never;
        }
        return {
          path: id,
          name: "fresh-name",
          is_bare: false,
          common_dir: "/fresh/.git",
        } as never;
      }
      if (cmd === "cmd_get_status") {
        if (!resolveFinished) statusStartedWhileResolvePending = true;
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const hydration = createHydrationController({
      invoke,
      sessionById: (lookupId) => (lookupId === id ? session : undefined),
      applyToSession: (lookupId, generation, patchOrFn) => {
        if (lookupId !== id || session.generation !== generation) return false;
        const patch = typeof patchOrFn === "function" ? patchOrFn(session) : patchOrFn;
        session = { ...session, ...patch };
        return true;
      },
      sessionBook,
      onContentRevision: () => {},
    });

    const firstRun = hydration.hydrateFacet(id, id, session.generation, "all");
    // Snapshot load must start without waiting for learnFamily's cmd_resolve_repo.
    await vi.waitFor(() => expect(statusStartedWhileResolvePending).toBe(true));

    // Start a second hydrateFacet run to supersede run 1 before run 1's learnFamily settles.
    const secondRun = hydration.hydrateFacet(id, id, session.generation, "all");
    await secondRun;

    // Now let run 1's learnFamily settle: snapshotRuns guard must reject the stale patch.
    resolveGate.resolve();
    await firstRun;
    expect(session.commonDir).toBeNull();
    expect(session.isBare).toBe(false);
    expect(sessionBook.familyUnknown.has(id)).toBe(true);
  });

  it("cancels detached background restore tasks when a newer restoreWorkspace starts", async () => {
    const paths = Array.from({ length: 8 }, (_, i) => `/epoch/r-${i}`);
    const storage = memoryStorage();
    persistTabs(storage, paths, paths[0]);

    const firstBgWatchGate = deferred<void>();
    let gateBgWatches = true;
    const hydratedAfterSecondRestore: string[] = [];
    let secondRestoreStarted = false;

    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_watch_repo" && gateBgWatches && path !== paths[0]) {
        await firstBgWatchGate.promise;
      }
      if (cmd === "cmd_get_status" && secondRestoreStarted && path.startsWith("/epoch/r-")) {
        hydratedAfterSecondRestore.push(path);
      }
      return defaultInvokeResponse(cmd, args) as never;
    };

    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: makeFilter(),
    });

    await store.restoreWorkspace();

    // Replace persisted workspace with a single new tab and restore again while
    // the first restore's background pool is still blocked on firstBgWatchGate.
    storage.setItem(
      STORAGE_KEY_WORKSPACE,
      JSON.stringify({
        version: WORKSPACE_VERSION,
        tabs: [
          {
            path: "/epoch/new-only",
            pinned: false,
            viewTab: "work",
            terminalOpen: false,
            searchQuery: "",
            selectedBranch: null,
          },
        ],
        activePath: "/epoch/new-only",
        recents: [],
        lastClosed: [],
      }),
    );
    gateBgWatches = false;
    secondRestoreStarted = true;
    await store.restoreWorkspace();

    // Release the first restore's blocked background watches.
    firstBgWatchGate.resolve();
    await new Promise((r) => setTimeout(r, 15));

    // None of the stale first-restore background tabs may hydrate after the second restore.
    expect(hydratedAfterSecondRestore).toEqual([]);
    expect(get(store).openTabs.map((t) => t.path)).toEqual(["/epoch/new-only"]);
  });
});
