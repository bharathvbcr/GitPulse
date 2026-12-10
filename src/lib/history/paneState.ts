/**
 * Shared state derivation for history list panes (`CommitTable`,
 * `DiffHistoryGraph`, and `ReflogViewer`).
 *
 * Every history surface answers the same five mutually exclusive states so
 * loading, failure, filtered-empty, true-empty, and populated lists never
 * drift or collapse into a misleading "No commits loaded yet." fallback.
 */
export interface HistoryPaneStateInput {
  isLoading: boolean;
  error: string | null | undefined;
  rowCount: number;
  hasActiveFilter: boolean;
}

export type HistoryPaneState =
  | { kind: "loading" }
  | { kind: "error"; message: string }
  | { kind: "filtered-empty" }
  | { kind: "empty" }
  | { kind: "ready" };

/**
 * Resolves the display state for a history pane.
 *
 * Priority order:
 * 1. `ready` when at least one row is present (keeps existing rows visible
 *    during stale-while-revalidate reloads or inline refining-filter errors).
 * 2. `loading` when no rows are shown and a load is in flight.
 * 3. `error` when no rows are shown and a non-empty error message is present.
 * 4. `filtered-empty` when no rows are shown and a filter is active.
 * 5. `empty` otherwise.
 */
export function resolveHistoryPaneState(input: HistoryPaneStateInput): HistoryPaneState {
  if (input.rowCount > 0) {
    return { kind: "ready" };
  }
  if (input.isLoading) {
    return { kind: "loading" };
  }
  if (typeof input.error === "string" && input.error.trim().length > 0) {
    return { kind: "error", message: input.error };
  }
  if (input.hasActiveFilter) {
    return { kind: "filtered-empty" };
  }
  return { kind: "empty" };
}
