// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { runBootSequence, type BootStepDeps } from "../bootSequence";
import {
  ensureHarnessProbed,
  ensureToolsStatusProbed,
  resetPostReadyForTests,
} from "../postReady";
import { createCommitDraftStore } from "../../stores/commitDraftStore";
import { createProjectionCache } from "../../repos/projection";
import { createSessionBook } from "../../repos/sessionBook";
import {
  savePersistedWorkspace,
  WORKSPACE_VERSION,
  type StorageLike,
} from "../../repos/persist";
import type { InternalState, RepoSession } from "../../repos/storeTypes";
import { createTabActions } from "../../repos/tabActions";
import { emptyWorkspace } from "../../repos/tabModel";
import { sameRepo, type PathIdentityOptions } from "../../repos/paths";

const OPTIONS: PathIdentityOptions = { caseInsensitive: false };
const FOUR_TABS = [
  "/bench/repo-alpha",
  "/bench/repo-beta",
  "/bench/repo-gamma",
  "/bench/repo-delta",
] as const;

/** Base shell IPCs issued before `cmd_main_ready` on a 4-tab cold launch (excluding tab hydration & deferred probes). */
const BASE_SHELL_IPCS = 11;

export interface TimingStats {
  samples: number;
  minMs: number;
  p50Ms: number;
  maxMs: number;
  spreadMs: number;
  ipcCountBeforeMainReady: number;
}

export interface StartupBenchmarkReport {
  fixtureTabs: number;
  noiseFloorMs: number;
  baseline: TimingStats;
  postFix: TimingStats;
  ipcReductionPct: number;
}

function memoryStorage(): StorageLike {
  const map = new Map<string, string>();
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => {
      map.set(k, v);
    },
    removeItem: (k) => {
      map.delete(k);
    },
  };
}

function seededWorkspaceStorage(): StorageLike {
  const storage = memoryStorage();
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    tabs: FOUR_TABS.map((path) => ({
      path,
      pinned: false,
      viewTab: "work" as const,
      terminalOpen: false,
      searchQuery: "",
      selectedBranch: null,
    })),
    activePath: FOUR_TABS[0],
    recents: [...FOUR_TABS],
    lastClosed: [],
  });
  return storage;
}

/** Simulates one realistic 6-IPC repository hydration batch + watch acquisition. */
async function simulateSingleTabHydration(
  recordIpc: (cmd: string) => void,
  ipcLatencyMs: number,
): Promise<void> {
  const commands = [
    "cmd_get_status",
    "cmd_list_branches",
    "cmd_list_tags",
    "cmd_repo_operation",
    "cmd_stash_list",
    "cmd_last_fetch_at",
  ];
  for (const cmd of commands) {
    recordIpc(cmd);
  }
  if (ipcLatencyMs > 0) {
    await new Promise<void>((resolve) => setTimeout(resolve, ipcLatencyMs));
  } else {
    await Promise.resolve();
  }
}

