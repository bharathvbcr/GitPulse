// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The Dashboard's read of a repository's open tasks.
 *
 * The Dashboard is the page a repository opens on, so this read must not
 * write: it looks the repository up among those the Tasks store already knows
 * instead of calling `registerRepository`, which would create a record for
 * every repository anyone opens. One the store does not know has no tasks.
 */
import { listRepositories, listTasks, type TaskCard } from "../workbench/client";
import { registeredIdForPath } from "../workbench/openMembership";
import type { PathIdentityOptions } from "../repos/paths";
import { OPEN_STATUSES, type OpenStatus } from "./dashboard";

/** Cards read per status: the store's largest page. */
export const DASHBOARD_TASK_PAGE = 200;
/** Pages of the repository list walked before giving up (200 each). */
const MAX_REPOSITORY_PAGES = 25;

export interface DashboardTasks {
  /** False when the store knows no repository at any of the paths asked for. */
  registered: boolean;
  /** Exact, from the store's own totals, even when `tasks` is cut. */
  counts: Record<OpenStatus, number>;
  tasks: TaskCard[];
  /** True when a status holds more tasks than were read, so anything counted from `tasks` is a lower bound. */
  truncated: boolean;
}

export interface DashboardTaskDeps {
  listRepositories: typeof listRepositories;
  listTasks: typeof listTasks;
}

const NATIVE: DashboardTaskDeps = { listRepositories, listTasks };

/** The store's id for the repository any of `paths` names, or null when it knows none. */
async function repositoryId(
  paths: readonly string[],
  options: PathIdentityOptions,
  deps: DashboardTaskDeps,
): Promise<string | null> {
  let cursor: string | undefined;
  for (let pageNumber = 0; pageNumber < MAX_REPOSITORY_PAGES; pageNumber += 1) {
    const page = await deps.listRepositories(cursor);
    for (const path of paths) {
      const id = registeredIdForPath(path, page.items, options);
      if (id) return id;
    }
    if (!page.has_more || !page.next_cursor) return null;
    cursor = page.next_cursor;
  }
  // Unknown is not "none": say the lookup stopped.
  throw new Error("More repositories are registered than the Dashboard looks through.");
}

/**
 * Open tasks linked to a repository. `paths` names it: the checkout, and the
 * repository's own directory when the checkout is a linked worktree of it.
 */
export async function readDashboardTasks(
  paths: readonly string[],
  options: PathIdentityOptions,
  deps: DashboardTaskDeps = NATIVE,
): Promise<DashboardTasks> {
  const id = await repositoryId(paths, options, deps);
  const counts: Record<OpenStatus, number> = { in_progress: 0, review: 0, ready: 0, backlog: 0 };
  if (!id) return { registered: false, counts, tasks: [], truncated: false };
  const pages = await Promise.all(
    OPEN_STATUSES.map((status) =>
      deps.listTasks({ kind: "repository", id }, status, "", undefined, DASHBOARD_TASK_PAGE, { archived: false })),
  );
  const tasks: TaskCard[] = [];
  let truncated = false;
  pages.forEach((page, index) => {
    counts[OPEN_STATUSES[index]] = page.total;
    tasks.push(...page.items);
    if (page.has_more || page.total > page.items.length) truncated = true;
  });
  // A task moved between two of these reads can be in both pages.
  return { registered: true, counts, tasks: [...new Map(tasks.map((task) => [task.id, task])).values()], truncated };
}
