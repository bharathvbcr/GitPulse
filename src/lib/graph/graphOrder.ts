// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How the commit graph is arranged: the order commits are listed in.
 *
 * Mirrors `GraphOrder` in `src-tauri/src/graph/order.rs`. The backend does the
 * ordering; this module is the union, the validator a persisted preference
 * passes through, and the IPC argument.
 *
 * - `"topo"`: each branch's commits stay together (the default).
 * - `"mainline_first"`: the current branch and `main` lead.
 * - `"date"`: newest commit first.
 */
export type GraphOrder = "topo" | "mainline_first" | "date";

export const DEFAULT_GRAPH_ORDER: GraphOrder = "topo";

export function isGraphOrder(value: unknown): value is GraphOrder {
  return value === "topo" || value === "mainline_first" || value === "date";
}

/** The Rust `graph_order` IPC argument; the default is left out of the request. */
export function graphOrderToArg(order: GraphOrder): Exclude<GraphOrder, "topo"> | null {
  return order === "topo" ? null : order;
}
