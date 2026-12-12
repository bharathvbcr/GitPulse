import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import type { PressureInput } from "../hostLoadStore";
import { createRepoStore, type InvokeFn } from "../repoStore";
import {
  memoryStorage,
  savePersistedWorkspace,
  WORKSPACE_VERSION,
  type PersistedTab,
  type StorageLike,
} from "../../repos/persist";
import type { IdleScheduler } from "../../repos/backgroundWarming";
import { WATCH_POOL_SIZE } from "../../repos/watchPool";
import { IpcError } from "../../ipc/invoke";

function makeManualIdle() {
  const queue: Array<{ run: () => void; cancelled: boolean; delayMs: number }> = [];
  const scheduleIdle: IdleScheduler = (run, delayMs) => {
    const entry = { run, cancelled: false, delayMs };
    queue.push(entry);
    return () => {
      entry.cancelled = true;
    };
  };
  const flushNext = async () => {
    const next = queue.find((item) => !item.cancelled);
    if (!next) return false;
    next.cancelled = true;
    next.run();
    // Let microtasks settle.
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
    return true;
  };
  const activeCount = () => queue.filter((item) => !item.cancelled).length;
  return { scheduleIdle, flushNext, activeCount };
}

function makeBackend(overrides: {
  untrusted?: Set<string>;
  resolveGate?: Map<string, () => Promise<void>>;
  watchGate?: Map<string, () => Promise<void>>;
  canonicalMap?: Map<string, string>;
} = {}) {
  const resolves: string[] = [];
  const watches: string[] = [];
  const statusReads: string[] = [];
  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo": {
        resolves.push(path);
        if (overrides.resolveGate?.has(path)) {
          await overrides.resolveGate.get(path)!();
        }
        if (overrides.untrusted?.has(path)) {
          throw new IpcError("repository_trust_required", `REPOSITORY_TRUST_REQUIRED: ${path}`);
        }
        const canonical = overrides.canonicalMap?.get(path) ?? path;
        return {
          path: canonical,
          name: canonical.split("/").pop(),
          is_bare: false,
          common_dir: `${canonical}/.git`,
        } as never;
      }
      case "cmd_watch_repo":
        watches.push(path);
        if (overrides.watchGate?.has(path)) {
          await overrides.watchGate.get(path)!();
        }
        return path as never;
      case "cmd_unwatch_repo":
        return undefined as never;
      case "cmd_get_status":
        statusReads.push(path);
        return [{ path: "README.md", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }] as never;
      case "cmd_list_branches":
        return [{ name: "main", is_current: true, is_default: true, is_remote: false, tip_commit_id: "abc" }] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_last_fetch_at":
        return null as never;
      case "cmd_branch_stats":
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
      default:
        return undefined as never;
    }
  };
  return { invoke, resolves, watches, statusReads };
}

function seedWorkspace(
  storage: StorageLike,
  tabs: Array<{ path: string; pinned?: boolean }>,
  activePath: string,
  recents: string[] = [],
  epoch = 0,
) {
  const persistedTabs: PersistedTab[] = tabs.map((t) => ({
    path: t.path,
    pinned: t.pinned === true,
    viewTab: "work",
    terminalOpen: false,
    searchQuery: "",
    selectedBranch: null,
  }));
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    epoch,
    tabs: persistedTabs,
    activePath,
    recents,
    lastClosed: [],
  });
}

