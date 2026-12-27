// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How the commit graph is arranged: the order commits are listed in, and the
 * columns branches are drawn in.
 *
 * Mirrors `GraphOrder` in `src-tauri/src/graph/order.rs` and `LaneLayout` in
 * `src-tauri/src/graph/lane_solver.rs`. The backend does the arranging; this
 * module is the unions, the validators a persisted preference passes through,
 * and the IPC arguments.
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

/**
 * - `"compact"`: as few columns and crossings as possible (the default).
 * - `"head_beside_main"`: the checked-out branch in the second column, then
 *   local branches, then the rest.
 */
export type LaneLayout = "compact" | "head_beside_main";

export const DEFAULT_GRAPH_LANE_LAYOUT: LaneLayout = "compact";

export function isGraphLaneLayout(value: unknown): value is LaneLayout {
  return value === "compact" || value === "head_beside_main";
}

/** The Rust `lane_layout` IPC argument; the default is left out of the request. */
export function laneLayoutToArg(layout: LaneLayout): "head_beside_main" | null {
  return layout === "compact" ? null : layout;
}
