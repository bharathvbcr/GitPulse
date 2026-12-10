/**
 * Lightweight sort-mode validator and default for the Tasks repository navigator.
 *
 * Kept outside `taskRepositories.ts` so `interfaceStore.ts` does not transitively
 * import `openMembership.ts` and `workbench/client.ts` into the startup bundle.
 */
export const TASK_REPOSITORY_SORTS = ["name-asc", "name-desc", "open", "recent"] as const;
export type TaskRepositorySort = (typeof TASK_REPOSITORY_SORTS)[number];
export const DEFAULT_TASK_REPOSITORY_SORT: TaskRepositorySort = "name-asc";

export const TASK_REPOSITORY_SORT_LABELS: Record<TaskRepositorySort, string> = {
  "name-asc": "Name, A to Z",
  "name-desc": "Name, Z to A",
  open: "Open first",
  recent: "Recently added",
};

export function isTaskRepositorySort(value: unknown): value is TaskRepositorySort {
  return TASK_REPOSITORY_SORTS.some((sort) => sort === value);
}
