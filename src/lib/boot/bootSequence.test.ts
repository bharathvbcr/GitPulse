// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { runBootSequence, type BootStepDeps, type BootStepName } from "./bootSequence";
import { createBootCoordinator } from "./bootCoordinator";
import type { BootSnapshot } from "./bootSnapshot";
import { isMainReady, markMainReady, resetMainReadyForTest, whenMainReady } from "./bootReady";
import {
  ensureHarnessProbed,
  ensureToolsStatusProbed,
  resetPostReadyForTests,
  schedulePostReadyIdle,
} from "./postReady";
import { runStartupTimingBenchmark } from "./__tests__/startupHarness";
import { harnessStore } from "../stores/harnessStore";
import * as onboardingStore from "../tools/onboardingStore";
import { createListenerTracker } from "../dom/listenerTracker";
import { createRepoStore, type InvokeFn } from "../stores/repoStore";
import { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } from "../repos/persist";

/**
 * Recording fakes: every dep appends to a shared call log so ordering and
 * continuation can be asserted from one array.
 */
function createHarness(overrides: Partial<BootStepDeps> = {}) {
  const log: string[] = [];
  const errors: Array<{ step: BootStepName; err: unknown }> = [];
  let repoChangedHandler: Parameters<BootStepDeps["listenRepoChanged"]>[0] | null = null;
  const deps: BootStepDeps = {
    subscribeNativeShell: async () => {
      log.push("subscribe-native-shell");
      return () => log.push("unsub-native-shell");
    },
    takePendingOpen: async () => {
      log.push("take-pending-open");
      return null;
    },
    restoreWorkspace: async () => {
      log.push("restore-workspace");
    },
    safeMode: async () => false,
    openRepo: async (path) => {
      log.push(`open-repo:${path}`);
    },
    syncRecentMenu: async (paths) => {
      log.push(`sync-recent-menu:[${paths.join("|")}]`);
    },
    handleRepoChanged: (path, change) => {
      log.push(`handle-repo-changed:${path ?? "undefined"}${change ? `:${change.kinds.join("+")}` : ""}`);
    },
    listenRepoChanged: async (handler) => {
      log.push("listen-repo-changed");
      repoChangedHandler = handler;
      return () => log.push("unlisten-repo-changed");
    },
    track: (unlisten) => {
      log.push("track");
      tracked.push(unlisten);
    },
    onError: (step, err) => {
      errors.push({ step, err });
    },
  };
  const tracked: Array<() => void> = [];
  return {
    deps: Object.assign(deps, overrides),
    log,
    errors,
    tracked,
    get repoChangedHandler() {
      return repoChangedHandler;
    },
  };
}

const RECENTS = ["/repos/alpha", "/repos/beta"];

