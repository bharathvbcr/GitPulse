// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Frontend startup boot timing harness: interleaved A/B benchmark on a 4-tab
 * workspace fixture comparing:
 *   - baseline: uncoalesced static boot IPCs + eager 4-tab hydration + eager sidecar probes
 *   - coalesced: single `cmd_boot_snapshot` + active-tab-only restore (`deferBackground: true`)
 *     + deferred sidecar probes (gated behind `cmd_main_ready`)
 *
 * Run in smoke mode:
 *   bun run scripts/boot-sequence-bench.ts --smoke
 */
import { performance } from "node:perf_hooks";
import { writable } from "svelte/store";
import { runBootSequence } from "../src/lib/boot/bootSequence";
import type { BootSnapshot } from "../src/lib/boot/bootSnapshot";
import { markMainReady, resetMainReadyForTest, whenMainReady } from "../src/lib/boot/bootReady";
import { fetchSpendSummaryWhenReady } from "../src/lib/insights/spendHud";
import { createRepoStore, type InvokeFn } from "../src/lib/stores/repoStore";
import { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } from "../src/lib/repos/persist";

const FOUR_TABS = [
  "/workspace/repo-alpha",
  "/workspace/repo-beta",
  "/workspace/repo-gamma",
  "/workspace/repo-delta",
];

const STATIC_SHELL_BASELINE_COMMANDS = [
  "cmd_crash_safe_mode_status",
  "cmd_take_pending_open",
  "cmd_tool_config_get",
  "cmd_features",
  "cmd_host_platform",
  "cmd_get_accessibility_display",
  "cmd_idle_memory_status",
  "cmd_config_export",
  "cmd_mods_list",
] as const;

const EAGER_SIDECAR_BASELINE_COMMANDS = [
  "cmd_harness_status",
  "cmd_ai_status",
  "cmd_external_tools_status",
] as const;

function makeBootSnapshot(): BootSnapshot {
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
  };
}

function makeWorkspaceStorage() {
  const storage = memoryStorage();
  savePersistedWorkspace(storage, {
    version: WORKSPACE_VERSION,
    activePath: FOUR_TABS[0],
    tabs: FOUR_TABS.map((path) => ({
      path,
      pinned: false,
      viewTab: "work" as const,
      searchQuery: "",
      selectedBranch: null,
    })),
    recents: FOUR_TABS,
    lastClosed: [],
  });
  return storage;
}

