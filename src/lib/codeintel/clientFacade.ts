/**
 * Thin startup facade for `src/lib/codeintel/client.ts`.
 *
 * Every IPC method in `client.ts` is async, and importing `client.ts` statically
 * pulls `codeintel/types.ts` (43 KB of response parsers) and `suspectsQuery.ts`
 * into the startup preload graph while also triggering `INEFFECTIVE_DYNAMIC_IMPORT`
 * warnings for `suspectsQuery.ts`. Routing callers through this async facade keeps
 * the codeintel client chunk off the startup path and eliminates the mixed
 * static/dynamic import warning.
 */
import type * as CodeintelClient from "./client";

let clientPromise: Promise<typeof CodeintelClient> | null = null;

/** Lazily loads `src/lib/codeintel/client.ts` once and caches the module promise. */
export function loadCodeintelClient(): Promise<typeof CodeintelClient> {
  if (!clientPromise) {
    clientPromise = import("./client").catch((err) => {
      clientPromise = null;
      throw err;
    });
  }
  return clientPromise;
}

/** Mint a cancel token for one long codeintel walk (timeout + dismiss). */
export function newCodeintelCancelToken(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `ci-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export async function getCodeintelStatus(
  ...args: Parameters<typeof CodeintelClient.getCodeintelStatus>
) {
  return (await loadCodeintelClient()).getCodeintelStatus(...args);
}

export async function searchSymbols(
  ...args: Parameters<typeof CodeintelClient.searchSymbols>
) {
  return (await loadCodeintelClient()).searchSymbols(...args);
}

export async function symbolsForFile(
  ...args: Parameters<typeof CodeintelClient.symbolsForFile>
) {
  return (await loadCodeintelClient()).symbolsForFile(...args);
}

export async function getImpactAtRung(
  ...args: Parameters<typeof CodeintelClient.getImpactAtRung>
) {
  return (await loadCodeintelClient()).getImpactAtRung(...args);
}

export async function getDeadSymbols(
  ...args: Parameters<typeof CodeintelClient.getDeadSymbols>
) {
  return (await loadCodeintelClient()).getDeadSymbols(...args);
}

export async function getSuspects(
  ...args: Parameters<typeof CodeintelClient.getSuspects>
) {
  return (await loadCodeintelClient()).getSuspects(...args);
}

export async function getNeighbors(
  ...args: Parameters<typeof CodeintelClient.getNeighbors>
) {
  return (await loadCodeintelClient()).getNeighbors(...args);
}

export async function getImpactLayeredMany(
  ...args: Parameters<typeof CodeintelClient.getImpactLayeredMany>
) {
  return (await loadCodeintelClient()).getImpactLayeredMany(...args);
}

export async function cancelCodeintelQuery(
  ...args: Parameters<typeof CodeintelClient.cancelCodeintelQuery>
) {
  return (await loadCodeintelClient()).cancelCodeintelQuery(...args);
}

export async function buildDevmap(
  ...args: Parameters<typeof CodeintelClient.buildDevmap>
) {
  return (await loadCodeintelClient()).buildDevmap(...args);
}

export async function refreshDevmap(
  ...args: Parameters<typeof CodeintelClient.refreshDevmap>
) {
  return (await loadCodeintelClient()).refreshDevmap(...args);
}

export async function maybeRefreshDevmap(
  ...args: Parameters<typeof CodeintelClient.maybeRefreshDevmap>
) {
  return (await loadCodeintelClient()).maybeRefreshDevmap(...args);
}

export async function getDevmapCliStatus(
  ...args: Parameters<typeof CodeintelClient.getDevmapCliStatus>
) {
  return (await loadCodeintelClient()).getDevmapCliStatus(...args);
}

export async function getDevmapRepoMap(
  ...args: Parameters<typeof CodeintelClient.getDevmapRepoMap>
) {
  return (await loadCodeintelClient()).getDevmapRepoMap(...args);
}

export async function getCodeGraphViz(
  ...args: Parameters<typeof CodeintelClient.getCodeGraphViz>
) {
  return (await loadCodeintelClient()).getCodeGraphViz(...args);
}

export async function getMapPreviewViz(
  ...args: Parameters<typeof CodeintelClient.getMapPreviewViz>
) {
  return (await loadCodeintelClient()).getMapPreviewViz(...args);
}

export async function previewDevmapEdits(
  ...args: Parameters<typeof CodeintelClient.previewDevmapEdits>
) {
  return (await loadCodeintelClient()).previewDevmapEdits(...args);
}

export async function initializeDevcouncil(
  ...args: Parameters<typeof CodeintelClient.initializeDevcouncil>
) {
  return (await loadCodeintelClient()).initializeDevcouncil(...args);
}

export async function getDevcouncilSuite(
  ...args: Parameters<typeof CodeintelClient.getDevcouncilSuite>
) {
  return (await loadCodeintelClient()).getDevcouncilSuite(...args);
}

export async function previewDevmapIntegration(
  ...args: Parameters<typeof CodeintelClient.previewDevmapIntegration>
) {
  return (await loadCodeintelClient()).previewDevmapIntegration(...args);
}

export async function surveyDevmapIntegration(
  ...args: Parameters<typeof CodeintelClient.surveyDevmapIntegration>
) {
  return (await loadCodeintelClient()).surveyDevmapIntegration(...args);
}

export async function applyDevmapIntegration(
  ...args: Parameters<typeof CodeintelClient.applyDevmapIntegration>
) {
  return (await loadCodeintelClient()).applyDevmapIntegration(...args);
}

export async function listWorkspaceRepos(
  ...args: Parameters<typeof CodeintelClient.listWorkspaceRepos>
) {
  return (await loadCodeintelClient()).listWorkspaceRepos(...args);
}

export async function syncWorkspaceTabs(
  ...args: Parameters<typeof CodeintelClient.syncWorkspaceTabs>
) {
  return (await loadCodeintelClient()).syncWorkspaceTabs(...args);
}

export async function searchWorkspaceSymbols(
  ...args: Parameters<typeof CodeintelClient.searchWorkspaceSymbols>
) {
  return (await loadCodeintelClient()).searchWorkspaceSymbols(...args);
}

export async function getWorkspaceLinkCandidates(
  ...args: Parameters<typeof CodeintelClient.getWorkspaceLinkCandidates>
) {
  return (await loadCodeintelClient()).getWorkspaceLinkCandidates(...args);
}
