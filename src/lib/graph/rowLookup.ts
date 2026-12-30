// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { VisualCommitRow } from "../canvas/GraphRenderer";

/**
 * Resolves the commit row at an absolute graph index `absIndex`.
 *
 * Reads from the active contiguous slice (`rows`, anchored at `sliceStart`)
 * first, then falls back to the bounded sparse `rowWindow` cache populated by
 * `cmd_get_commit_graph_slice`. Returns `null` when the row is still in flight
 * so callers can paint an explicit loading placeholder instead of blank space.
 */
export function resolveGraphRowAt(
  absIndex: number,
  rows: readonly VisualCommitRow[],
  sliceStart: number,
  rowWindow?: ReadonlyMap<number, VisualCommitRow> | null,
): VisualCommitRow | null {
  if (!Number.isInteger(absIndex) || absIndex < 0) return null;
  const local = absIndex - sliceStart;
  if (local >= 0 && local < rows.length) {
    return rows[local] ?? null;
  }
  return rowWindow?.get(absIndex) ?? null;
}
