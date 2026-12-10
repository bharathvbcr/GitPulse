import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { createRepoPanelCache } from "../panels/repoPanelCache";
import {
  activeScanBackoff,
  clearScanFailure,
  createScanJoin,
  isScanStale,
  noteScanFailure,
  scheduleAutoScan,
  type AutoScanBackoff,
} from "../runtime/autoScan";
import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import {
  githubAlertsCache,
  loadGithubAlerts,
} from "./githubAlerts";
import {
  parseDepsHealthReport,
  type CodeScanningReport,
  type DependabotReport,
  type DepsHealthReport,
} from "./types";
import { getCodeintelStatus, getDeadSymbols } from "../codeintel/client";
import type { CodeintelDeadSymbol, CodeintelStatus } from "../codeintel/types";
import type { SecretsReport } from "../secrets/types";
import { formatError } from "../ui/formatError";
import { reportPanelError } from "../diagnostics/report";
import { currentRepoPath } from "../stores/repoStore";

export interface DependabotFreshness {
  iso: string;
  label: string;
}

/** An unambiguous machine timestamp plus a local-time label for the UI. */
export function dependabotFreshness(checkedAt: number): DependabotFreshness {
  const checked = new Date(checkedAt);
  return {
    iso: checked.toISOString(),
    label: checked.toLocaleString(),
  };
}

export interface CodeQualitySnapshot {
  codegraph: CodeintelStatus | null;
  codegraphReadError: string | null;
  deadSymbols: CodeintelDeadSymbol[];
  deadSymbolsAvailable: boolean;
  deadSymbolsReason: string | null;
  deadSymbolsTotal: number;
  deadSymbolsTruncated: boolean;
  deadSymbolsIncomplete: string | null;
  scannedAtMs: number;
}

interface DepsCacheEntry {
  deps: DepsHealthReport;
  scannedAtMs: number;
}

export interface HealthScanState {
  repoPath: string | null;
  report: DepsHealthReport | null;
  reportPath: string | null;
  loading: boolean;
  pending: boolean;
  errorMsg: string | null;
  held: AutoScanBackoff | null;

  dependabot: DependabotReport | null;
  dependabotCheckedAt: number | null;
  dependabotRequestFailed: boolean;
  codeScanning: CodeScanningReport | null;
  codeScanningCheckedAt: number | null;
  codeScanningRequestFailed: boolean;
  checkingGithub: boolean;

  codegraph: CodeintelStatus | null;
  codegraphReadError: string | null;
  deadSymbols: CodeintelDeadSymbol[];
  deadSymbolsAvailable: boolean;
  deadSymbolsReason: string | null;
  deadSymbolsTotal: number;
  deadSymbolsTruncated: boolean;
  deadSymbolsIncomplete: string | null;
  codeQualityLoading: boolean;
  codeQualityPath: string | null;

  secretsReport: SecretsReport | null;
}

const EMPTY_STATE: HealthScanState = {
  repoPath: null,
  report: null,
  reportPath: null,
  loading: false,
  pending: false,
  errorMsg: null,
  held: null,

  dependabot: null,
  dependabotCheckedAt: null,
  dependabotRequestFailed: false,
  codeScanning: null,
  codeScanningCheckedAt: null,
  codeScanningRequestFailed: false,
  checkingGithub: false,

  codegraph: null,
  codegraphReadError: null,
  deadSymbols: [],
  deadSymbolsAvailable: false,
  deadSymbolsReason: null,
  deadSymbolsTotal: 0,
  deadSymbolsTruncated: false,
  deadSymbolsIncomplete: null,
  codeQualityLoading: false,
  codeQualityPath: null,

  secretsReport: null,
};

const depsCache = createRepoPanelCache<DepsCacheEntry>();
const codeQualityCache = createRepoPanelCache<CodeQualitySnapshot>();

const inflightAudits = createScanJoin<DepsHealthReport>();
const inflightCodeQuality = createScanJoin<CodeQualitySnapshot>();

let depsInflight: AsyncGuard | null = null;
let githubInflight: AsyncGuard | null = null;
let codeQualityInflight: AsyncGuard | null = null;
let cancelPendingDeps: (() => void) | null = null;
let pendingDepsPath: string | null = null;

function stopPendingDeps() {
  cancelPendingDeps?.();
  cancelPendingDeps = null;
  pendingDepsPath = null;
}

const store = writable<HealthScanState>({ ...EMPTY_STATE });

function patchState(partial: Partial<HealthScanState>) {
  store.update((state) => ({ ...state, ...partial }));
}

