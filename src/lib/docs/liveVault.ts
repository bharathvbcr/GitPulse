/** Paced document rebuilds on the watcher path. */
import { docsRefresh } from "./client";
import { diagnostics } from "../diagnostics/diagnostics";
import { createPacedQueue, type BackgroundScope } from "../async/pacedQueue";
import { isWorkerActive } from "../features/catalog";
import { disabledFeatures, featureStore } from "../features/featureStore";

const DOCS_WORKER_ID = "bg:docs-live-refresh" as const;

const queue = createPacedQueue({
  debounceMs: 200,
  maxWaitMs: 1_000,
  restMs: 1_000,
  capacity: 64,
  run: async (repoPath) => {
    if (!isWorkerActive(DOCS_WORKER_ID, disabledFeatures())) return;
    await docsRefresh(repoPath, { background: true });
  },
  onError: (repoPath, error) => {
    const detail = error instanceof Error ? error.message : String(error);
    diagnostics.warn("docs-refresh", `${repoPath}: ${detail}`);
  },
  onOverflow: () => diagnostics.warn("docs-refresh", "Background document refresh queue is full (64 repositories); additional repositories were not refreshed."),
});

featureStore.subscribe((state) => {
  if (!isWorkerActive(DOCS_WORKER_ID, state.disabled)) {
    queue.reset();
  }
});

export function onDocsRepoChanged(repoPath: string): void {
  if (!isWorkerActive(DOCS_WORKER_ID, disabledFeatures())) return;
  queue.enqueue(repoPath);
}

export function resetDocsVaultRefresh(): void {
  queue.reset();
}

export function setDocsVaultRefreshScope(scope: BackgroundScope | null): void {
  queue.setScope(scope);
}