function buildFourTabBootFixture(ipcLatencyMs: number) {
  let ipcCount = 0;
  const recordIpc = (_cmd: string) => {
    ipcCount += 1;
  };
  const storage = seededWorkspaceStorage();
  let internal: InternalState = {
    workspace: emptyWorkspace(),
    sessions: {},
    workspaceError: null,
    errorNotice: null,
  };
  const sessionBook = createSessionBook((a, b) => sameRepo(a, b, OPTIONS));
  let openEpoch = 0;
  const watched = new Set<string>();

  const actions = createTabActions({
    invoke: (async (cmd: string) => {
      recordIpc(cmd);
      return null;
    }) as never,
    storage,
    options: OPTIONS,
    graph: {
      showRepo: () => {},
      loadGraph: async () => {},
      evict: () => {},
    },
    terminals: { countFor: () => 0 },
    projection: createProjectionCache(),
    sessionBook,
    commitDrafts: createCommitDraftStore(),
    watchCoordinator: {
      noteTabActivated: async () => {
        recordIpc("cmd_note_tab_activated");
      },
      admitWatch: () => ({ admitted: true, evicted: null }),
      hasWatch: (id) => watched.has(id),
      acquireWatch: async (id) => {
        recordIpc("cmd_watch_repo");
        watched.add(id);
      },
      unwatch: async () => {},
      refreshOwedFor: () => false,
      onActivated: () => {},
    },
    hydration: {
      resolvePath: async (p) => {
        recordIpc("cmd_resolve_repo");
        return { path: p, name: p, is_bare: false, common_dir: null };
      },
      resolvedFields: (_id, r) => ({
        path: r.path,
        name: r.name,
        isBare: r.is_bare,
        commonDir: r.common_dir ?? null,
      }),
      snapshotIsFresh: () => false,
      hydrate: async (id, _path, generation) => {
        await simulateSingleTabHydration(recordIpc, ipcLatencyMs);
        const live = internal.sessions[id];
        if (live && live.generation === generation) {
          internal = {
            ...internal,
            sessions: {
              ...internal.sessions,
              [id]: { ...live, hasHydrated: true, isLoading: false },
            },
          };
        }
      },
    },
    statusPoller: {
      ensure: () => {},
      stop: () => {},
      rearm: () => {},
      resetDuration: () => {},
    },
    getInternal: () => internal,
    setWorkspaceError: (workspaceError) => {
      internal = { ...internal, workspaceError };
    },
    setSessions: (sessions) => {
      internal = { ...internal, sessions };
    },
    replaceWorkspace: (workspace) => {
      internal = { ...internal, workspace };
    },
    putSession: (session) => {
      internal = {
        ...internal,
        sessions: { ...internal.sessions, [session.id]: session },
      };
    },
    activeSession: () => {
      const id = internal.workspace.activeId;
      return id ? internal.sessions[id] : undefined;
    },
    applyToSession: (id, generation, patchOrFn) => {
      const live = internal.sessions[id];
      if (!live || live.generation !== generation) return false;
      const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
      internal = {
        ...internal,
        sessions: { ...internal.sessions, [id]: { ...live, ...patch } },
      };
      return true;
    },
    bumped: (session: RepoSession) => ({
      ...session,
      generation: session.generation + 1,
      statsPending: false,
    }),
    resolveTarget: () => null,
    syncFilterFromSession: () => {},
    revealGraph: () => {},
    publish: () => {},
    holdPublish: () => () => {},
    commitEdit: () => {},
    flushPersist: () => {},
    suspendPersist: () => () => {},
    resetLoadedWorkspace: () => {},
    getOpenEpoch: () => openEpoch,
    bumpOpenEpoch: () => ++openEpoch,
    setError: () => {},
    forgetRepository: () => {},
  });

  const baseDeps = (restoreWorkspace: () => Promise<void>): BootStepDeps => ({
    subscribeNativeShell: async () => () => {},
    takePendingOpen: async () => {
      recordIpc("cmd_take_pending_open");
      return null;
    },
    restoreWorkspace,
    safeMode: async () => {
      recordIpc("cmd_safe_mode");
      return false;
    },
    openRepo: async () => {},
    syncRecentMenu: async () => {
      recordIpc("cmd_sync_recent_menu");
    },
    handleRepoChanged: () => {},
    listenRepoChanged: async () => () => {},
    track: () => {},
    onError: () => {},
  });

  return {
    actions,
    baseDeps,
    recordIpc,
    getIpcCount: () => ipcCount,
  };
}

/** Baseline (pre-fix): awaits all 4 tabs + eager sidecar/tools probes before `cmd_main_ready`. */
export async function runBaselineBoot(
  ipcLatencyMs: number,
): Promise<{ elapsedMs: number; ipcCount: number }> {
  resetPostReadyForTests();
  const fixture = buildFourTabBootFixture(ipcLatencyMs);
  const started = performance.now();
  for (let i = 0; i < BASE_SHELL_IPCS; i += 1) fixture.recordIpc("base_shell");
  // Pre-fix eager mount probes before cmd_main_ready.
  ensureHarnessProbed(async () => {
    fixture.recordIpc("cmd_harness_status");
    fixture.recordIpc("cmd_ai_status");
  });
  ensureToolsStatusProbed(async () => {
    fixture.recordIpc("cmd_tools_status");
  });
  await runBootSequence(
    fixture.baseDeps(async () => {
      await fixture.actions.restoreWorkspace();
      // Pre-fix: background tabs were awaited sequentially inside restoreWorkspace.
      await fixture.actions.hydrateBackgroundTabs();
    }),
    [...FOUR_TABS],
    {} as never,
  );
  fixture.recordIpc("cmd_main_ready");
  return {
    elapsedMs: performance.now() - started,
    ipcCount: fixture.getIpcCount(),
  };
}