function hydrateForRepo(path: string | null) {
  const current = get(store);
  if (current.repoPath === path) return;

  stopPendingDeps();
  depsInflight?.cancel();
  githubInflight?.cancel();
  codeQualityInflight?.cancel();

  if (!path) {
    store.set({ ...EMPTY_STATE });
    return;
  }

  const cachedDeps = depsCache.get(path);
  const cachedGithub = githubAlertsCache.get(path);
  const cachedQuality = codeQualityCache.get(path);

  store.set({
    ...EMPTY_STATE,
    repoPath: path,
    report: cachedDeps?.deps ?? null,
    reportPath: cachedDeps ? path : null,
    dependabot: cachedGithub?.dependabot ?? null,
    dependabotCheckedAt: cachedGithub?.checkedAt ?? null,
    dependabotRequestFailed: cachedGithub?.dependabotRequestFailed ?? false,
    codeScanning: cachedGithub?.codeScanning ?? null,
    codeScanningCheckedAt: cachedGithub?.checkedAt ?? null,
    codeScanningRequestFailed: cachedGithub?.codeScanningRequestFailed ?? false,
    codegraph: cachedQuality?.codegraph ?? null,
    codegraphReadError: cachedQuality?.codegraphReadError ?? null,
    deadSymbols: cachedQuality?.deadSymbols ?? [],
    deadSymbolsAvailable: cachedQuality?.deadSymbolsAvailable ?? false,
    deadSymbolsReason: cachedQuality?.deadSymbolsReason ?? null,
    deadSymbolsTotal: cachedQuality?.deadSymbolsTotal ?? 0,
    deadSymbolsTruncated: cachedQuality?.deadSymbolsTruncated ?? false,
    deadSymbolsIncomplete: cachedQuality?.deadSymbolsIncomplete ?? null,
    codeQualityPath: cachedQuality ? path : null,
  });
}

async function runDepsScan(path: string, force = false): Promise<void> {
  hydrateForRepo(path);
  if (!force) {
    const cached = depsCache.get(path);
    if (cached && !isScanStale(cached.scannedAtMs, Date.now())) {
      patchState({
        report: cached.deps,
        reportPath: path,
        loading: false,
        pending: false,
        errorMsg: null,
        held: null,
      });
      return;
    }
  }

  stopPendingDeps();
  depsInflight?.cancel();
  const guard = createAsyncGuard();
  depsInflight = guard;

  patchState({ loading: true, pending: false, errorMsg: null, held: null });

  try {
    const deps = await inflightAudits.run(path, () =>
      invoke("cmd_scan_deps_health", { repoPath: path }).then(parseDepsHealthReport),
    );
    clearScanFailure(`deps:${path}`);
    depsCache.set(path, { deps, scannedAtMs: Date.now() });
    if (!guard.isLive() || get(store).repoPath !== path) return;
    patchState({
      report: deps,
      reportPath: path,
      errorMsg: null,
      held: null,
    });
  } catch (err: unknown) {
    const msg = reportPanelError("health", err);
    noteScanFailure(`deps:${path}`, msg);
    if (!guard.isLive() || get(store).repoPath !== path) return;
    const held = activeScanBackoff(`deps:${path}`);
    const state = get(store);
    patchState({
      errorMsg: msg,
      held,
      ...(state.reportPath !== path ? { report: null, reportPath: null } : {}),
    });
  } finally {
    if (guard.isLive() && get(store).repoPath === path) {
      patchState({ loading: false });
    }
  }
}

function ensureDepsScan(path: string | null): void {
  hydrateForRepo(path);
  if (!path) return;

  const cached = depsCache.get(path);
  if (cached && !isScanStale(cached.scannedAtMs, Date.now())) {
    return;
  }

  if (inflightAudits.has(path)) {
    void runDepsScan(path, true);
    return;
  }

  const backoff = activeScanBackoff(`deps:${path}`);
  if (backoff) {
    patchState({ held: backoff, errorMsg: backoff.reason });
    return;
  }

  if (pendingDepsPath === path && cancelPendingDeps) return;

  stopPendingDeps();
  pendingDepsPath = path;
  patchState({ pending: true });
  cancelPendingDeps = scheduleAutoScan({
    key: `deps:${path}`,
    stillNeeded: () => get(currentRepoPath) === path,
    run: () => {
      pendingDepsPath = null;
      cancelPendingDeps = null;
      void runDepsScan(path);
    },
  });
}

async function runGithubScan(
  path: string,
  options?: { force?: boolean },
): Promise<void> {
  hydrateForRepo(path);
  githubInflight?.cancel();
  const guard = createAsyncGuard();
  githubInflight = guard;
  patchState({ checkingGithub: true });
  try {
    const snapshot = await loadGithubAlerts(path, {
      force: options?.force === true,
    });
    if (!guard.isLive() || get(store).repoPath !== path) return;
    patchState({
      dependabot: snapshot.dependabot,
      dependabotCheckedAt: snapshot.checkedAt,
      dependabotRequestFailed: snapshot.dependabotRequestFailed,
      codeScanning: snapshot.codeScanning,
      codeScanningCheckedAt: snapshot.checkedAt,
      codeScanningRequestFailed: snapshot.codeScanningRequestFailed,
    });
  } finally {
    if (guard.isLive() && get(store).repoPath === path) {
      patchState({ checkingGithub: false });
    }
  }
}

