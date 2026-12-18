import { invoke } from "../ipc/invoke";
import {
  confirmAndRunMutationPlan,
  type MutationPlan,
} from "../tools/mutationPlan";
import type { askConfirm } from "../stores/modalStore";
import {
  parseCodeintelResponse,
  parseCodeintelStatus,
  parseCodeintelFileSymbols,
  parseInitReport,
  parseIntegrationPlan,
  parseSuiteReport,
  parseSuspectsPayload,
  type CodeintelSuspectsPayload,
  type CodeintelDeadSymbol,
  type CodeintelEdge,
  type CodeintelFileSymbols,
  type CodeintelLayeredImpact,
  type CodeintelNeighbors,
  type CodeintelResponse,
  type CodeintelRung,
  type CodeintelStatus,
  type CodeintelSymbolHit,
  type InitReport,
  type SuiteReport,
  type DevmapBuildOutcome,
  type DevmapCliStatus,
  type DevmapPreviewOutcome,
  type GraphVizLoad,
  type IntegrationHost,
  type IntegrationPlan,
  type LiveRefreshOutcome,
  type RepoMapLoad,
  type WorkspaceLinksResult,
  type WorkspaceSearchResult,
  type WorkspaceSnapshot,
} from "./types";

function asResponse<T>(command: string) {
  return (raw: unknown) => parseCodeintelResponse<T>(raw, command);
}

export async function getCodeintelStatus(repoPath: string): Promise<CodeintelStatus> {
  return parseCodeintelStatus(
    await invoke("cmd_codeintel_status", { repoPath }),
    "cmd_codeintel_status",
  );
}

export async function searchSymbols(
  repoPath: string,
  query: string,
  tokenBudget?: number,
): Promise<CodeintelResponse<CodeintelSymbolHit>> {
  return invoke("cmd_codeintel_search", {
    repoPath,
    query,
    tokenBudget,
  }).then(asResponse("cmd_codeintel_search"));
}

/** Bounded symbols-in-file span read for hunk grouping and collision joins. */
export async function symbolsForFile(
  repoPath: string,
  filePath: string,
  headSha: string,
): Promise<CodeintelFileSymbols> {
  return parseCodeintelFileSymbols(
    await invoke("cmd_codeintel_symbols_for_file", { repoPath, filePath, headSha }),
    "cmd_codeintel_symbols_for_file",
  );
}

export async function getImpactAtRung(
  repoPath: string,
  target: string,
  tokenBudget?: number,
  minRung?: CodeintelRung,
  cancelToken?: string,
): Promise<CodeintelResponse<CodeintelEdge>> {
  return invoke("cmd_codeintel_impact_at_rung", {
    repoPath,
    target,
    tokenBudget,
    minRung,
    ...(cancelToken ? { cancelToken } : {}),
  }).then(asResponse("cmd_codeintel_impact_at_rung"));
}

export async function getDeadSymbols(
  repoPath: string,
  tokenBudget?: number,
): Promise<CodeintelResponse<CodeintelDeadSymbol>> {
  return invoke("cmd_codeintel_dead_symbols", {
    repoPath,
    tokenBudget,
  }).then(asResponse("cmd_codeintel_dead_symbols"));
}

/**
 * Deepest call-graph cone the backend will walk for a suspects query.
 *
 * A mirror of `MAX_CONE_DEPTH` in `src-tauri/src/codeintel/suspects.rs`, which
 * is itself held against the `maximum` the MCP schema advertises. Mirrored
 * rather than fetched because the input has to be bounded before the first
 * call, and held by a test so the two cannot drift: a UI that offers a depth
 * the backend refuses is a control that fails on use. Declared in the
 * client-free `suspectsQuery` so History's context bar can bound its input
 * without pulling this module into the entry chunk.
 */
export { MAX_SUSPECT_CONE_DEPTH } from "./suspectsQuery";

/**
 * Which commits since `since` could have caused `symptom`.
 *
 * The window's upper bound is chosen by the index, not by this call: it ends at
 * the commit the map was built at, so the graph's byte offsets and the blamed
 * lines describe the same content. Read `scope.indexed_head` to show the user
 * what was actually examined — it is not `HEAD` and saying so avoids the
 * obvious misreading.
 */