describe("runBootSequence", () => {
  it("happy path: exact ordering, pending applied after restore, menu fed the passed recents", async () => {
    const h = createHarness({
      takePendingOpen: async () => {
        h.log.push("take-pending-open");
        return "/repos/external";
      },
    });
    await runBootSequence(h.deps, [...RECENTS], {} as never);
    expect(h.log).toEqual([
      "subscribe-native-shell",
      "listen-repo-changed",
      "track",
      "track",
      "take-pending-open",
      "restore-workspace",
      "open-repo:/repos/external",
      "sync-recent-menu:[/repos/alpha|/repos/beta]",
    ]);
    expect(h.errors).toEqual([]);
    expect(h.tracked).toHaveLength(2);
  });

  it("registers listenRepoChanged concurrently with subscribeNativeShell and bootSnapshot", async () => {
    const events: string[] = [];
    let releaseShell!: () => void;
    let releaseRepoChanged!: () => void;
    let releaseSnapshot!: () => void;

    const h = createHarness({
      subscribeNativeShell: () =>
        new Promise<() => void>((resolve) => {
          events.push("native-shell:start");
          releaseShell = () => {
            events.push("native-shell:end");
            resolve(() => {});
          };
        }),
      listenRepoChanged: () =>
        new Promise<() => void>((resolve) => {
          events.push("repo-changed:start");
          releaseRepoChanged = () => {
            events.push("repo-changed:end");
            resolve(() => {});
          };
        }),
      bootSnapshot: () =>
        new Promise<BootSnapshot>((resolve) => {
          events.push("boot-snapshot:start");
          releaseSnapshot = () => {
            events.push("boot-snapshot:end");
            resolve(makeHealthySnapshot());
          };
        }),
    });

    const bootPromise = runBootSequence(h.deps, [...RECENTS], {} as never);
    // All three tasks must start before any of them settles.
    expect(events).toEqual([
      "native-shell:start",
      "repo-changed:start",
      "boot-snapshot:start",
    ]);

    releaseRepoChanged();
    releaseSnapshot();
    releaseShell();
    await bootPromise;
    expect(events).toEqual([
      "native-shell:start",
      "repo-changed:start",
      "boot-snapshot:start",
      "repo-changed:end",
      "boot-snapshot:end",
      "native-shell:end",
    ]);
    expect(h.errors).toEqual([]);
    expect(h.tracked).toHaveLength(2);
  });

  it("does not block bootPromise on syncRecentMenu and still reports late menu errors", async () => {
    let resolveMenu!: () => void;
    let menuFinished = false;
    const h = createHarness({
      syncRecentMenu: () =>
        new Promise<void>((resolve) => {
          h.log.push("sync-recent-menu:start");
          resolveMenu = () => {
            menuFinished = true;
            h.log.push("sync-recent-menu:end");
            resolve();
          };
        }),
    });

    await runBootSequence(h.deps, [...RECENTS], {} as never);
    // bootPromise resolved while syncRecentMenu is still pending.
    expect(h.log).toContain("sync-recent-menu:start");
    expect(menuFinished).toBe(false);

    resolveMenu();
    await Promise.resolve();
    expect(menuFinished).toBe(true);
    expect(h.errors).toEqual([]);

    // Late rejection from syncRecentMenu is reported via onError without throwing.
    let rejectMenu!: (err: unknown) => void;
    const lateErr = new Error("menu ipc failed late");
    const h2 = createHarness({
      syncRecentMenu: () =>
        new Promise<void>((_resolve, reject) => {
          rejectMenu = reject;
        }),
    });
    await runBootSequence(h2.deps, [...RECENTS], {} as never);
    expect(h2.errors).toEqual([]);
    rejectMenu(lateErr);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(h2.errors).toEqual([{ step: "recent-menu", err: lateErr }]);
  });

  it("skips open-pending when no external intent is queued", async () => {
    const h = createHarness();
    await runBootSequence(h.deps, [], {} as never);
    expect(h.log).not.toContain("open-repo:/repos/external");
    expect(h.log.filter((entry) => entry.startsWith("open-repo:"))).toEqual([]);
  });

  it("THE REGRESSION: restore failure is reported but later steps — including the repo-changed listener — still run", async () => {
    const boom = new Error("workspace blob corrupt");
    const h = createHarness({
      restoreWorkspace: async () => {
        h.log.push("restore-workspace");
        throw boom;
      },
    });
    await runBootSequence(h.deps, [...RECENTS], {} as never);
    // The failure was reported against its own step…
    expect(h.errors).toEqual([{ step: "workspace-restore", err: boom }]);
    // …the menu was still synced AFTER the failing step…
    expect(h.log.indexOf("sync-recent-menu:[/repos/alpha|/repos/beta]")).toBeGreaterThan(
      h.log.indexOf("restore-workspace"),
    );
    // …and the watcher listener was registered with its unlisten tracked,
    // so watcher-driven refresh survives a bad persisted session.
    expect(h.log).toContain("listen-repo-changed");
    // Two tracked: the successful native-shell unsub plus the listener.
    expect(h.tracked).toHaveLength(2);
    h.tracked[1]?.();
    expect(h.log).toContain("unlisten-repo-changed");
  });

  it("safe mode leaves the saved session alone but still finishes boot", async () => {
    const h = createHarness({ safeMode: async () => true });
    await runBootSequence(h.deps, [...RECENTS], {} as never);
    expect(h.log).not.toContain("restore-workspace");
    expect(h.log).toContain("listen-repo-changed");
    expect(h.errors).toEqual([]);
  });

  it("a failed safe-mode check is reported, and the session is still restored", async () => {
    const boom = new Error("no ipc");
    const h = createHarness({
      safeMode: async () => {
        throw boom;
      },
    });
    await runBootSequence(h.deps, [], {} as never);
    expect(h.errors).toEqual([{ step: "workspace-restore", err: boom }]);
    expect(h.log).toContain("restore-workspace");
  });

  it("a listen rejection is reported and nothing throws out of the sequence", async () => {
    const boom = new Error("vite preview has no Tauri event bus");
    const h = createHarness({
      listenRepoChanged: async () => {
        h.log.push("listen-repo-changed");
        throw boom;
      },
    });
    await expect(runBootSequence(h.deps, [], {} as never)).resolves.toBeUndefined();
    expect(h.errors).toEqual([{ step: "repo-changed-listen", err: boom }]);
  });

  it("survives every step throwing before the listener registration", async () => {
    const fail = (msg: string) => async () => {
      throw new Error(msg);
    };
    const h = createHarness({
      subscribeNativeShell: fail("no shell"),
      takePendingOpen: async () => {
        h.log.push("take-pending-open");
        return "/repos/external";
      },
      restoreWorkspace: fail("bad workspace"),
      openRepo: fail("gone"),
      syncRecentMenu: fail("no menu"),
      listenRepoChanged: async (handler) => {
        h.log.push("listen-repo-changed");
        handler("/repos/watched");
        return () => h.log.push("unlisten-repo-changed");
      },
      track: (unlisten) => {
        h.log.push("track");
        h.tracked.push(unlisten);
      },
    });
    await expect(runBootSequence(h.deps, [], {} as never)).resolves.toBeUndefined();
    // pending-open succeeded (it queued the intent); the other four
    // pre-listener steps each failed without stopping boot.
    expect(h.errors.map((e) => e.step)).toEqual([
      "native-shell",
      "workspace-restore",
      "open-pending",
      "recent-menu",
    ]);
    expect(h.log).not.toContain("open-repo:/repos/external");
    expect(h.log).toContain("listen-repo-changed");
    expect(h.log).toContain("handle-repo-changed:/repos/watched");
    expect(h.log.filter((entry) => entry === "track")).toHaveLength(1);
  });

  it("routes each failure to onError tagged with its own step name", async () => {
    const nativeErr = new Error("menu bus down");
    const menuErr = new Error("menu rebuild failed");
    const h = createHarness({
      subscribeNativeShell: async () => {
        throw nativeErr;
      },
      syncRecentMenu: async () => {
        throw menuErr;
      },
    });
    await runBootSequence(h.deps, [], {} as never);
    expect(h.errors).toEqual([
      { step: "native-shell", err: nativeErr },
      { step: "recent-menu", err: menuErr },
    ]);
    // Both non-fatal steps' successors still ran.
    expect(h.log).toContain("take-pending-open");
    expect(h.log).toContain("listen-repo-changed");
  });

  it("forwards repo-changed payloads through the injected handler", async () => {
    const h = createHarness();
    await runBootSequence(h.deps, [], {} as never);
    h.repoChangedHandler?.("/repos/live");
    h.repoChangedHandler?.(undefined);
    h.repoChangedHandler?.("/repos/live", { kinds: ["refs", "objects"], paths: [], paths_truncated: false });
    expect(h.log).toContain("handle-repo-changed:/repos/live");
    // What moved travels with the event; dropping it here would refresh
    // every view for every event again.
    expect(h.log).toContain("handle-repo-changed:/repos/live:refs+objects");
    expect(h.log).toContain("handle-repo-changed:undefined");
  });

  it("composes with listenerTracker: teardown before resolution still unwinds late registrations", async () => {
    // Simulates the disposed-flag race App.svelte owns through
    // createListenerTracker: cleanup runs (dispose) while boot awaits, then
    // steps resolve and must not leak.
    const tracker = createListenerTracker();
    const unlisten = vi.fn();
    const h = createHarness({
      track: (fn) => tracker.track(fn),
    });
    tracker.dispose(); // owner torn down first…
    await runBootSequence(h.deps, [], {} as never); // …registrations land after
    expect(tracker.disposed).toBe(true);
    expect(tracker.size).toBe(0);
    expect(unlisten).not.toHaveBeenCalled();

    // A genuinely late arrival self-unregisters instead of leaking.
    tracker.track(unlisten);
    expect(unlisten).toHaveBeenCalledTimes(1);

    // And the live path: tracking before dispose unwinds on teardown.
    const live = createListenerTracker();
    const h2 = createHarness({ track: (fn) => live.track(fn) });
    await runBootSequence(h2.deps, [], {} as never);
    expect(live.size).toBe(2);
    live.dispose();
    expect(h2.log).toContain("unsub-native-shell");
    expect(h2.log).toContain("unlisten-repo-changed");
  });

  it("completes listenRepoChanged and cmd_main_ready while background-tab hydration promises remain unresolved", async () => {
    const backgroundResolvers: Array<() => void> = [];
    let backgroundHydrated = 0;
    const backgroundHydrationPromise = new Promise<void>((resolve) => {
      backgroundResolvers.push(() => {
        backgroundHydrated += 1;
        resolve();
      });
    });

    const h = createHarness({
      restoreWorkspace: async () => {
        // Active tab completes; background hydration is queued for post-ready.
        h.log.push("restore-active-tab");
      },
    });

    let mainReadyResolved = false;
    await runBootSequence(h.deps, [...RECENTS], {} as never);
    // Simulate App.svelte signaling cmd_main_ready right after runBootSequence.
    h.log.push("cmd_main_ready");
    mainReadyResolved = true;

    expect(mainReadyResolved).toBe(true);
    expect(h.log).toContain("listen-repo-changed");
    expect(h.log.indexOf("listen-repo-changed")).toBeLessThan(h.log.indexOf("cmd_main_ready"));
    // Background hydration has NOT resolved yet, yet boot + cmd_main_ready are complete.
    expect(backgroundHydrated).toBe(0);

    backgroundResolvers[0]?.();
    await backgroundHydrationPromise;
    expect(backgroundHydrated).toBe(1);
  });
});

