/**
 * Registry-driven router for repository-derived background work.
 *
 * Replaces manual `fileDerivedTargets` fan-out in `App.svelte` so every
 * watcher event or status poll checks `isWorkerActive(workerId, disabled)`
 * before dispatching to metrics, code intelligence, or docs vault workers.
 */

import { isWorkerActive, type BackgroundWorkerId } from "./catalog";
import type { RepoChange } from "../repos/events";

export interface DerivedWorkHandlers {
  metrics(repo: string, change: RepoChange | null): void;
  codeIndex(repo: string): void;
  docs(repo: string): void;
}

export type DerivedWorkKind = keyof DerivedWorkHandlers;

const WORKER_FOR_TARGET: Readonly<Record<DerivedWorkKind, BackgroundWorkerId>> = {
  metrics: "bg:metrics-refresh",
  codeIndex: "bg:devmap-live-refresh",
  docs: "bg:docs-live-refresh",
};

/**
 * Dispatches one derived-work target only if its bound background worker
 * (and owning module in `MODULE_CAPABILITY_REGISTRY`) is active.
 */
export function dispatchDerivedWork(
  kind: DerivedWorkKind,
  repo: string,
  change: RepoChange | null,
  disabled: readonly string[],
  handlers: DerivedWorkHandlers,
): boolean {
  const workerId = WORKER_FOR_TARGET[kind];
  if (!isWorkerActive(workerId, disabled)) return false;
  if (kind === "metrics") {
    handlers.metrics(repo, change);
  } else if (kind === "codeIndex") {
    handlers.codeIndex(repo);
  } else {
    handlers.docs(repo);
  }
  return true;
}

/**
 * Builds the file-derived target callbacks passed to `routeRepoChange`,
 * routing each target through `dispatchDerivedWork`.
 */
export function createDerivedWorkTargets(
  getDisabled: () => readonly string[],
  handlers: DerivedWorkHandlers,
): DerivedWorkHandlers {
  return {
    metrics: (repo, change) => {
      dispatchDerivedWork("metrics", repo, change, getDisabled(), handlers);
    },
    codeIndex: (repo) => {
      dispatchDerivedWork("codeIndex", repo, null, getDisabled(), handlers);
    },
    docs: (repo) => {
      dispatchDerivedWork("docs", repo, null, getDisabled(), handlers);
    },
  };
}