export async function getSuspects(
  repoPath: string,
  symptom: string,
  since: string,
  depth?: number,
): Promise<CodeintelSuspectsPayload> {
  return invoke("cmd_codeintel_suspects", {
    repoPath,
    symptom,
    since,
    depth,
  }).then((raw) => parseSuspectsPayload(raw, "cmd_codeintel_suspects"));
}

export async function getNeighbors(
  repoPath: string,
  targets: string[],
  tokenBudget?: number,
  minRung?: CodeintelRung,
): Promise<CodeintelNeighbors[]> {
  return invoke<CodeintelNeighbors[]>("cmd_codeintel_neighbors", {
    repoPath,
    targets,
    tokenBudget,
    minRung,
  });
}

export async function getImpactLayeredMany(
  repoPath: string,
  targets: string[],
  tokenBudget?: number,
  cancelToken?: string,
): Promise<CodeintelLayeredImpact[]> {
  return invoke<CodeintelLayeredImpact[]>("cmd_codeintel_impact_layered_many", {
    repoPath,
    targets,
    tokenBudget,
    ...(cancelToken ? { cancelToken } : {}),
  });
}

export async function cancelCodeintelQuery(cancelToken: string): Promise<boolean> {
  return invoke<boolean>("cmd_codeintel_cancel", { cancelToken });
}