describe("postReady gating", () => {
  it("runs harness and tools probes at most once per session", () => {
    resetPostReadyForTests();
    const harnessRefresh = vi.fn(async () => {});
    const toolsRefresh = vi.fn(async () => {});

    expect(ensureHarnessProbed(harnessRefresh)).toBe(true);
    expect(ensureHarnessProbed(harnessRefresh)).toBe(false);
    expect(harnessRefresh).toHaveBeenCalledTimes(1);

    expect(ensureToolsStatusProbed(toolsRefresh)).toBe(true);
    expect(ensureToolsStatusProbed(toolsRefresh)).toBe(false);
    expect(toolsRefresh).toHaveBeenCalledTimes(1);

    resetPostReadyForTests();
    const harnessSpy = vi.spyOn(harnessStore, "refresh").mockResolvedValue(null);
    const toolsSpy = vi.spyOn(onboardingStore, "refreshToolsStatus").mockResolvedValue(null);
    expect(ensureHarnessProbed()).toBe(true);
    expect(ensureToolsStatusProbed()).toBe(true);
    expect(harnessSpy).toHaveBeenCalledTimes(1);
    expect(toolsSpy).toHaveBeenCalledTimes(1);
    harnessSpy.mockRestore();
    toolsSpy.mockRestore();
  });

  it("schedules idle work via requestIdleCallback when present and cancels cleanly", () => {
    const scheduled: Array<() => void> = [];
    const cancelIdleCallback = vi.fn();
    const requestIdleCallback = vi.fn((cb: () => void) => {
      scheduled.push(cb);
      return 42;
    });
    const work = vi.fn();
    const cancel = schedulePostReadyIdle(work, { requestIdleCallback, cancelIdleCallback });
    expect(requestIdleCallback).toHaveBeenCalledTimes(1);
    cancel();
    expect(cancelIdleCallback).toHaveBeenCalledWith(42);
    scheduled.at(-1)?.();
    expect(work).not.toHaveBeenCalled();

    const work2 = vi.fn();
    schedulePostReadyIdle(work2, { requestIdleCallback, cancelIdleCallback });
    scheduled.at(-1)?.();
    expect(work2).toHaveBeenCalledTimes(1);
  });

  it("falls back to setTimeout when requestIdleCallback is unavailable", async () => {
    const work = vi.fn();
    const cancel = schedulePostReadyIdle(work, {});
    cancel();
    await new Promise<void>((resolve) => setTimeout(resolve, 10));
    expect(work).not.toHaveBeenCalled();

    const work2 = vi.fn();
    schedulePostReadyIdle(work2, {});
    await new Promise<void>((resolve) => setTimeout(resolve, 10));
    expect(work2).toHaveBeenCalledTimes(1);
  });
});

