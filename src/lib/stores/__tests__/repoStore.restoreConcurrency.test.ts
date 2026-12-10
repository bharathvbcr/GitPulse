/**
 * Regression and timing tests for bounded parallel resolve and background
 * hydration in `restoreWorkspace`.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { DEFAULT_FAN_OUT } from "../../async/pool";
import { IpcError } from "../../ipc/invoke";
import {
  memoryStorage,
  savePersistedWorkspace,
  STORAGE_KEY_WORKSPACE,
  WORKSPACE_VERSION,
  type PersistedTab,
  type StorageLike,
} from "../../repos/persist";
import { WATCH_POOL_SIZE } from "../../repos/watchPool";
import { cancelPrompt, promptState } from "../modalStore";
import { createRepoStore, type InvokeFn } from "../repoStore";

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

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
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });
}

function tabEntry(path: string, extra: Partial<PersistedTab> = {}): PersistedTab {
  return {
    path,
    pinned: false,
    viewTab: "work",
    terminalOpen: false,
    searchQuery: "",
    selectedBranch: null,
    ...extra,
  };
}

function makeDelayedBackend(delays: {
  resolveMs: number;
  watchMs: number;
  statusMs: number;
  activePath: string;
}) {
  const watched = new Set<string>();
  const log: string[] = [];
  const reads: string[] = [];

  let activeResolves = 0;
  let peakResolves = 0;

  let activeBgHydrates = 0;
  let peakBgHydrates = 0;
  let activeTabHydrated = false;
  let sumCallDurationMs = 0;

  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo": {
        activeResolves += 1;
        peakResolves = Math.max(peakResolves, activeResolves);
        const t0 = performance.now();
        try {
          if (delays.resolveMs > 0) await sleep(delays.resolveMs);
          return {
            path,
            name: path.split("/").pop(),
            is_bare: false,
            common_dir: `${path}/.git`,
          } as never;
        } finally {
          sumCallDurationMs += performance.now() - t0;
          activeResolves -= 1;
        }
      }
      case "cmd_watch_repo": {
        log.push(`watch ${path}`);
        const t0 = performance.now();
        try {
          if (delays.watchMs > 0) await sleep(delays.watchMs);
          watched.add(path);
          return path as never;
        } finally {
          sumCallDurationMs += performance.now() - t0;
        }
      }
      case "cmd_unwatch_repo": {
        log.push(`unwatch ${path}`);
        watched.delete(path);
        return undefined as never;
      }
      case "cmd_get_status": {
        reads.push(path);
        const isBackground = activeTabHydrated && path !== delays.activePath;
        if (isBackground) {
          activeBgHydrates += 1;
          peakBgHydrates = Math.max(peakBgHydrates, activeBgHydrates);
        }
        const t0 = performance.now();
        try {
          if (delays.statusMs > 0) await sleep(delays.statusMs);
          if (path === delays.activePath) activeTabHydrated = true;
          return [] as never;
        } finally {
          sumCallDurationMs += performance.now() - t0;
          if (isBackground) activeBgHydrates -= 1;
        }
      }
      case "cmd_list_branches":
        return [] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_last_fetch_at":
        return null as never;
      case "cmd_branch_stats":
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      default:
        return undefined as never;
    }
  };

  return {
    invoke,
    watched,
    log,
    reads,
    peakResolves: () => peakResolves,
    peakBgHydrates: () => peakBgHydrates,
    sumCallDurationMs: () => sumCallDurationMs,
  };
}

describe("restoreWorkspace bounded parallel resolve and hydration", () => {
  afterEach(() => {
    vi.useRealTimers();
    cancelPrompt();
  });

  it("caps peak concurrent resolves and background hydrations to DEFAULT_FAN_OUT while keeping active tab first", async () => {
    const total = 32;
    const activePath = "/code/r15";
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: Array.from({ length: total }, (_, i) => tabEntry(`/code/r${i}`)),
      activePath,
      recents: [],
      lastClosed: [],
    });

    const native = makeDelayedBackend({
      resolveMs: 8,
      watchMs: 4,
      statusMs: 10,
      activePath,
    });
    const store = makeStore(native.invoke, storage);
    await store.restoreWorkspace();

    expect(get(store).openTabs).toHaveLength(total);
    expect(get(store).currentPath).toBe(activePath);
    expect(native.watched.size).toBe(WATCH_POOL_SIZE);
    expect(native.log[0]).toBe(`watch ${activePath}`);
    expect(native.reads[0]).toBe(activePath);
    expect(new Set(native.reads).size).toBe(WATCH_POOL_SIZE);

    // Bounded concurrency: strictly > 1 (parallel) and <= DEFAULT_FAN_OUT.
    expect(native.peakResolves()).toBeGreaterThan(1);
    expect(native.peakResolves()).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
    expect(native.peakBgHydrates()).toBeGreaterThan(1);
    expect(native.peakBgHydrates()).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
  });

  it("preserves exact persisted order, trust/unreadable outcomes, canonical deduplication, and suspended persistence despite out-of-order resolves", async () => {
    const tabs: PersistedTab[] = [
      tabEntry("/code/slow-first", { pinned: true, group: "core", color: "blue" }),
      tabEntry("/code/untrusted", { group: "core" }),
      tabEntry("/code/unreadable", { group: "web", color: "orange" }),
      tabEntry("/code/alias-link", { group: "web" }),
      tabEntry("/code/canonical-target", { pinned: false, group: "web" }),
      tabEntry("/code/fast-last", { group: "tools", color: "green" }),
    ];
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      epoch: 7,
      tabs,
      activePath: "/code/slow-first",
      recents: tabs.map((t) => t.path),
      lastClosed: [],
      collapsedGroups: ["web"],
      groupColors: [
        { group: "core", color: "teal" },
        { group: "web", color: "violet" },
      ],
    });
    const savedBefore = storage.getItem(STORAGE_KEY_WORKSPACE);
    let persistWrites = 0;
    let writesObservedDuringIpc = 0;
    const origSetItem = storage.setItem.bind(storage);
    storage.setItem = (key, value) => {
      if (key === STORAGE_KEY_WORKSPACE) {
        persistWrites += 1;
      }
      origSetItem(key, value);
    };

    // Reverse delays so later tabs finish resolving before earlier tabs.
    const delayByPath: Record<string, number> = {
      "/code/slow-first": 25,
      "/code/untrusted": 5,
      "/code/unreadable": 2,
      "/code/alias-link": 18,
      "/code/canonical-target": 1,
      "/code/fast-last": 1,
    };

    const statusCalls: string[] = [];
    let storeRef: ReturnType<typeof makeStore> | null = null;
    const invoke: InvokeFn = async (cmd, args) => {
      const path = String(args?.repoPath ?? "");
      if (cmd === "cmd_resolve_repo") {
        await sleep(delayByPath[path] ?? 0);
        storeRef?.flushPersistedWorkspace();
        writesObservedDuringIpc = Math.max(writesObservedDuringIpc, persistWrites);
        if (path === "/code/untrusted") {
          throw new IpcError(
            "repository_trust_required",
            "REPOSITORY_TRUST_REQUIRED: explicit approval required",
          );
        }
        if (path === "/code/unreadable") {
          throw new Error("ENOENT: directory moved or deleted");
        }
        if (path === "/code/alias-link") {
          return {
            path: "/code/canonical-target",
            name: "canonical-target",
            is_bare: false,
            common_dir: "/code/canonical-target/.git",
          } as never;
        }
        return {
          path,
          name: path.split("/").pop(),
          is_bare: false,
          common_dir: `${path}/.git`,
        } as never;
      }
      if (cmd === "cmd_get_status") {
        statusCalls.push(path);
        storeRef?.flushPersistedWorkspace();
        writesObservedDuringIpc = Math.max(writesObservedDuringIpc, persistWrites);
        return [] as never;
      }
      if (cmd === "cmd_list_branches") return [] as never;
      if (cmd === "cmd_list_tags") return { tags: [], truncated: false } as never;
      if (cmd === "cmd_repo_operation") return null as never;
      if (cmd === "cmd_stash_list") return { entries: [], truncated: false } as never;
      if (cmd === "cmd_last_fetch_at") return null as never;
      if (cmd === "cmd_branch_stats") {
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      }
      return undefined as never;
    };

    const store = makeStore(invoke, storage);
    storeRef = store;
    await store.restoreWorkspace();

    // Persistence stayed suspended throughout all resolve and hydrate IPC calls,
    // then flushed once when `resumePersist()` ran in `finally`.
    expect(writesObservedDuringIpc).toBe(0);
    expect(persistWrites).toBeGreaterThanOrEqual(1);
    expect(savedBefore).not.toBeNull();
    expect(get(promptState)).toBeNull();

    const state = get(store);
    // alias-link deduplicated into canonical-target in exact persisted order.
    expect(state.openTabs.map((t) => t.path)).toEqual([
      "/code/slow-first",
      "/code/untrusted",
      "/code/unreadable",
      "/code/canonical-target",
      "/code/fast-last",
    ]);
    expect(state.openTabs.map((t) => t.group)).toEqual([
      "core",
      "core",
      "web",
      "web",
      "tools",
    ]);
    expect(state.openTabs.map((t) => t.color ?? null)).toEqual([
      "blue",
      null,
      "orange",
      null,
      "green",
    ]);
    expect(state.openTabs[0].pinned).toBe(true);
    expect(state.openTabs.find((t) => t.path === "/code/untrusted")?.trustRequired).toBe(true);
    expect(state.openTabs.find((t) => t.path === "/code/unreadable")?.error).toBeTruthy();
    expect(state.openTabs.find((t) => t.path === "/code/unreadable")?.trustRequired).toBe(false);
    expect(state.collapsedGroups).toEqual(["web"]);
    expect(state.groupColors).toEqual([
      { group: "core", color: "teal" },
      { group: "web", color: "violet" },
    ]);
    expect(state.currentPath).toBe("/code/slow-first");
    // Healthy tabs were hydrated; untrusted and unreadable were not.
    expect(statusCalls).toContain("/code/slow-first");
    expect(statusCalls).toContain("/code/canonical-target");
    expect(statusCalls).toContain("/code/fast-last");
    expect(statusCalls).not.toContain("/code/untrusted");
    expect(statusCalls).not.toContain("/code/unreadable");

    // Persistence resumes after restoreWorkspace exits.
    store.flushPersistedWorkspace();
    expect(storage.getItem(STORAGE_KEY_WORKSPACE)).not.toBeNull();
  });

  it("delivers measurable wall-clock speedup over serial execution for 24, 100, and 500 tabs", async () => {
    const RESOLVE_MS = 2;
    const WATCH_MS = 2;
    const STATUS_MS = 4;

    const results: Array<{
      tabs: number;
      elapsedMs: number;
      serialLowerBoundMs: number;
      speedup: number;
      peakResolves: number;
      peakBgHydrates: number;
    }> = [];

    for (const count of [24, 100, 500]) {
      const activePath = "/code/r0";
      const storage = memoryStorage();
      savePersistedWorkspace(storage, {
        version: WORKSPACE_VERSION,
        tabs: Array.from({ length: count }, (_, i) => tabEntry(`/code/r${i}`)),
        activePath,
        recents: [],
        lastClosed: [],
      });

      const native = makeDelayedBackend({
        resolveMs: RESOLVE_MS,
        watchMs: WATCH_MS,
        statusMs: STATUS_MS,
        activePath,
      });
      const store = makeStore(native.invoke, storage);

      const start = performance.now();
      await store.restoreWorkspace();
      const elapsedMs = performance.now() - start;

      // Actual serial lower bound is the sum of every resolve/watch/status IPC
      // duration (immune to OS setTimeout granularity).
      const serialLowerBoundMs = native.sumCallDurationMs();
      const speedup = serialLowerBoundMs / elapsedMs;

      results.push({
        tabs: count,
        elapsedMs,
        serialLowerBoundMs,
        speedup,
        peakResolves: native.peakResolves(),
        peakBgHydrates: native.peakBgHydrates(),
      });

      expect(get(store).openTabs).toHaveLength(count);
      expect(native.watched.size).toBe(WATCH_POOL_SIZE);
      expect(native.peakResolves()).toBeGreaterThan(1);
      expect(native.peakResolves()).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
      expect(native.peakBgHydrates()).toBeGreaterThan(1);
      expect(native.peakBgHydrates()).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
      // Bounded parallel with DEFAULT_FAN_OUT = 4 should achieve well over 2x
      // speedup over serial execution.
      expect(speedup).toBeGreaterThan(2.0);
    }

    process.stdout.write(
      `restoreWorkspace bounded parallel benchmark (fan-out=${DEFAULT_FAN_OUT}): ${results
        .map(
          (r) =>
            `${r.tabs} tabs: ${r.elapsedMs.toFixed(1)}ms vs ${r.serialLowerBoundMs.toFixed(1)}ms serial (${r.speedup.toFixed(2)}x, peak resolve=${r.peakResolves}, peak bg hydrate=${r.peakBgHydrates})`,
        )
        .join(" | ")}\n`,
    );
  }, 30_000);
});
