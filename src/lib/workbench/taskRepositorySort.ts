/**
 * Lightweight task repository sort predicates used by `interfaceStore.ts`
 * without pulling `taskRepositories.ts` into the startup graph.
 */
export const TASK_REPOSITORY_SORTS = ["name-asc", "name-desc", "open", "recent"] as const;
export type TaskRepositorySort = (typeof TASK_REPOSITORY_SORTS)[number];
export const DEFAULT_TASK_REPOSITORY_SORT: TaskRepositorySort = "name-asc";

export function isTaskRepositorySort(value: unknown): value is TaskRepositorySort {
  return TASK_REPOSITORY_SORTS.some((sort) => sort === value);
}
