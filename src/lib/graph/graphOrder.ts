/**
 * Commit graph ordering strategy.
 *
 * Mirrors `GraphOrder` in `src-tauri/src/graph/order.rs`. The Rust layout
 * solver owns all commit ordering and placement; this module only provides
 * the wire type and validator for callers that select an explicit mode.
 */
export type GraphOrder = "mainline_first" | "topo" | "date" | "author_date";

export function isGraphOrder(value: unknown): value is GraphOrder {
  return (
    value === "mainline_first" ||
    value === "topo" ||
    value === "date" ||
    value === "author_date"
  );
}
