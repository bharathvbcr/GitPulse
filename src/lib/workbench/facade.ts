/**
 * Thin startup facade for `src/lib/workbench/client.ts` and `taskOpen.ts`.
 *
 * Startup shells (`App.svelte`, `WorktreesPanel.svelte`) only query live runs
 * on native exit or when a GitPulse task-lane worktree is present, and only
 * open a task when clicked. Routing those calls through dynamic imports keeps
 * the 93 KB workbench client out of the startup preload graph.
 */
import type { TaskRun } from "./client";

export type { TaskRun };

/** Lazily loads `listAllLiveRuns` from `./client`. */
export async function listAllLiveRunsLazy() {
  const { listAllLiveRuns } = await import("./client");
  return listAllLiveRuns();
}

/** Lazily loads `openTaskForRun` from `./taskOpen`. */
export async function openTaskForRunLazy(runId: string) {
  const { openTaskForRun } = await import("./taskOpen");
  return openTaskForRun(runId);
}
