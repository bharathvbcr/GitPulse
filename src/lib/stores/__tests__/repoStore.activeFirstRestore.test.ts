import { afterEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { IpcError } from "../../ipc/invoke";
import { createRepoStore, type InvokeFn } from "../repoStore";
import {
  memoryStorage,
  savePersistedWorkspace,
  WORKSPACE_VERSION,
  type PersistedTab,
} from "../../repos/persist";
import { WATCH_POOL_SIZE } from "../../repos/watchPool";
import { DEFAULT_FAN_OUT } from "../../async/pool";
import { cancelPrompt, completePrompt, promptState } from "../modalStore";
import { summarizeWorkspace } from "../../repos/wipSummary";
import { toWipInput } from "../../repos/facts";

interface Deferred<T = void> {
  promise: Promise<T>;
  resolve(value: T): void;
  reject(err: unknown): void;
}

function deferred<T = void>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function persistedWorkspace(
  tabs: PersistedTab[],
  activePath: string,
  extra: {
    collapsedGroups?: string[];
    groupColors?: Array<{ group: string; color: "blue" | "teal" | "violet" }>;
  } = {},
) {
  const storage = memoryStorage();
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    epoch: 1,
    tabs,
    activePath,
    recents: tabs.map((t) => t.path),
    lastClosed: [],
    collapsedGroups: extra.collapsedGroups ?? [],
    groupColors: extra.groupColors ?? [],
  });
  return storage;
}

function makeBackend(
  overrides: Partial<Record<string, (args?: Record<string, unknown>) => Promise<unknown>>> = {},
) {
  const calls: Array<{ cmd: string; repoPath: string }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    const repoPath = String(args?.repoPath ?? "");
    calls.push({ cmd, repoPath });
    if (overrides[cmd]) return overrides[cmd]!(args) as never;
    switch (cmd) {
      case "cmd_resolve_repo":
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        } as never;
      case "cmd_watch_repo":
        return repoPath as never;
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return undefined as never;
      case "cmd_get_status":
        return [] as never;
      case "cmd_list_branches":
        return [
          {
            name: "main",
            is_current: true,
            is_default: true,
            is_remote: false,
            tip_commit_id: "abc123",
          },
        ] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_last_fetch_at":
        return null as never;
      case "cmd_branch_stats":
        return {
          compared_to: "main",
          updates: [],
          computed: 0,
          cached: 0,
          capped: false,
          compute_failures: 0,
        } as never;
      default:
        return undefined as never;
    }
  };
  return { invoke, calls };
}

function makeStore(
  invoke: InvokeFn,
  storage = memoryStorage(),
  graphOverride?: {
    showRepo?: (path: string | null) => void;
    loadGraph?: (path: string, query?: string, revision?: string | null) => Promise<void>;
    evict?: (path: string) => void;
  },
) {
  return createRepoStore({
    invoke,
    storage,
    caseInsensitive: false,
    graph: {
      showRepo: graphOverride?.showRepo ?? (() => {}),
      loadGraph: graphOverride?.loadGraph ?? (async () => {}),
      evict: graphOverride?.evict ?? (() => {}),
    },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });
}

afterEach(() => {
  cancelPrompt();
  vi.restoreAllMocks();
});