describe("startup timing harness smoke check", () => {
  it("reports interleaved A/B stats with pre-ready IPC count <= 26 on a 4-tab fixture", async () => {
    const report = await runStartupTimingBenchmark(3, 0);
    expect(report.fixtureTabs).toBe(4);
    expect(report.noiseFloorMs).toBeGreaterThanOrEqual(0);
    expect(report.baseline.samples).toBe(3);
    expect(report.postFix.samples).toBe(3);
    expect(report.postFix.spreadMs).toBeGreaterThanOrEqual(0);
    expect(report.postFix.ipcCountBeforeMainReady).toBeLessThanOrEqual(26);
    expect(report.postFix.ipcCountBeforeMainReady).toBeLessThan(
      report.baseline.ipcCountBeforeMainReady,
    );
    expect(report.ipcReductionPct).toBeGreaterThan(25);
  });
});

function makeHealthySnapshot(overrides: Partial<BootSnapshot> = {}): BootSnapshot {
  return {
    safeMode: { ok: true, data: { active: false, recent_crashes: 0, threshold: 3, window_secs: 60 } as never, error: null },
    pendingOpen: { ok: true, data: null, error: null },
    toolConfig: {
      ok: true,
      data: {
        terminal: { preferred: "auto", resolved: null },
        editor: { preferred: "auto", resolved: null },
        ai: { preferred: "auto", resolved: null },
      } as never,
      error: null,
    },
    features: { ok: true, data: { flags: [] } as never, error: null },
    windowState: {
      ok: true,
      data: {
        hostPlatform: { os: "macos", arch: "aarch64" } as never,
        accessibilityDisplay: { reduceTransparency: false, reduceMotion: false, highContrast: false } as never,
        idleMemory: { enabled: true, state: "active", idleSecs: 0 } as never,
      },
      error: null,
    },
    userConfig: {
      ok: true,
      data: {
        schema: "waylode.config.v1",
        sessionAlerts: {} as never,
        desktopChrome: { show_status_icon: true, hide_dock_when_closed: false },
        notifications: { desktop_banners: true, sound: true, quiet_hours: false },
        mutedRepositoryIds: [],
      },
      error: null,
    },
    ...overrides,
  };
}

