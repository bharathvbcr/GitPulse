// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure keyboard navigation helpers for Mavi triage:
 * - Global `]w` / `[w` jump to next/prev `needs_you` thread across repos/threads
 * - `↑`/`↓` / `j`/`k` stepping through MaviRail thread rows
 */

import type { ThreadRecord, ThreadStatus } from "./threads";

/**
 * Selects the next or previous `needs_you` thread across all records,
 * ordered by most recent activity first so urgent threads stay predictable.
 */
export function nextNeedsYouThread(
  records: readonly ThreadRecord[],
  statusOf: (record: ThreadRecord) => ThreadStatus,
  currentOpenKey: string | null,
  delta: 1 | -1,
): ThreadRecord | null {
  const waiting = records
    .filter((record) => statusOf(record) === "needs_you")
    .sort((a, b) => b.lastActivityAt - a.lastActivityAt || a.key.localeCompare(b.key));
  if (waiting.length === 0) return null;
  if (!currentOpenKey) {
    return delta === 1 ? waiting[0] : waiting[waiting.length - 1];
  }
  const currentIdx = waiting.findIndex((record) => record.key === currentOpenKey);
  if (currentIdx < 0) {
    return delta === 1 ? waiting[0] : waiting[waiting.length - 1];
  }
  if (waiting.length === 1) return waiting[0];
  const nextIdx = (currentIdx + delta + waiting.length) % waiting.length;
  return waiting[nextIdx] ?? null;
}

/**
 * Computes the next focused thread key inside `MaviRail` given a flat ordered
 * list of visible records.
 */
export function stepRailThreadKey(
  flatKeys: readonly string[],
  currentKey: string | null,
  delta: 1 | -1,
): string | null {
  if (flatKeys.length === 0) return null;
  if (!currentKey) {
    return delta === 1 ? flatKeys[0] : flatKeys[flatKeys.length - 1];
  }
  const idx = flatKeys.indexOf(currentKey);
  if (idx < 0) {
    return delta === 1 ? flatKeys[0] : flatKeys[flatKeys.length - 1];
  }
  const nextIdx = Math.max(0, Math.min(flatKeys.length - 1, idx + delta));
  return flatKeys[nextIdx] ?? null;
}