describe("active-first restoreWorkspace", () => {
  it.each([1, 12, 24])(
    "issues only 1 cmd_resolve_repo and 1 cmd_watch_repo for %i saved tabs",
    async (count) => {
      const tabs: PersistedTab[] = Array.from({ length: count }, (_, i) => ({
        path: `/work/grp${i % 3}/repo-${i}`,
        pinned: i === 0,
        group: i % 2 === 0 ? "core" : "side",
        color: i === 1 ? "blue" : undefined,
        viewTab: i === Math.floor(count / 2) ? "history" : "work",
        searchQuery: i === 0 ? "fix" : "",
        selectedBranch: null,
      }));
      const activePath = tabs[Math.floor(count / 2)].path;
      const storage = persistedWorkspace(tabs, activePath, {
        collapsedGroups: ["core", "side"],
        groupColors: [
          { group: "core", color: "teal" },
          { group: "side", color: "violet" },
        ],
      });
      const backend = makeBackend();
      const store = makeStore(backend.invoke, storage);

      await store.restoreWorkspace();

      const resolves = backend.calls.filter((c) => c.cmd === "cmd_resolve_repo");
      const watches = backend.calls.filter((c) => c.cmd === "cmd_watch_repo");
      expect(resolves).toEqual([{ cmd: "cmd_resolve_repo", repoPath: activePath }]);
      expect(watches).toEqual([{ cmd: "cmd_watch_repo", repoPath: activePath }]);

      const state = get(store);
      expect(state.currentPath).toBe(activePath);
      expect(state.openTabs.map((t) => t.path)).toEqual(tabs.map((t) => t.path));
      expect(state.openTabs[0].pinned).toBe(true);
      expect(state.activeTab).toBe("history");
      if (count > 1) {
        expect(state.openTabs[1].color).toBe("blue");
      }
      expect(state.groupColors).toEqual(
        count > 1
          ? [
              { group: "core", color: "teal" },
              { group: "side", color: "violet" },
            ]
          : [{ group: "core", color: "teal" }],
      );

      for (const tab of state.openTabs) {
        if (tab.path === activePath) {
          expect(tab.watch).toBe("watching");
          expect(tab.countsKnown).toBe(true);
        } else {
          expect(tab.watch).toBe("parked");
          expect(tab.isLoading).toBe(false);
          expect(tab.countsKnown).toBe(false);
          expect(tab.family).toBeNull();
        }
      }
    },
  );

  it("handles workspace-wide consumers gracefully on unresolved parked tabs", async () => {
    const tabs: PersistedTab[] = [
      { path: "/projects/alpha", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/projects/beta", pinned: false, viewTab: "code", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/projects/alpha");
    const backend = makeBackend();
    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();

    const facts = store.repoFacts();
    expect(facts).toHaveLength(2);
    expect(facts[0].hydrated).toBe(true);
    expect(facts[1].hydrated).toBe(false);
    expect(facts[1].watch.status).toBe("parked");

    const wip = summarizeWorkspace(facts.map(toWipInput));
    expect(wip.examined).toBe(2);
    expect(wip.unknown).toBe(1);
    expect(wip.allClear).toBe(false);

    const betaTab = get(store).openTabs.find((t) => t.path === "/projects/beta")!;
    expect(store.parentFolderGroupOf(betaTab.id)).toBe("projects");
    expect(await store.familyOf("/projects/beta")).toBeTruthy();
  });
});

describe("lazy activation of unresolved parked tabs", () => {
  it("runs noteTabActivated first, then overlaps resolve, watch, and hydrate in parallel", async () => {
    const tabs: PersistedTab[] = [
      { path: "/work/a", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/work/b", pinned: false, viewTab: "history", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/work/a");
    const resolveGate = deferred();
    const watchGate = deferred();
    const statusGate = deferred();
    let noteActivatedBeforeParallel = false;
    let noteDone = false;
    const started: string[] = [];

    const backend = makeBackend({
      cmd_note_tab_activated: async () => {
        started.push("note");
        noteDone = true;
        return undefined;
      },
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (repoPath === "/work/b") {
          noteActivatedBeforeParallel = noteDone;
          started.push("resolve");
          await resolveGate.promise;
        }
        return {
          path: repoPath,
          name: repoPath.split("/").pop(),
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        };
      },
      cmd_watch_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (repoPath === "/work/b") {
          started.push("watch");
          await watchGate.promise;
        }
        return repoPath;
      },
      cmd_get_status: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (repoPath === "/work/b") {
          started.push("status");
          await statusGate.promise;
        }
        return [];
      },
    });

    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();
    started.length = 0;

    const tabB = get(store).openTabs.find((t) => t.path === "/work/b")!;
    const activating = store.activateTab(tabB.id);

    await vi.waitFor(() => {
      expect(started).toContain("resolve");
      expect(started).toContain("watch");
      expect(started).toContain("status");
    });
    expect(started[0]).toBe("note");
    expect(noteActivatedBeforeParallel).toBe(true);

    resolveGate.resolve();
    watchGate.resolve();
    statusGate.resolve();
    await activating;

    const updatedB = get(store).openTabs.find((t) => t.path === "/work/b")!;
    expect(updatedB.watch).toBe("watching");
    expect(updatedB.countsKnown).toBe(true);
    expect(updatedB.family).toBeTruthy();
    expect(get(store).activeTab).toBe("history");
    // Only 1 cmd_resolve_repo for /work/b (no duplicate from hydrateFacet).
    expect(
      backend.calls.filter((c) => c.cmd === "cmd_resolve_repo" && c.repoPath === "/work/b"),
    ).toHaveLength(1);
  });

  it("deduplicates canonical path alias cleanly when an unresolved parked tab resolves to an open tab", async () => {
    const tabs: PersistedTab[] = [
      { path: "/real/app", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/link/app", pinned: false, viewTab: "code", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/real/app");
    const backend = makeBackend({
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        const canonical = repoPath === "/link/app" ? "/real/app" : repoPath;
        return {
          path: canonical,
          name: "app",
          is_bare: false,
          common_dir: "/real/app/.git",
        };
      },
    });

    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();
    expect(get(store).openTabs).toHaveLength(2);

    const linkTab = get(store).openTabs.find((t) => t.path === "/link/app")!;
    await store.activateTab(linkTab.id);

    const state = get(store);
    expect(state.openTabs).toHaveLength(1);
    expect(state.openTabs[0].path).toBe("/real/app");
    expect(state.currentPath).toBe("/real/app");
    expect(
      backend.calls.some((c) => c.cmd === "cmd_unwatch_repo" && c.repoPath === "/link/app"),
    ).toBe(true);
  });

  it("handles trust refusal on first activation of a parked tab cleanly", async () => {
    const tabs: PersistedTab[] = [
      { path: "/work/trusted", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/work/untrusted", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/work/trusted");
    let granted = false;
    const backend = makeBackend({
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (repoPath === "/work/untrusted" && !granted) {
          throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: untrusted");
        }
        return { path: repoPath, name: repoPath.split("/").pop(), is_bare: false, common_dir: `${repoPath}/.git` };
      },
      cmd_repository_trust: async (args) => ({
        path: String(args?.repoPath ?? ""),
        scope: "none",
        worktrees: 1,
        identity: "id",
      }),
      cmd_grant_repository_trust: async () => {
        granted = true;
        return undefined;
      },
      cmd_get_status: async (args) => {
        if (String(args?.repoPath) === "/work/untrusted" && !granted) {
          throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: untrusted");
        }
        return [];
      },
    });

    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();
    expect(get(promptState)).toBeNull();

    const untrustedTab = get(store).openTabs.find((t) => t.path === "/work/untrusted")!;
    const activating = store.activateTab(untrustedTab.id);
    await vi.waitFor(() => expect(get(promptState)?.options.confirmLabel).toBe("Trust and Open"));
    completePrompt(true);
    await activating;

    expect(get(store).trustRequired).toBe(false);
    expect(get(store).error).toBeNull();
    expect(get(store).currentPath).toBe("/work/untrusted");
  });

  it("handles missing-path error on first activation of a parked tab cleanly", async () => {
    const tabs: PersistedTab[] = [
      { path: "/work/ok", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/work/gone", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/work/ok");
    const backend = makeBackend({
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (repoPath === "/work/gone") throw new Error("No such file or directory");
        return { path: repoPath, name: "ok", is_bare: false, common_dir: `${repoPath}/.git` };
      },
      cmd_get_status: async (args) => {
        if (String(args?.repoPath) === "/work/gone") throw new Error("No such file or directory");
        return [];
      },
      cmd_list_branches: async (args) => {
        if (String(args?.repoPath) === "/work/gone") throw new Error("No such file or directory");
        return [];
      },
    });

    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();
    const goneTab = get(store).openTabs.find((t) => t.path === "/work/gone")!;
    await store.activateTab(goneTab.id);

    expect(get(store).isLoading).toBe(false);
    expect(get(store).error).toBeTruthy();
    expect(get(store).trustRequired).toBe(false);
  });
});

