/**
 * Lightweight startup store for the repository tab bar's Tasks badge.
 *
 * Kept separate from `./taskTabs` (which pulls `taskDelete` -> `taskActions` ->
 * `workbench/client`) so `RepoTabBar.svelte` never pulls the 93 KB workbench
 * client into startup.
 */
import { writable } from "svelte/store";

export interface TaskChrome {
  /** Editors currently in the Tasks strip, including drafts. */
  openTabs: number;
  /** In-progress cards on the loaded board (kanban, not editors). */
  inProgress: number;
}

export function emptyTaskChrome(): TaskChrome {
  return { openTabs: 0, inProgress: 0 };
}

/** Chip on the repository tab bar reads this; only the global board writes it. */
export const taskChrome = writable<TaskChrome>(emptyTaskChrome());

function asCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.min(Math.floor(value), 10_000) : 0;
}

export function publishTaskChrome(next: TaskChrome): void {
  taskChrome.set({ openTabs: asCount(next.openTabs), inProgress: asCount(next.inProgress) });
}