async function fetchCodeQualitySnapshot(path: string): Promise<CodeQualitySnapshot> {
  const [dead, graph] = await Promise.allSettled([
    getDeadSymbols(path),
    getCodeintelStatus(path),
  ]);

  let deadSymbols: CodeintelDeadSymbol[] = [];
  let deadSymbolsAvailable = false;
  let deadSymbolsTotal = 0;
  let deadSymbolsTruncated = false;
  let deadSymbolsIncomplete: string | null = null;
  let deadSymbolsReason: string | null = null;

  if (dead.status === "fulfilled") {
    deadSymbolsAvailable = dead.value.available;
    deadSymbols = dead.value.available ? dead.value.items : [];
    deadSymbolsTotal = dead.value.available
      ? Math.max(dead.value.total ?? 0, dead.value.items.length)
      : 0;
    deadSymbolsTruncated = dead.value.available && dead.value.truncated === true;
    deadSymbolsIncomplete = dead.value.available
      ? dead.value.walk_incomplete?.trim() || null
      : null;
    deadSymbolsReason = dead.value.available
      ? null
      : (dead.value.reason ?? "dead-symbol query unavailable");
  } else {
    deadSymbolsReason = formatError(dead.reason);
  }

  const codegraphReadError =
    graph.status === "fulfilled" ? null : formatError(graph.reason);
  const codegraph: CodeintelStatus =
    graph.status === "fulfilled"
      ? graph.value
      : {
          available: false,
          db_path: "",
          reason: codegraphReadError ?? undefined,
        };

  return {
    codegraph,
    codegraphReadError,
    deadSymbols,
    deadSymbolsAvailable,
    deadSymbolsReason,
    deadSymbolsTotal,
    deadSymbolsTruncated,
    deadSymbolsIncomplete,
    scannedAtMs: Date.now(),
  };
}

async function runCodeQualityScan(path: string, force = false): Promise<void> {
  hydrateForRepo(path);
  if (!force) {
    const cached = codeQualityCache.get(path);
    if (cached && !isScanStale(cached.scannedAtMs, Date.now())) {
      patchState({
        codegraph: cached.codegraph,
        codegraphReadError: cached.codegraphReadError,
        deadSymbols: cached.deadSymbols,
        deadSymbolsAvailable: cached.deadSymbolsAvailable,
        deadSymbolsReason: cached.deadSymbolsReason,
        deadSymbolsTotal: cached.deadSymbolsTotal,
        deadSymbolsTruncated: cached.deadSymbolsTruncated,
        deadSymbolsIncomplete: cached.deadSymbolsIncomplete,
        codeQualityLoading: false,
        codeQualityPath: path,
      });
      return;
    }
  }

  codeQualityInflight?.cancel();
  const guard = createAsyncGuard();
  codeQualityInflight = guard;
  patchState({ codeQualityLoading: true });

  try {
    const snapshot = await inflightCodeQuality.run(path, () =>
      fetchCodeQualitySnapshot(path),
    );
    codeQualityCache.set(path, snapshot);
    if (!guard.isLive() || get(store).repoPath !== path) return;
    patchState({
      codegraph: snapshot.codegraph,
      codegraphReadError: snapshot.codegraphReadError,
      deadSymbols: snapshot.deadSymbols,
      deadSymbolsAvailable: snapshot.deadSymbolsAvailable,
      deadSymbolsReason: snapshot.deadSymbolsReason,
      deadSymbolsTotal: snapshot.deadSymbolsTotal,
      deadSymbolsTruncated: snapshot.deadSymbolsTruncated,
      deadSymbolsIncomplete: snapshot.deadSymbolsIncomplete,
      codeQualityPath: path,
    });
  } finally {
    if (guard.isLive() && get(store).repoPath === path) {
      patchState({ codeQualityLoading: false });
    }
  }
}

function ensureCodeQualityScan(path: string | null): void {
  hydrateForRepo(path);
  if (!path) return;

  const cached = codeQualityCache.get(path);
  if (cached && !isScanStale(cached.scannedAtMs, Date.now())) {
    return;
  }

  void runCodeQualityScan(path);
}

export const healthScanStore = {
  subscribe: store.subscribe,
  syncRepo: hydrateForRepo,
  ensureDepsScan,
  scanDeps: (path: string) => runDepsScan(path, true),
  scanGithubAlerts: runGithubScan,
  ensureCodeQualityScan,
  scanCodeQuality: (path: string) => runCodeQualityScan(path, true),
  setSecretsReport: (secretsReport: SecretsReport | null) =>
    patchState({ secretsReport }),
};

/** Test-only reset for isolated unit tests. */
export function resetHealthScanStoreForTests(): void {
  stopPendingDeps();
  depsInflight?.cancel();
  githubInflight?.cancel();
  codeQualityInflight?.cancel();
  depsCache.clear();
  codeQualityCache.clear();
  githubAlertsCache.clear();
  store.set({ ...EMPTY_STATE });
}
