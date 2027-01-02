// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lightweight per-`items`-array mutation watermark used by `reduce.ts` to tell
 * `toRows` and `allTurnTotals` whether an update only appended to the tail or
 * modified/trimmed an earlier index.
 *
 * Consumers snapshot the array's current `epoch` and `dirtyFrom` when they
 * finish a pass; on the next call, if `epoch` changed, they know the lowest
 * index touched since their last pass. External mutations that bypass
 * `reduce.ts` are still detected by length/head/tail/active-item guards in
 * each consumer.
 */

import type { TimelineItem } from "./types";

interface MutationLog {
  /** Monotonically increasing counter bumped on every in-place mutation or head trim. */
  epoch: number;
  /** Lowest index mutated since the last consumer read? Stored as a ring of (epoch, index) pairs. */
  events: { epoch: number; index: number }[];
}

const MAX_LOG_EVENTS = 64;
const logs = new WeakMap<readonly TimelineItem[], MutationLog>();

function getLog(items: readonly TimelineItem[]): MutationLog {
  let log = logs.get(items);
  if (!log) {
    log = { epoch: 0, events: [] };
    logs.set(items, log);
  }
  return log;
}

/** Records that an existing item at `index` was mutated in place (e.g. tool result, approval, thinking end). */
export function markItemMutated(items: readonly TimelineItem[], index: number): void {
  const log = getLog(items);
  log.epoch += 1;
  const safeIndex = Math.max(0, index);
  const last = log.events[log.events.length - 1];
  if (last && last.index === safeIndex) {
    last.epoch = log.epoch;
    return;
  }
  log.events.push({ epoch: log.epoch, index: safeIndex });
  if (log.events.length > MAX_LOG_EVENTS) {
    // Collapse oldest entries into index 0 (full recompute) if a consumer fell far behind.
    const dropped = log.events.splice(0, log.events.length - MAX_LOG_EVENTS);
    let minDropped = Infinity;
    for (const ev of dropped) if (ev.index < minDropped) minDropped = ev.index;
    log.events[0] = { epoch: log.events[0]!.epoch, index: Math.min(log.events[0]!.index, minDropped) };
  }
}

/** Records that the items array was head-trimmed (`TRIM_CHUNK` splice) or reset. */
export function markItemsTrimmed(items: readonly TimelineItem[]): void {
  markItemMutated(items, 0);
}

/** Returns the current mutation epoch for `items` (0 if never mutated in place). */
export function currentMutationEpoch(items: readonly TimelineItem[]): number {
  return logs.get(items)?.epoch ?? 0;
}

/**
 * Returns the lowest index mutated strictly after `sinceEpoch`, or `Infinity`
 * if no in-place mutations or trims happened since `sinceEpoch`.
 * If the log rolled over past `sinceEpoch`, returns `0` (safe full recompute).
 */
export function lowestMutatedIndexSince(items: readonly TimelineItem[], sinceEpoch: number): number {
  const log = logs.get(items);
  if (!log || log.epoch === sinceEpoch) return Infinity;
  if (sinceEpoch < 0) return 0;
  const first = log.events[0];
  if (!first) return 0;
  // If the oldest recorded event is already more than 1 step ahead of sinceEpoch
  // and we hit MAX_LOG_EVENTS, fail safe to index 0.
  if (log.events.length >= MAX_LOG_EVENTS && first.epoch > sinceEpoch + 1) {
    return 0;
  }
  let minIdx = Infinity;
  for (let i = log.events.length - 1; i >= 0; i--) {
    const ev = log.events[i]!;
    if (ev.epoch <= sinceEpoch) break;
    if (ev.index < minIdx) minIdx = ev.index;
  }
  return minIdx;
}
