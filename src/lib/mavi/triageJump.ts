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

export interface RailKeydownInput {
  key: string;
  defaultPrevented?: boolean;
  isComposing?: boolean;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  /** True while an inline thread rename input is open. */
  renaming: boolean;
  /** True when the event target is a text input, textarea, select, or contenteditable. */
  isInput: boolean;
  /** Thread key from `target.closest("[data-thread-key]")`, or null when focus is on a non-thread control. */
  targetThreadKey: string | null;
  flatKeys: readonly string[];
  focusedKey: string | null;
  openKey: string | null;
}

export type RailKeyAction =
  | { kind: "none" }
  | { kind: "focus"; key: string }
  | { kind: "open"; key: string };

/**
 * Classifies a `keydown` event bubbling inside `MaviRail`.
 *
 * `ArrowDown`/`ArrowUp` (and `j`/`k` outside text inputs) step focus across
 * visible thread rows. `Enter` opens a thread *only* when the event target is
 * inside a `[data-thread-key]` row — never falling back to `focusedKey` or
 * `openKey` — so pressing `Enter` on non-thread controls (New, Clear filter,
 * Split, Rename, Remove) lets the button activate normally.
 */
export function classifyRailKeyAction(input: RailKeydownInput): RailKeyAction {
  if (input.defaultPrevented || input.isComposing || input.renaming) {
    return { kind: "none" };
  }
  if (input.metaKey || input.ctrlKey || input.altKey) {
    return { kind: "none" };
  }

  const lower = input.key.toLowerCase();
  const isDown = input.key === "ArrowDown" || (!input.isInput && lower === "j");
  const isUp = input.key === "ArrowUp" || (!input.isInput && lower === "k");

  if (isDown || isUp) {
    if (input.flatKeys.length === 0) return { kind: "none" };
    const nextKey = stepRailThreadKey(
      input.flatKeys,
      input.focusedKey ?? input.openKey,
      isDown ? 1 : -1,
    );
    return nextKey ? { kind: "focus", key: nextKey } : { kind: "none" };
  }

  if (input.key === "Enter" && !input.isInput) {
    if (input.targetThreadKey && input.flatKeys.includes(input.targetThreadKey)) {
      return { kind: "open", key: input.targetThreadKey };
    }
  }

  return { kind: "none" };
}
