export interface RefreshTimerScheduler {
  setInterval(callback: () => void, delayMs: number): unknown;
  clearInterval(handle: unknown): void;
}

export interface RepositoryRefreshTimer {
  update(repo: string | null): void;
  dispose(): void;
}

/**
 * Keeps one interval for the active repository. Updating a store with the
 * same repository identity is deliberately a no-op, so unrelated status
 * publications cannot postpone expiry/ledger refresh indefinitely.
 */
export function createRepositoryRefreshTimer(
  intervalMs: number,
  refresh: (repo: string) => void,
  scheduler: RefreshTimerScheduler,
): RepositoryRefreshTimer {
  let activeRepo: string | null = null;
  let handle: unknown;

  function clear() {
    if (handle === undefined) return;
    scheduler.clearInterval(handle);
    handle = undefined;
  }

  return {
    update(repo) {
      if (repo === activeRepo) return;
      clear();
      activeRepo = repo;
      if (!repo) return;
      const scheduledRepo = repo;
      handle = scheduler.setInterval(() => {
        if (activeRepo === scheduledRepo) refresh(scheduledRepo);
      }, intervalMs);
    },
    dispose() {
      clear();
      activeRepo = null;
    },
  };
}