/** Post-fix: awaits only active tab before `cmd_main_ready`; defers background tabs and probes. */
export async function runPostFixBoot(
  ipcLatencyMs: number,
): Promise<{ elapsedMs: number; ipcCount: number }> {
  resetPostReadyForTests();
  const fixture = buildFourTabBootFixture(ipcLatencyMs);
  const started = performance.now();
  for (let i = 0; i < BASE_SHELL_IPCS; i += 1) fixture.recordIpc("base_shell");
  await runBootSequence(
    fixture.baseDeps(() => fixture.actions.restoreWorkspace()),
    [...FOUR_TABS],
    {} as never,
  );
  fixture.recordIpc("cmd_main_ready");
  const elapsedMs = performance.now() - started;
  const ipcCount = fixture.getIpcCount();
  // Post-ready work runs after cmd_main_ready has already resolved.
  void fixture.actions.hydrateBackgroundTabs();
  return { elapsedMs, ipcCount };
}

function summarize(times: readonly number[], ipcCountBeforeMainReady: number): TimingStats {
  const sorted = [...times].sort((a, b) => a - b);
  const minMs = sorted[0] ?? 0;
  const maxMs = sorted[sorted.length - 1] ?? 0;
  const p50Ms = sorted[Math.floor(sorted.length / 2)] ?? 0;
  return {
    samples: sorted.length,
    minMs,
    p50Ms,
    maxMs,
    spreadMs: maxMs - minMs,
    ipcCountBeforeMainReady,
  };
}

/**
 * Interleaved A/B startup timing harness measuring min-of-N, spread, noise floor,
 * and pre-`cmd_main_ready` IPC count on a 4-tab workspace fixture.
 */
export async function runStartupTimingBenchmark(
  samples = 7,
  ipcLatencyMs = 0,
): Promise<StartupBenchmarkReport> {
  // Estimate timer noise floor over empty resolved microtasks.
  const noiseSamples: number[] = [];
  for (let i = 0; i < Math.max(5, samples); i += 1) {
    const t0 = performance.now();
    await Promise.resolve();
    noiseSamples.push(performance.now() - t0);
  }
  const noiseFloorMs = Math.min(...noiseSamples);

  // Warmup round.
  await runBaselineBoot(ipcLatencyMs);
  await runPostFixBoot(ipcLatencyMs);

  const baselineTimes: number[] = [];
  const postFixTimes: number[] = [];
  let baselineIpcs = 0;
  let postFixIpcs = 0;

  // Interleaved A/B / B/A rounds to cancel host drift.
  for (let i = 0; i < samples; i += 1) {
    if (i % 2 === 0) {
      const a = await runBaselineBoot(ipcLatencyMs);
      const b = await runPostFixBoot(ipcLatencyMs);
      baselineTimes.push(a.elapsedMs);
      postFixTimes.push(b.elapsedMs);
      baselineIpcs = a.ipcCount;
      postFixIpcs = b.ipcCount;
    } else {
      const b = await runPostFixBoot(ipcLatencyMs);
      const a = await runBaselineBoot(ipcLatencyMs);
      baselineTimes.push(a.elapsedMs);
      postFixTimes.push(b.elapsedMs);
      baselineIpcs = a.ipcCount;
      postFixIpcs = b.ipcCount;
    }
  }

  const baseline = summarize(baselineTimes, baselineIpcs);
  const postFix = summarize(postFixTimes, postFixIpcs);
  const ipcReductionPct =
    baselineIpcs > 0 ? ((baselineIpcs - postFixIpcs) / baselineIpcs) * 100 : 0;

  return {
    fixtureTabs: FOUR_TABS.length,
    noiseFloorMs,
    baseline,
    postFix,
    ipcReductionPct,
  };
}