describe("active-first restore with load-governed background warming", () => {
  it("hydrates only the active tab on restore, then warms pinned and MRU tabs up to cap", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [
        { path: "/r/a", pinned: false },
        { path: "/r/b", pinned: true },
        { path: "/r/active", pinned: false },
        { path: "/r/c", pinned: false },
        { path: "/r/d", pinned: false },
      ],
      "/r/active",
      ["/r/active", "/r/d", "/r/a"],
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    const backend = makeBackend();
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 2,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();

    // Critical path: all 5 tabs seeded, ONLY active tab resolved/watched/hydrated.
    expect(get(store).openTabs).toHaveLength(5);
    expect(get(store).currentPath).toBe("/r/active");
    expect(backend.resolves).toEqual(["/r/active"]);
    expect(backend.watches).toEqual(["/r/active"]);
    expect(backend.statusReads).toEqual(["/r/active"]);
    expect(
      get(store)
        .openTabs.filter((t) => t.path !== "/r/active")
        .every((t) => t.watch === "parked" && !t.isLoading && t.countsKnown === false),
    ).toBe(true);

    // Step 1: pinned tab (/r/b) warms first.
    await idle.flushNext();
    await vi.waitFor(() => expect(backend.statusReads).toEqual(["/r/active", "/r/b"]));
    expect(get(store).openTabs.find((t) => t.path === "/r/b")?.watch).toBe("watching");
    expect(get(store).openTabs.find((t) => t.path === "/r/b")?.isDirty).toBe(true);

    // Step 2: most recently used unpinned tab (/r/d) warms second.
    await idle.flushNext();
    await vi.waitFor(() => expect(backend.statusReads).toEqual(["/r/active", "/r/b", "/r/d"]));

    // Cap of 2 reached: no further warming scheduled.
    expect(idle.activeCount()).toBe(0);
    expect(backend.resolves).toEqual(["/r/active", "/r/b", "/r/d"]);
    expect(get(store).openTabs.find((t) => t.path === "/r/a")?.watch).toBe("parked");
  });

  it("pauses background warming under warn/critical hostPressure and resumes on normal", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/r/bg1" }, { path: "/r/bg2" }],
      "/r/active",
    );

    const pressure = writable<PressureInput>("warn");
    const idle = makeManualIdle();
    const backend = makeBackend();
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 4,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();
    expect(backend.resolves).toEqual(["/r/active"]);
    expect(idle.activeCount()).toBe(0);

    // Escalate to critical: still zero background calls.
    pressure.set("critical");
    expect(idle.activeCount()).toBe(0);
    expect(backend.resolves).toEqual(["/r/active"]);

    // Return to normal: warming resumes and warms bg1.
    pressure.set("normal");
    expect(idle.activeCount()).toBe(1);
    await idle.flushNext();
    await vi.waitFor(() => expect(backend.statusReads).toEqual(["/r/active", "/r/bg1"]));

    // Pressure spikes again: bg2 stays parked until normal returns.
    pressure.set("warn");
    expect(idle.activeCount()).toBe(0);
    expect(backend.resolves).toEqual(["/r/active", "/r/bg1"]);

    pressure.set("normal");
    await idle.flushNext();
    await vi.waitFor(() => expect(backend.statusReads).toEqual(["/r/active", "/r/bg1", "/r/bg2"]));
  });

  it("preempts warming on activateTab and resolves/hydrates on demand without duplicate IPC", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/r/bg1" }, { path: "/r/bg2" }],
      "/r/active",
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    let releaseBg1Resolve!: () => void;
    const bg1Gate = new Promise<void>((resolve) => {
      releaseBg1Resolve = resolve;
    });
    const backend = makeBackend({
      resolveGate: new Map([["/r/bg1", () => bg1Gate]]),
    });
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 4,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();

    // Start warming /r/bg1 (stalled inside cmd_resolve_repo).
    await idle.flushNext();
    expect(backend.resolves).toEqual(["/r/active", "/r/bg1"]);

    // User clicks /r/bg1 while it is mid-resolve: should share the in-flight resolve
    // and NOT fire a duplicate cmd_resolve_repo or duplicate hydrate.
    const bg1Id = get(store).openTabs.find((t) => t.path === "/r/bg1")!.id;
    const activating = store.activateTab(bg1Id);
    releaseBg1Resolve();
    await activating;

    expect(backend.resolves.filter((p) => p === "/r/bg1")).toHaveLength(1);
    expect(backend.statusReads.filter((p) => p === "/r/bg1")).toHaveLength(1);
    expect(get(store).currentPath).toBe("/r/bg1");
    expect(get(store).openTabs.find((t) => t.path === "/r/bg1")?.watch).toBe("watching");

    // Clicking /r/bg2 (still queued) preempts warming and hydrates immediately once.
    const bg2Id = get(store).openTabs.find((t) => t.path === "/r/bg2")!.id;
    await store.activateTab(bg2Id);
    expect(backend.resolves.filter((p) => p === "/r/bg2")).toHaveLength(1);
    expect(backend.statusReads.filter((p) => p === "/r/bg2")).toHaveLength(1);
    expect(idle.activeCount()).toBe(0);
  });

  it("cancels pending and in-flight warming cleanly on tab close and workspace re-restore", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/r/bg1" }, { path: "/r/bg2" }, { path: "/r/bg3" }],
      "/r/active",
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    let releaseBg2Resolve!: () => void;
    const bg2Gate = new Promise<void>((resolve) => {
      releaseBg2Resolve = resolve;
    });
    const backend = makeBackend({
      resolveGate: new Map([["/r/bg2", () => bg2Gate]]),
    });
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 4,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();
    const bg1Id = get(store).openTabs.find((t) => t.path === "/r/bg1")!.id;
    await store.closeTab(bg1Id);

    // Next warm step skips the closed tab and starts resolving bg2 (stalled in flight) while bg3 stays queued.
    await idle.flushNext();
    expect(backend.resolves).toEqual(["/r/active", "/r/bg2"]);
    expect(backend.resolves).not.toContain("/r/bg1");

    // Re-restoring while bg2 is in flight and bg3 is queued must cancel the old run itself
    // (without manually calling cancelBackgroundWarming).
    storage.removeItem("gitpulse_workspace_v1");
    storage.removeItem("gitpulse_workspace_v1.bak");
    seedWorkspace(storage, [{ path: "/r/fresh" }, { path: "/r/fresh-bg" }], "/r/fresh");
    await store.restoreWorkspace();

    // Release the stale in-flight resolve from the prior workspace; it must not watch/hydrate or touch bg3.
    releaseBg2Resolve();
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
    expect(backend.watches).not.toContain("/r/bg2");
    expect(backend.statusReads).not.toContain("/r/bg2");
    expect(backend.resolves).not.toContain("/r/bg3");

    // The fresh workspace's warming queue still runs cleanly.
    await idle.flushNext();
    await vi.waitFor(() => expect(backend.statusReads).toContain("/r/fresh-bg"));
    expect(get(store).openTabs.map((t) => t.path)).toEqual(["/r/fresh", "/r/fresh-bg"]);
  });

  it("never evicts foreground watch slots or exceeds WATCH_POOL_SIZE during warming", async () => {
    const storage = memoryStorage();
    const tabs = Array.from({ length: WATCH_POOL_SIZE + 5 }, (_, i) => ({ path: `/r/repo-${i}` }));
    seedWorkspace(storage, tabs, "/r/repo-0");

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    const backend = makeBackend();
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: WATCH_POOL_SIZE + 5,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();
    while (await idle.flushNext()) {
      await new Promise((r) => setTimeout(r, 0));
    }

    const watching = get(store).openTabs.filter((t) => t.watch === "watching");
    const parked = get(store).openTabs.filter((t) => t.watch === "parked");
    expect(watching.length).toBe(WATCH_POOL_SIZE);
    expect(parked.length).toBe(5);
    expect(get(store).openTabs.find((t) => t.path === "/r/repo-0")?.watch).toBe("watching");
  });

  it("rekeys alias tabs and merges duplicate canonical tabs on resolve", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/link/alias" }, { path: "/r/canon" }, { path: "/link/dup" }],
      "/r/active",
      ["/r/active", "/link/alias", "/r/canon"],
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    const backend = makeBackend({
      canonicalMap: new Map([
        ["/link/alias", "/r/real-target"],
        ["/link/dup", "/r/canon"],
      ]),
    });
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 4,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();

    // Activate /link/alias -> rekeys to /r/real-target (id matches canonical path).
    const aliasId = get(store).openTabs.find((t) => t.path === "/link/alias")!.id;
    await store.activateTab(aliasId);
    expect(get(store).currentPath).toBe("/r/real-target");
    expect(get(store).openTabs.filter((t) => t.path === "/r/real-target")).toHaveLength(1);
    expect(get(store).openTabs.some((t) => t.path === "/link/alias")).toBe(false);

    // Opening /r/real-target again reuses the rekeyed tab instead of creating a duplicate.
    await store.openRepo("/r/real-target");
    expect(get(store).openTabs.filter((t) => t.path === "/r/real-target")).toHaveLength(1);

    // Activate /link/dup -> merges into existing /r/canon tab without duplicates.
    const dupId = get(store).openTabs.find((t) => t.path === "/link/dup")!.id;
    await store.activateTab(dupId);
    expect(get(store).currentPath).toBe("/r/canon");
    expect(get(store).openTabs.filter((t) => t.path === "/r/canon")).toHaveLength(1);
    expect(get(store).openTabs.some((t) => t.path === "/link/dup")).toBe(false);
  });

  it("aborts foreground watch and hydration when another tab becomes active during resolve", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/r/slow" }, { path: "/r/fast" }],
      "/r/active",
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    let releaseSlow!: () => void;
    const slowGate = new Promise<void>((resolve) => {
      releaseSlow = resolve;
    });
    const backend = makeBackend({
      resolveGate: new Map([["/r/slow", () => slowGate]]),
    });
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 0,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();
    const slowId = get(store).openTabs.find((t) => t.path === "/r/slow")!.id;
    const fastId = get(store).openTabs.find((t) => t.path === "/r/fast")!.id;

    const slowActivating = store.activateTab(slowId);
    await store.activateTab(fastId);
    releaseSlow();
    await slowActivating;

    expect(get(store).currentPath).toBe("/r/fast");
    expect(backend.watches).not.toContain("/r/slow");
    expect(backend.statusReads).not.toContain("/r/slow");
    expect(get(store).openTabs.find((t) => t.path === "/r/slow")?.isLoading).toBe(false);
  });

  it("shares in-flight background watch when user activates that tab mid-watch", async () => {
    const storage = memoryStorage();
    seedWorkspace(
      storage,
      [{ path: "/r/active" }, { path: "/r/bg1" }],
      "/r/active",
    );

    const pressure = writable<PressureInput>("normal");
    const idle = makeManualIdle();
    let releaseWatch!: () => void;
    const watchGate = new Promise<void>((resolve) => {
      releaseWatch = resolve;
    });
    const backend = makeBackend({
      watchGate: new Map([["/r/bg1", () => watchGate]]),
    });
    const store = createRepoStore({
      invoke: backend.invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
      warming: {
        maxTabs: 2,
        pressure,
        scheduleIdle: idle.scheduleIdle,
      },
    });

    await store.restoreWorkspace();
    await idle.flushNext();
    expect(backend.watches.filter((p) => p === "/r/bg1")).toHaveLength(1);

    const bg1Id = get(store).openTabs.find((t) => t.path === "/r/bg1")!.id;
    const activating = store.activateTab(bg1Id);
    releaseWatch();
    await activating;

    expect(backend.watches.filter((p) => p === "/r/bg1")).toHaveLength(1);
    expect(get(store).currentPath).toBe("/r/bg1");
    expect(get(store).openTabs.find((t) => t.path === "/r/bg1")?.watch).toBe("watching");
  });
});