describe("idle background warmParkedTabs", () => {
  it("warms parked tabs up to WATCH_POOL_SIZE with bounded DEFAULT_FAN_OUT concurrency", async () => {
    const total = WATCH_POOL_SIZE + 6;
    const tabs: PersistedTab[] = Array.from({ length: total }, (_, i) => ({
      path: `/work/r${i}`,
      pinned: false,
      viewTab: "work",
      searchQuery: "",
      selectedBranch: null,
    }));
    const storage = persistedWorkspace(tabs, "/work/r0");
    let inflight = 0;
    let peakInflight = 0;
    const backend = makeBackend({
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        inflight += 1;
        peakInflight = Math.max(peakInflight, inflight);
        await new Promise((r) => setTimeout(r, 2));
        inflight -= 1;
        return { path: repoPath, name: repoPath.split("/").pop(), is_bare: false, common_dir: `${repoPath}/.git` };
      },
    });

    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();
    expect(get(store).openTabs.filter((t) => t.watch === "watching")).toHaveLength(1);

    const warmed = await store.warmParkedTabs({ isBackground: () => false });
    expect(warmed).toBe(WATCH_POOL_SIZE - 1);
    expect(peakInflight).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
    expect(get(store).openTabs.filter((t) => t.watch === "watching")).toHaveLength(WATCH_POOL_SIZE);
    expect(get(store).openTabs.filter((t) => t.watch === "parked")).toHaveLength(total - WATCH_POOL_SIZE);
  });

  it("skips warm-up while the app is backgrounded", async () => {
    const tabs: PersistedTab[] = [
      { path: "/work/r0", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/work/r1", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
    ];
    const storage = persistedWorkspace(tabs, "/work/r0");
    const backend = makeBackend();
    const store = makeStore(backend.invoke, storage);
    await store.restoreWorkspace();

    const warmed = await store.warmParkedTabs({ isBackground: () => true });
    expect(warmed).toBe(0);
    expect(get(store).openTabs.find((t) => t.path === "/work/r1")?.watch).toBe("parked");
  });
});