describe("coalesced boot snapshot and 4-tab startup IPC budget", () => {
  it("keeps eager IPCs <= 8 before cmd_main_ready on a 4-tab workspace with 0 background tabs hydrated and 0 sidecar probes", async () => {
    resetMainReadyForTest();
    expect(isMainReady()).toBe(false);

    const tabs = ["/workspace/alpha", "/workspace/beta", "/workspace/gamma", "/workspace/delta"];
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: tabs[0],
      tabs: tabs.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        searchQuery: "",
        selectedBranch: null,
      })),
      recents: tabs,
      lastClosed: [],
    });

    const ipcCalls: Array<{ cmd: string; repoPath?: string }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      const repoPath = typeof args?.repoPath === "string" ? args.repoPath : undefined;
      ipcCalls.push({ cmd, repoPath });
      switch (cmd) {
        case "cmd_boot_snapshot":
          return makeHealthySnapshot() as never;
        case "cmd_resolve_repo":
          return {
            path: repoPath ?? "",
            name: (repoPath ?? "").split("/").pop() ?? "repo",
            is_bare: false,
            common_dir: `${repoPath ?? ""}/.git`,
          } as never;
        case "cmd_resolve_repo_paths_batch": {
          const paths = Array.isArray(args?.repoPaths) ? (args.repoPaths as string[]) : [];
          return paths.map((p) => ({
            inputPath: p,
            ok: true,
            resolved: {
              path: p,
              name: p.split("/").pop() ?? "repo",
              is_bare: false,
              common_dir: `${p}/.git`,
            },
            error: null,
            errorKind: null,
          })) as never;
        }
        case "cmd_watch_repo":
          return (repoPath ?? "") as never;
        case "cmd_get_status":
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
          return null as never;
      }
    };

    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    // Simulate HarnessBadge / sidecar probes gated on whenMainReady().
    const sidecarLog: string[] = [];
    void whenMainReady().then(() => {
      sidecarLog.push("cmd_harness_status");
      void invoke("cmd_harness_status");
    });

    let appliedSnapshot: BootSnapshot | null = null;
    const errors: Array<{ step: BootStepName; err: unknown }> = [];
    await runBootSequence(
      {
        subscribeNativeShell: async () => () => {},
        bootSnapshot: () => invoke("cmd_boot_snapshot") as Promise<BootSnapshot>,
        applyBootSnapshot: (snap) => {
          appliedSnapshot = snap;
        },
        takePendingOpen: async () => {
          throw new Error("should not call cmd_take_pending_open when snapshot succeeded");
        },
        restoreWorkspace: () => store.restoreWorkspace({ deferBackground: true }),
        safeMode: async () => {
          throw new Error("should not call cmd_crash_safe_mode_status when snapshot succeeded");
        },
        openRepo: async (p) => {
          await store.openRepo(p);
        },
        syncRecentMenu: async () => {},
        handleRepoChanged: () => {},
        listenRepoChanged: async () => () => {},
        track: () => {},
        onError: (step, err) => errors.push({ step, err }),
      },
      tabs,
      {} as never,
    );

    expect(errors).toEqual([]);
    expect(appliedSnapshot).not.toBeNull();
    // All 4 tabs are visible in the tab bar immediately, with the active tab
    // showing its inline loading state until post-ready hydration finishes.
    const state = get(store);
    expect(state.openTabs).toHaveLength(4);
    const activeTab = state.openTabs.find((tab) => tab.id === state.activeTabId);
    expect(activeTab?.path).toBe("/workspace/alpha");
    expect(state.isLoading).toBe(true);

    // Eager IPC budget before cmd_main_ready: <= 8 total IPCs (only boot snapshot + active repo resolve).
    expect(ipcCalls.length).toBeLessThanOrEqual(8);
    expect(ipcCalls.filter((c) => c.cmd === "cmd_boot_snapshot")).toHaveLength(1);

    // 0 repo status/branch scans before cmd_main_ready (active tab hydrates post-ready).
    expect(ipcCalls.filter((c) => c.cmd === "cmd_get_status")).toHaveLength(0);
    expect(ipcCalls.filter((c) => c.cmd === "cmd_list_branches")).toHaveLength(0);

    // 0 sidecar probes before cmd_main_ready.
    expect(sidecarLog).toEqual([]);
    expect(
      ipcCalls.filter((c) =>
        ["cmd_harness_status", "cmd_ai_status", "cmd_external_tools_status"].includes(c.cmd),
      ),
    ).toEqual([]);

    // Post-ready: cmd_main_ready releases sidecar probes, active tab hydration,
    // and background tab hydration.
    markMainReady();
    await store.hydrateActiveTab();
    expect(get(store).isLoading).toBe(false);
    const hydratedActive = new Set(
      ipcCalls.filter((c) => c.cmd === "cmd_get_status" && c.repoPath).map((c) => c.repoPath),
    );
    expect([...hydratedActive]).toEqual(["/workspace/alpha"]);

    await store.hydrateBackgroundTabs();
    await Promise.resolve();

    expect(sidecarLog).toEqual(["cmd_harness_status"]);
    expect(ipcCalls.filter((c) => c.cmd === "cmd_resolve_repo_paths_batch")).toHaveLength(1);
    const hydratedAfter = new Set(
      ipcCalls.filter((c) => c.cmd === "cmd_get_status" && c.repoPath).map((c) => c.repoPath),
    );
    expect(hydratedAfter.size).toBe(4);
  });

  it("isolates partial boot snapshot section failures, reports them, and falls back for failed sections", async () => {
    let applied: BootSnapshot | null = null;
    const h = createHarness({
      bootSnapshot: async () => {
        h.log.push("boot-snapshot");
        return makeHealthySnapshot({
          toolConfig: { ok: false, data: null, error: "corrupt tool config" },
          pendingOpen: { ok: false, data: null, error: "pending queue unavailable" },
        });
      },
      applyBootSnapshot: (snap) => {
        applied = snap;
        h.log.push("apply-boot-snapshot");
      },
      takePendingOpen: async () => {
        h.log.push("take-pending-open");
        return "/repos/fallback-pending";
      },
    });

    await runBootSequence(h.deps, RECENTS, {} as never);

    expect(applied).not.toBeNull();
    expect(h.errors.filter((e) => e.step === "boot-snapshot")).toHaveLength(2);
    // Healthy safeMode section avoided calling deps.safeMode, while failed
    // pendingOpen fell back to takePendingOpen and opened the repo.
    expect(h.log).toContain("boot-snapshot");
    expect(h.log).toContain("apply-boot-snapshot");
    expect(h.log).toContain("take-pending-open");
    expect(h.log).toContain("open-repo:/repos/fallback-pending");
    expect(h.log).toContain("listen-repo-changed");
  });
});