/** Mint a cancel token for one long codeintel walk (timeout + dismiss). */
export function newCodeintelCancelToken(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `ci-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export async function buildDevmap(repoPath: string): Promise<DevmapBuildOutcome> {
  return invoke<DevmapBuildOutcome>("cmd_devmap_build", { repoPath });
}

export async function refreshDevmap(repoPath: string): Promise<DevmapBuildOutcome> {
  return invoke<DevmapBuildOutcome>("cmd_devmap_refresh", { repoPath });
}

export async function maybeRefreshDevmap(
  repoPath: string,
  repoChanged = true,
): Promise<LiveRefreshOutcome> {
  return invoke<LiveRefreshOutcome>("cmd_devmap_maybe_refresh", {
    repoPath,
    repoChanged,
  });
}

export async function getDevmapCliStatus(repoPath: string): Promise<DevmapCliStatus> {
  return invoke<DevmapCliStatus>("cmd_devmap_status", { repoPath });
}

export async function getDevmapRepoMap(repoPath: string): Promise<RepoMapLoad> {
  return invoke<RepoMapLoad>("cmd_devmap_repo_map", { repoPath });
}

export async function getCodeGraphViz(
  repoPath: string,
  symbols?: boolean,
  maxNodes?: number,
): Promise<GraphVizLoad> {
  return invoke<GraphVizLoad>("cmd_devmap_viz", {
    repoPath,
    symbols,
    maxNodes,
  });
}

export async function getMapPreviewViz(repoPath: string): Promise<GraphVizLoad> {
  return invoke<GraphVizLoad>("cmd_devmap_map_preview", { repoPath });
}

export async function previewDevmapEdits(
  repoPath: string,
  files: Array<[string, string]>,
  cancelToken?: string,
): Promise<DevmapPreviewOutcome> {
  return invoke<DevmapPreviewOutcome>("cmd_devmap_preview_many", {
    repoPath,
    files,
    ...(cancelToken ? { cancelToken } : {}),
  });
}

/* ── Per-repository initialization ─────────────────────────────────────── */

/**
 * Dry-run preview of DevCouncil per-repository exclude setup. Writes nothing
 * and returns a short-lived single-use `MutationPlan` token.
 */
export async function previewDevcouncilInitPlan(repoPath: string): Promise<MutationPlan> {
  return invoke<MutationPlan>("cmd_devcouncil_init_plan", { repoPath });
}

/**
 * Probe or initialize one opened repository for DevCouncil.
 *
 * Runs strictly read-only when `planId` is omitted (used by automatic
 * background probing on repository open). Supplying a verified `planId` from
 * `previewDevcouncilInitPlan` authorizes appending `/.devmap/` to
 * `$GIT_COMMON_DIR/info/exclude` and syncing the workspace registry.
 */
export async function initializeDevcouncil(
  repoPath: string,
  openRepos: string[],
  planId?: string | null,
): Promise<InitReport> {
  return parseInitReport(
    await invoke("cmd_devcouncil_init", {
      repoPath,
      openRepos,
      ...(planId ? { planId } : {}),
    }),
    "cmd_devcouncil_init",
  );
}

/**
 * Preview `$GIT_COMMON_DIR/info/exclude` setup, confirm the exact target path
 * in `askConfirm`, and execute `cmd_devcouncil_init` with the single-use token.
 * Returns null if the user cancels confirmation.
 */
export async function confirmAndInitializeDevcouncil(
  repoPath: string,
  openRepos: string[],
  deps?: {
    askConfirm?: typeof askConfirm;
    preview?: typeof previewDevcouncilInitPlan;
    initialize?: typeof initializeDevcouncil;
    maxRefreshRetries?: number;
  },
): Promise<InitReport | null> {
  const preview = deps?.preview ?? previewDevcouncilInitPlan;
  const initialize = deps?.initialize ?? initializeDevcouncil;
  const outcome = await confirmAndRunMutationPlan({
    title: "Hide DevMap state from git status?",
    confirmLabel: "Update exclude",
    fetchPlan: () => preview(repoPath),
    execute: (planId) => initialize(repoPath, openRepos, planId),
    askConfirm: deps?.askConfirm,
    maxRefreshRetries: deps?.maxRefreshRetries,
  });
  return outcome.status === "completed" ? outcome.result : null;
}

/* ── DevCouncil components and agent-host integration ──────────────────── */

/**
 * What of DevCouncil is installed, plus the installation warnings `devmap
 * doctor` measures. `repoPath` is only where the read-only doctor probe runs;
 * without one the report says health was not checked rather than reporting
 * none.
 */
export async function getDevcouncilSuite(
  repoPath?: string | null,
): Promise<SuiteReport> {
  return parseSuiteReport(
    await invoke("cmd_devcouncil_suite_status", { repoPath: repoPath ?? null }),
    "cmd_devcouncil_suite_status",
  );
}

/** What registering DevMap with one agent host would change. Writes nothing. */
export async function previewDevmapIntegration(
  repoPath: string,
  host: IntegrationHost,
): Promise<IntegrationPlan> {
  return parseIntegrationPlan(
    await invoke("cmd_devmap_integration_preview", { repoPath, host }),
    "cmd_devmap_integration_preview",
  );
}

/** The same preview for every host, for the setup strip. Writes nothing. */
export async function surveyDevmapIntegration(repoPath: string): Promise<IntegrationPlan[]> {
  const raw = await invoke("cmd_devmap_integration_survey", { repoPath });
  if (!Array.isArray(raw)) {
    throw new Error("cmd_devmap_integration_survey returned no plan list");
  }
  return raw.map((plan) => parseIntegrationPlan(plan, "cmd_devmap_integration_survey"));
}

/**
 * Write the integration assets. Edits tracked files in the repository *and* a
 * machine-wide MCP registration — only call this from an explicit user action
 * that has shown `previewDevmapIntegration` first.
 */
export async function applyDevmapIntegration(
  repoPath: string,
  host: IntegrationHost,
): Promise<IntegrationPlan> {
  return parseIntegrationPlan(
    await invoke("cmd_devmap_integration_apply", { repoPath, host }),
    "cmd_devmap_integration_apply",
  );
}

/* ── Multi-repo workspace registry ─────────────────────────────────────── */

export async function listWorkspaceRepos(registryRoot: string): Promise<WorkspaceSnapshot> {
  return invoke<WorkspaceSnapshot>("cmd_workspace_list", { registryRoot });
}

/** Sync open tabs into the registry rooted at `registryRoot`. */
export async function syncWorkspaceTabs(
  registryRoot: string,
  repoPaths: string[],
): Promise<WorkspaceSnapshot> {
  return invoke<WorkspaceSnapshot>("cmd_workspace_sync", {
    registryRoot,
    repoPaths,
  });
}

/**
 * Cross-repo symbol search. Pass `semantic: true` for TF-IDF name ranking
 * (not AI / embedding search).
 */
export async function searchWorkspaceSymbols(
  registryRoot: string,
  query: string,
  tokenBudget?: number,
  semantic?: boolean,
): Promise<WorkspaceSearchResult> {
  return invoke<WorkspaceSearchResult>("cmd_workspace_search", {
    registryRoot,
    query,
    tokenBudget,
    semantic,
  });
}

export async function getWorkspaceLinkCandidates(
  registryRoot: string,
): Promise<WorkspaceLinksResult> {
  return invoke<WorkspaceLinksResult>("cmd_workspace_link_candidates", {
    registryRoot,
  });
}
