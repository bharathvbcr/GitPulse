/** Paced document rebuilds on the watcher path, gated on active Docs consumers. */
import { docsRefresh } from "./client";
import { diagnostics } from "../diagnostics/diagnostics";
import { createPacedQueue, type BackgroundScope } from "../async/pacedQueue";

let activeConsumers = 0;
const dirtyRepos = new Set<string>();
let retainedKeys: ReadonlySet<string> | null = null;

function isRetained(repoPath: string): boolean {
  return retainedKeys === null || retainedKeys.has(repoPath);
}

const queue = createPacedQueue({
  debounceMs: 200,
  maxWaitMs: 1_000,
  restMs: 1_000,
  capacity: 64,
  run: async (repoPath) => {
    if (activeConsumers === 0) {
      if (isRetained(repoPath)) dirtyRepos.add(repoPath);
      return;
    }
    await docsRefresh(repoPath, { background: true });
  },
  onError: (repoPath, error) => {
    const detail = error instanceof Error ? error.message : String(error);
    diagnostics.warn("docs-refresh", `${repoPath}: ${detail}`);
  },
  onOverflow: () => diagnostics.warn("docs-refresh", "Background document refresh queue is full (64 repositories); additional repositories were not refreshed."),
});

/**
 * Registers an active Docs consumer (such as the Docs/DocGraph map views or a
 * writable MarkDev note viewer). While no consumer is active, watcher changes
 * are recorded in `dirtyRepos` instead of triggering background vault builds;
 * acquiring the first consumer flushes deferred repositories once.
 */
export function acquireDocsConsumer(): () => void {
  activeConsumers += 1;
  if (activeConsumers === 1 && dirtyRepos.size > 0) {
    const pending = [...dirtyRepos];
    dirtyRepos.clear();
    for (const repoPath of pending) {
      if (isRetained(repoPath)) queue.enqueue(repoPath);
    }
  }
  let released = false;
  return () => {
    if (released) return;
    released = true;
    activeConsumers = Math.max(0, activeConsumers - 1);
  };
}

/**
 * Removes `repoPath` from the deferred dirty set after an explicit foreground
 * `docsRefresh` succeeds, avoiding a redundant follow-up background refresh.
 */
export function clearDocsRepoDirty(repoPath: string): void {
  dirtyRepos.delete(repoPath);
}

export function onDocsRepoChanged(repoPath: string): void {
  if (!repoPath) return;
  if (activeConsumers > 0) {
    queue.enqueue(repoPath);
    return;
  }
  if (isRetained(repoPath)) {
    dirtyRepos.add(repoPath);
  }
}

export function resetDocsVaultRefresh(): void {
  queue.reset();
  dirtyRepos.clear();
  activeConsumers = 0;
}

export function setDocsVaultRefreshScope(scope: BackgroundScope | null): void {
  retainedKeys = scope ? new Set(scope.retainedKeys) : null;
  if (retainedKeys !== null) {
    for (const repoPath of dirtyRepos) {
      if (!retainedKeys.has(repoPath)) dirtyRepos.delete(repoPath);
    }
  }
  queue.setScope(scope);
}
