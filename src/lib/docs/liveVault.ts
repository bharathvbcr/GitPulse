/** Paced document rebuilds on the watcher path. */
import { docsRefresh } from "./client";
import { diagnostics } from "../diagnostics/diagnostics";
import { createPacedQueue, type BackgroundScope } from "../async/pacedQueue";
import { disabledFeatures } from "../features/featureStore";
import { isFeatureDisabled, sectionDisabled } from "../features/clamp";

function docsLiveRefreshDisabled(): boolean {
  const disabled = disabledFeatures();
  return sectionDisabled("code", "map", disabled) || isFeatureDisabled("bg:docs-live-refresh", disabled);
}

const queue = createPacedQueue({
  debounceMs: 200,
  maxWaitMs: 1_000,
  restMs: 1_000,
  capacity: 64,
  run: async (repoPath) => {
    if (docsLiveRefreshDisabled()) return;
    await docsRefresh(repoPath, { background: true });
  },
  onError: (repoPath, error) => {
    const detail = error instanceof Error ? error.message : String(error);
    diagnostics.warn("docs-refresh", `${repoPath}: ${detail}`);
  },
  onOverflow: () => diagnostics.warn("docs-refresh", "Background document refresh queue is full (64 repositories); additional repositories were not refreshed."),
});

export function onDocsRepoChanged(repoPath: string): void {
  if (docsLiveRefreshDisabled()) return;
  queue.enqueue(repoPath);
}

export function resetDocsVaultRefresh(): void {
  queue.reset();
}

export function setDocsVaultRefreshScope(scope: BackgroundScope | null): void {
  queue.setScope(scope);
}