describe("concurrent IPC overlap in openRepo, refresh, and hydrateFacet", () => {
  it("overlaps acquireWatch and hydration.hydrate in openRepo after noteTabActivated", async () => {
    const watchGate = deferred();
    const statusGate = deferred();
    const started: string[] = [];

    const backend = makeBackend({
      cmd_note_tab_activated: async () => {
        started.push("note");
        return undefined;
      },
      cmd_watch_repo: async (args) => {
        started.push("watch");
        await watchGate.promise;
        return String(args?.repoPath ?? "");
      },
      cmd_get_status: async () => {
        started.push("status");
        await statusGate.promise;
        return [];
      },
    });

    const store = makeStore(backend.invoke);
    const opening = store.openRepo("/work/open-parallel");
    await vi.waitFor(() => {
      expect(started).toContain("watch");
      expect(started).toContain("status");
    });
    expect(started[0]).toBe("note");
    watchGate.resolve();
    statusGate.resolve();
    await opening;
  });

  it("starts graph.loadGraph concurrently with hydration.hydrate in refresh", async () => {
    const statusGate = deferred();
    const graphGate = deferred();
    const events: string[] = [];

    const backend = makeBackend({
      cmd_get_status: async () => {
        if (events.includes("refresh-start")) {
          events.push("status-start");
          await statusGate.promise;
          events.push("status-end");
        }
        return [];
      },
    });

    const store = makeStore(backend.invoke, memoryStorage(), {
      loadGraph: async () => {
        events.push("graph-start");
        await graphGate.promise;
        events.push("graph-end");
      },
    });
    await store.openRepo("/work/refresh-parallel");

    events.push("refresh-start");
    const refreshing = store.refresh(undefined, "all");
    await vi.waitFor(() => {
      expect(events).toContain("status-start");
      expect(events).toContain("graph-start");
    });
    // Both started before either finished!
    expect(events).not.toContain("status-end");
    expect(events).not.toContain("graph-end");

    statusGate.resolve();
    graphGate.resolve();
    await refreshing;
  });

  it("runs learnFamily concurrently with loadSnapshot in hydrateFacet", async () => {
    const resolveGate = deferred();
    const statusGate = deferred();
    let failResolve = true;
    const events: string[] = [];

    const backend = makeBackend({
      cmd_resolve_repo: async (args) => {
        const repoPath = String(args?.repoPath ?? "");
        if (failResolve) throw new Error("temporarily unreachable");
        events.push("resolve-start");
        await resolveGate.promise;
        events.push("resolve-end");
        return { path: repoPath, name: "repo", is_bare: false, common_dir: `${repoPath}/.git` };
      },
      cmd_get_status: async () => {
        if (!failResolve) {
          events.push("status-start");
          await statusGate.promise;
          events.push("status-end");
        }
        return [];
      },
    });

    const store = makeStore(backend.invoke);
    await store.openRepo("/work/family-parallel", { allowBroken: true });
    failResolve = false;

    const refreshing = store.refresh("/work/family-parallel", "all");
    await vi.waitFor(() => {
      expect(events).toContain("resolve-start");
      expect(events).toContain("status-start");
    });
    expect(events).not.toContain("resolve-end");
    expect(events).not.toContain("status-end");

    resolveGate.resolve();
    statusGate.resolve();
    await refreshing;
    expect(get(store).openTabs[0].family).toBeTruthy();
  });
});