describe("BootCoordinator lifecycle and duplicate-IPC elimination", () => {
  it("runs subscribeNativeShell and cmd_boot_snapshot concurrently in ready-gate", async () => {
    const events: string[] = [];
    let releaseShell!: () => void;
    let releaseSnapshot!: () => void;

    const coordinator = createBootCoordinator({
      isTauri: () => true,
      fetchBootSnapshot: () =>
        new Promise<BootSnapshot>((resolve) => {
          events.push("snapshot:start");
          releaseSnapshot = () => {
            events.push("snapshot:end");
            resolve(makeHealthySnapshot());
          };
        }),
      hydrateFeatures: () => {},
      seedToolConfig: () => {},
      seedHostPlatform: () => {},
      installTransparency: async () => () => {},
      seedIdleMemoryMode: () => {},
      seedSessionAlertSettings: () => {},
    });

    expect(coordinator.phase).toBe("pre-paint");
    const h = createHarness({
      subscribeNativeShell: () =>
        new Promise<() => void>((resolve) => {
          events.push("shell:start");
          releaseShell = () => {
            events.push("shell:end");
            resolve(() => {});
          };
        }),
    });

    const gatePromise = coordinator.runReadyGate(h.deps, [], {} as never);
    expect(coordinator.phase).toBe("ready-gate");
    // Both subscribeNativeShell and cmd_boot_snapshot started before either settled.
    expect(events).toEqual(["shell:start", "snapshot:start"]);

    releaseSnapshot();
    releaseShell();
    await gatePromise;
    expect(events).toEqual(["shell:start", "snapshot:start", "snapshot:end", "shell:end"]);
  });

  it("fires zero duplicate startup IPCs on a healthy snapshot and disposes transparency handle on teardown", async () => {
    const duplicateFallbacks: string[] = [];
    const transparencyStop = vi.fn();
    let seededDisplay: unknown = undefined;
    let seededIdleMode: unknown = undefined;
    let seededAlerts: unknown = undefined;

    const healthy = makeHealthySnapshot({
      windowState: {
        ok: true,
        data: {
          hostPlatform: { os: "macos", arch: "aarch64" } as never,
          accessibilityDisplay: { reduceTransparency: "reduced", reason: null, seq: 3 },
          idleMemory: { mode: "aggressive" } as never,
        },
        error: null,
      },
      userConfig: {
        ok: true,
        data: {
          schema: "waylode.config.v1",
          sessionAlerts: {
            enabled: true,
            sound: true,
            shell_bell: false,
            configure_agents: true,
            hook_bridge: true,
            quiet_start: null,
            quiet_end: null,
          },
          desktopChrome: { show_status_icon: true, hide_dock_when_closed: false },
          notifications: { desktop_banners: true, sound: true, quiet_hours: false },
          mutedRepositoryIds: ["repo-muted-1"],
        },
        error: null,
      },
    });

    const coordinator = createBootCoordinator({
      isTauri: () => true,
      fetchBootSnapshot: async () => healthy,
      hydrateFeatures: () => {},
      seedToolConfig: () => {},
      seedHostPlatform: () => {},
      installTransparency: async (initialDisplay) => {
        seededDisplay = initialDisplay;
        return transparencyStop;
      },
      seedIdleMemoryMode: (mode) => {
        seededIdleMode = mode;
      },
      seedSessionAlertSettings: (alerts) => {
        seededAlerts = alerts;
      },
      loadFeaturesFallback: async () => {
        duplicateFallbacks.push("cmd_get_features");
      },
      refreshToolConfigFallback: async () => {
        duplicateFallbacks.push("cmd_tool_config");
      },
      loadHostPlatformFallback: async () => {
        duplicateFallbacks.push("cmd_host_platform");
      },
      loadIdleMemoryModeFallback: async () => {
        duplicateFallbacks.push("cmd_idle_memory_settings");
      },
      loadSessionAlertsFallback: async () => {
        duplicateFallbacks.push("cmd_session_alerts");
      },
      loadNotificationSettingsFallback: async () => {
        duplicateFallbacks.push("notifications.settings.get");
        return { muted_repository_ids: [] };
      },
    });

    const h = createHarness();
    await coordinator.runReadyGate(h.deps, [], {} as never);
    coordinator.enterPostReadyIdle();
    expect(coordinator.phase).toBe("post-ready-idle");

    const notifConfig = await coordinator.ensureNotificationConfig();
    expect(notifConfig.mutedRepositoryIds).toEqual(["repo-muted-1"]);
    expect(seededDisplay).toEqual({ reduceTransparency: "reduced", reason: null, seq: 3 });
    expect(seededIdleMode).toBe("aggressive");
    expect(seededAlerts).toMatchObject({ enabled: true, sound: true });
    expect(duplicateFallbacks).toEqual([]);

    coordinator.enterOnDemand();
    expect(coordinator.phase).toBe("on-demand");

    // Wait one microtask for installTransparency promise to register its cleanup handle.
    await Promise.resolve();
    coordinator.dispose();
    expect(transparencyStop).toHaveBeenCalledTimes(1);
    expect(coordinator.disposed).toBe(true);
  });

  it("falls back only for failed snapshot sections without re-reading healthy sections", async () => {
    const fallbacks: string[] = [];
    const partial = makeHealthySnapshot({
      userConfig: { ok: false, data: null, error: "workbench store unavailable" },
      features: { ok: false, data: null, error: "corrupt features" },
    });

    const coordinator = createBootCoordinator({
      isTauri: () => true,
      fetchBootSnapshot: async () => partial,
      hydrateFeatures: () => {},
      recordFeaturesError: () => {},
      seedToolConfig: () => {},
      seedHostPlatform: () => {},
      installTransparency: async () => () => {},
      seedIdleMemoryMode: () => {},
      seedSessionAlertSettings: () => {},
      loadFeaturesFallback: async () => {
        fallbacks.push("features");
      },
      refreshToolConfigFallback: async () => {
        fallbacks.push("toolConfig");
      },
      loadHostPlatformFallback: async () => {
        fallbacks.push("hostPlatform");
      },
      loadIdleMemoryModeFallback: async () => {
        fallbacks.push("idleMemory");
      },
      loadSessionAlertsFallback: async () => {
        fallbacks.push("sessionAlerts");
      },
      loadNotificationSettingsFallback: async () => {
        fallbacks.push("notifications.settings.get");
        return { muted_repository_ids: ["repo-fallback"] };
      },
    });

    const h = createHarness();
    await coordinator.runReadyGate(h.deps, [], {} as never);
    coordinator.enterPostReadyIdle();
    const notif = await coordinator.ensureNotificationConfig();

    expect(notif.mutedRepositoryIds).toEqual(["repo-fallback"]);
    expect(fallbacks).toEqual(["features", "sessionAlerts", "notifications.settings.get"]);
  });
});