function createMockBackend() {
  const calls: Array<{ cmd: string; repoPath?: string }> = [];
  const callIpc: InvokeFn = async (cmd, args) => {
    const repoPath = typeof args?.repoPath === "string" ? args.repoPath : undefined;
    calls.push({ cmd, repoPath });
    switch (cmd) {
      case "cmd_boot_snapshot":
        return makeBootSnapshot() as never;
      case "cmd_resolve_repo":
        return {
          path: repoPath ?? "",
          name: (repoPath ?? "").split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${repoPath ?? ""}/.git`,
        } as never;
      case "cmd_watch_repo":
        return (repoPath ?? "") as never;
      case "cmd_get_status":
        return [] as never;
      case "cmd_list_branches":
        return [{ name: "main", is_head: true, is_remote: false }] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_branch_stats":
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      case "cmd_spend_summary":
        return {
          repo_path: repoPath ?? "",
          period_ym: "2026-12",
          pricing_source: "bundled",
          today_cost_usd: 0,
          today_cost_nano_usd: 0,
          month_cost_usd: 0,
          month_cost_nano_usd: 0,
          total_input_tokens: 0,
          total_output_tokens: 0,
          total_cache_read_tokens: 0,
          total_cache_creation_tokens: 0,
          sessions: [],
          breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null, enforce: false },
          breaker_status: { armed: false, tripped: false, daily_tripped: false, tripped_sessions: [] },
        } as never;
      default:
        return null as never;
    }
  };
  return { callIpc, calls };
}

function makeRepoStore(invoke: InvokeFn, storage: ReturnType<typeof memoryStorage>) {
  return createRepoStore({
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
}

async function runBaselinePreReady(): Promise<{ elapsedMs: number; ipcCount: number; hydratedTabs: number; sidecarProbes: number; spendScans: number }> {
  const { callIpc, calls } = createMockBackend();
  const store = makeRepoStore(callIpc, makeWorkspaceStorage());
  const start = performance.now();

  // Baseline: uncoalesced shell IPCs + eager sidecar probes + eager spend HUD scan + eager 4-tab restore.
  await Promise.all([
    ...STATIC_SHELL_BASELINE_COMMANDS.map((cmd) => callIpc(cmd)),
    ...EAGER_SIDECAR_BASELINE_COMMANDS.map((cmd) => callIpc(cmd)),
    callIpc("cmd_spend_summary", { repoPath: FOUR_TABS[0] }),
  ]);
  await runBootSequence(
    {
      subscribeNativeShell: async () => () => {},
      takePendingOpen: async () => (await callIpc("cmd_take_pending_open")) as string | null,
      restoreWorkspace: () => store.restoreWorkspace({ deferBackground: false }),
      safeMode: async () => {
        await callIpc("cmd_crash_safe_mode_status");
        return false;
      },
      openRepo: async (p) => {
        await store.openRepo(p);
      },
      syncRecentMenu: async () => {},
      handleRepoChanged: () => {},
      listenRepoChanged: async () => () => {},
      track: () => {},
      onError: (_step, err) => {
        throw err;
      },
    },
    FOUR_TABS,
    {} as never,
  );

  const elapsedMs = performance.now() - start;
  const hydratedTabs = new Set(calls.filter((c) => c.cmd === "cmd_get_status" && c.repoPath).map((c) => c.repoPath)).size;
  const sidecarProbes = calls.filter((c) => (EAGER_SIDECAR_BASELINE_COMMANDS as readonly string[]).includes(c.cmd)).length;
  const spendScans = calls.filter((c) => c.cmd === "cmd_spend_summary").length;
  return { elapsedMs, ipcCount: calls.length, hydratedTabs, sidecarProbes, spendScans };
}

async function runCoalescedPreReady(): Promise<{ elapsedMs: number; ipcCount: number; hydratedTabs: number; sidecarProbes: number; spendScans: number }> {
  resetMainReadyForTest();
  const { callIpc, calls } = createMockBackend();
  const store = makeRepoStore(callIpc, makeWorkspaceStorage());
  let deferredSidecarRan = false;
  void whenMainReady().then(() => {
    deferredSidecarRan = true;
    void callIpc("cmd_harness_status");
  });
  const deferredSpend = fetchSpendSummaryWhenReady(
    FOUR_TABS[0],
    () => true,
    (repoPath) => callIpc("cmd_spend_summary", { repoPath }) as Promise<never>,
  );

  const start = performance.now();
  await runBootSequence(
    {
      subscribeNativeShell: async () => () => {},
      bootSnapshot: () => callIpc("cmd_boot_snapshot") as Promise<BootSnapshot>,
      applyBootSnapshot: () => {},
      takePendingOpen: async () => {
        throw new Error("should not fall back when snapshot succeeds");
      },
      restoreWorkspace: () => store.restoreWorkspace({ deferBackground: true }),
      safeMode: async () => {
        throw new Error("should not fall back when snapshot succeeds");
      },
      openRepo: async (p) => {
        await store.openRepo(p);
      },
      syncRecentMenu: async () => {},
      handleRepoChanged: () => {},
      listenRepoChanged: async () => () => {},
      track: () => {},
      onError: (_step, err) => {
        throw err;
      },
    },
    FOUR_TABS,
    {} as never,
  );

  const elapsedMs = performance.now() - start;
  const preReadyIpcCount = calls.length;
  const hydratedTabs = new Set(calls.filter((c) => c.cmd === "cmd_get_status" && c.repoPath).map((c) => c.repoPath)).size;
  const sidecarProbes = calls.filter((c) => (EAGER_SIDECAR_BASELINE_COMMANDS as readonly string[]).includes(c.cmd)).length;
  const spendScans = calls.filter((c) => c.cmd === "cmd_spend_summary").length;
  if (deferredSidecarRan) {
    throw new Error("deferred probe ran before cmd_main_ready");
  }
  if (spendScans !== 0) {
    throw new Error(`cmd_spend_summary ran ${spendScans} time(s) before cmd_main_ready`);
  }
  markMainReady();
  await deferredSpend;
  return { elapsedMs, ipcCount: preReadyIpcCount, hydratedTabs, sidecarProbes, spendScans };
}

function summarize(name: string, samples: number[], ipcCount: number, hydratedTabs: number, sidecarProbes: number, spendScans = 0) {
  const sorted = [...samples].sort((a, b) => a - b);
  const min = sorted[0];
  const p50 = sorted[Math.floor((sorted.length - 1) * 0.5)];
  const max = sorted[sorted.length - 1];
  const spread = max - min;
  return { name, n: sorted.length, min, p50, max, spread, ipcCount, hydratedTabs, sidecarProbes, spendScans };
}

async function main() {
  const smoke = process.argv.includes("--smoke");
  const warmup = smoke ? 1 : 3;
  const rounds = smoke ? 3 : 15;

  const noiseSamples: number[] = [];
  const baselineSamples: number[] = [];
  const coalescedSamples: number[] = [];
  let baselineStats = { ipcCount: 0, hydratedTabs: 0, sidecarProbes: 0, spendScans: 0 };
  let coalescedStats = { ipcCount: 0, hydratedTabs: 0, sidecarProbes: 0, spendScans: 0 };

  for (let i = 0; i < warmup; i++) {
    await runBaselinePreReady();
    await runCoalescedPreReady();
  }

  // Interleaved A/B rounds with rotating order so host drift lands evenly.
  for (let r = 0; r < rounds; r++) {
    const t0 = performance.now();
    noiseSamples.push(performance.now() - t0);

    if (r % 2 === 0) {
      const b = await runBaselinePreReady();
      baselineSamples.push(b.elapsedMs);
      baselineStats = b;
      const c = await runCoalescedPreReady();
      coalescedSamples.push(c.elapsedMs);
      coalescedStats = c;
    } else {
      const c = await runCoalescedPreReady();
      coalescedSamples.push(c.elapsedMs);
      coalescedStats = c;
      const b = await runBaselinePreReady();
      baselineSamples.push(b.elapsedMs);
      baselineStats = b;
    }
  }

  const rows = [
    summarize("noise_floor", noiseSamples, 0, 0, 0, 0),
    summarize("baseline_4tab_pre_ready", baselineSamples, baselineStats.ipcCount, baselineStats.hydratedTabs, baselineStats.sidecarProbes, baselineStats.spendScans),
    summarize("coalesced_4tab_pre_ready", coalescedSamples, coalescedStats.ipcCount, coalescedStats.hydratedTabs, coalescedStats.sidecarProbes, coalescedStats.spendScans),
  ];

  console.log(`bench    : bootSequence (${smoke ? "smoke" : "full"}, rounds=${rounds}, warmup=${warmup})`);
  console.log("row                       n    min(ms)    p50(ms)    max(ms)  spread(ms)  ipcs  hydratedTabs  sidecarProbes  spendScans");
  console.log("-".repeat(120));
  for (const row of rows) {
    console.log(
      `${row.name.padEnd(25)} ${String(row.n).padStart(2)} ${row.min.toFixed(3).padStart(10)} ${row.p50.toFixed(3).padStart(10)} ${row.max.toFixed(3).padStart(10)} ${row.spread.toFixed(3).padStart(11)} ${String(row.ipcCount).padStart(5)} ${String(row.hydratedTabs).padStart(13)} ${String(row.sidecarProbes).padStart(14)} ${String(row.spendScans).padStart(11)}`,
    );
  }

  if (coalescedStats.ipcCount > 8) {
    throw new Error(`Expected <= 8 eager IPCs before cmd_main_ready, got ${coalescedStats.ipcCount}`);
  }
  if (coalescedStats.hydratedTabs !== 1) {
    throw new Error(`Expected exactly 1 active tab hydrated before cmd_main_ready, got ${coalescedStats.hydratedTabs}`);
  }
  if (coalescedStats.sidecarProbes !== 0) {
    throw new Error(`Expected 0 deferred tool probes before cmd_main_ready, got ${coalescedStats.sidecarProbes}`);
  }
  if (coalescedStats.spendScans !== 0) {
    throw new Error(`Expected 0 spend scans before cmd_main_ready, got ${coalescedStats.spendScans}`);
  }

  // --- Section 2: Active-tab activation (serial watch-before-hydrate vs parallel Promise.all) ---
  const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
  const simLatencyMs = smoke ? 1 : 2;
  const runSerialActivate = async () => {
    const t0 = performance.now();
    await sleep(simLatencyMs); // cmd_note_tab_activated
    await sleep(simLatencyMs); // cmd_watch_repo
    await sleep(simLatencyMs); // hydration.hydrate
    return performance.now() - t0;
  };
  const runParallelActivate = async () => {
    const { callIpc } = createMockBackend();
    const delayedIpc: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_note_tab_activated" || cmd === "cmd_watch_repo" || cmd === "cmd_get_status") {
        await sleep(simLatencyMs);
      }
      return callIpc(cmd, args);
    };
    const store = makeRepoStore(delayedIpc, makeWorkspaceStorage());
    await store.restoreWorkspace({ deferBackground: true });
    let targetId = "";
    const unsub = store.subscribe((state) => {
      targetId = state.openTabs.find((tab) => tab.path === FOUR_TABS[1])?.id ?? "";
    });
    unsub();
    const t0 = performance.now();
    await store.activateTab(targetId);
    return performance.now() - t0;
  };

  const actNoise: number[] = [];
  const serialActSamples: number[] = [];
  const parallelActSamples: number[] = [];
  for (let r = 0; r < rounds; r++) {
    const t0 = performance.now();
    actNoise.push(performance.now() - t0);
    if (r % 2 === 0) {
      serialActSamples.push(await runSerialActivate());
      parallelActSamples.push(await runParallelActivate());
    } else {
      parallelActSamples.push(await runParallelActivate());
      serialActSamples.push(await runSerialActivate());
    }
  }

  // --- Section 3: 24-background-tab full vs badge-only ("status") hydration ---
  const TWENTY_FIVE_TABS = Array.from({ length: 25 }, (_, i) => `/workspace/bg-repo-${i}`);
  const make25Storage = () => {
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: TWENTY_FIVE_TABS[0],
      tabs: TWENTY_FIVE_TABS.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        searchQuery: "",
        selectedBranch: null,
      })),
      recents: TWENTY_FIVE_TABS,
      lastClosed: [],
    });
    return storage;
  };

  const runBgFullBaseline = async () => {
    const { callIpc, calls } = createMockBackend();
    const t0 = performance.now();
    // Baseline simulated: 24 background tabs each run watch + 5 full snapshot IPCs + branch stats (7 IPCs/tab = 168).
    await Promise.all(
      TWENTY_FIVE_TABS.slice(1).map(async (repoPath) => {
        await callIpc("cmd_watch_repo", { repoPath });
        await Promise.all([
          callIpc("cmd_get_status", { repoPath }),
          callIpc("cmd_list_branches", { repoPath }),
          callIpc("cmd_list_tags", { repoPath }),
          callIpc("cmd_repo_operation", { repoPath }),
          callIpc("cmd_stash_list", { repoPath }),
        ]);
        await callIpc("cmd_branch_stats", { repoPath });
      }),
    );
    return { elapsedMs: performance.now() - t0, ipcCount: calls.length };
  };

  const runBgBadgeOnly = async () => {
    const { callIpc, calls } = createMockBackend();
    const store = makeRepoStore(callIpc, make25Storage());
    await store.restoreWorkspace({ deferBackground: true });
    calls.length = 0;
    const t0 = performance.now();
    await store.hydrateBackgroundTabs();
    const elapsedMs = performance.now() - t0;
    const bgCalls = calls.filter((c) => c.repoPath && c.repoPath !== TWENTY_FIVE_TABS[0]);
    return { elapsedMs, ipcCount: bgCalls.length };
  };

  const bgFullSamples: number[] = [];
  const bgBadgeSamples: number[] = [];
  let bgFullIpcs = 0;
  let bgBadgeIpcs = 0;
  for (let r = 0; r < rounds; r++) {
    if (r % 2 === 0) {
      const f = await runBgFullBaseline();
      bgFullSamples.push(f.elapsedMs);
      bgFullIpcs = f.ipcCount;
      const b = await runBgBadgeOnly();
      bgBadgeSamples.push(b.elapsedMs);
      bgBadgeIpcs = b.ipcCount;
    } else {
      const b = await runBgBadgeOnly();
      bgBadgeSamples.push(b.elapsedMs);
      bgBadgeIpcs = b.ipcCount;
      const f = await runBgFullBaseline();
      bgFullSamples.push(f.elapsedMs);
      bgFullIpcs = f.ipcCount;
    }
  }

  const extraRows = [
    summarize("activate_noise_floor", actNoise, 0, 0, 0),
    summarize("activate_serial_baseline", serialActSamples, 3, 1, 0),
    summarize("activate_parallel_fixed", parallelActSamples, 3, 1, 0),
    summarize("bg_24tab_full_baseline", bgFullSamples, bgFullIpcs, 24, 0),
    summarize("bg_24tab_badge_only", bgBadgeSamples, bgBadgeIpcs, 24, 0),
  ];

  console.log("");
  console.log("row                       n    min(ms)    p50(ms)    max(ms)  spread(ms)  ipcs  hydratedTabs  sidecarProbes");
  console.log("-".repeat(108));
  for (const row of extraRows) {
    console.log(
      `${row.name.padEnd(25)} ${String(row.n).padStart(2)} ${row.min.toFixed(3).padStart(10)} ${row.p50.toFixed(3).padStart(10)} ${row.max.toFixed(3).padStart(10)} ${row.spread.toFixed(3).padStart(11)} ${String(row.ipcCount).padStart(5)} ${String(row.hydratedTabs).padStart(13)} ${String(row.sidecarProbes).padStart(14)}`,
    );
  }

  if (bgFullIpcs < 140) {
    throw new Error(`Expected baseline 24-tab full hydration >= 140 IPCs, got ${bgFullIpcs}`);
  }
  if (bgBadgeIpcs > 48) {
    throw new Error(`Expected badge-only 24-tab hydration <= 48 IPCs, got ${bgBadgeIpcs}`);
  }
  process.exit(0);
}

await main();
