/**
 * Cross-surface jump target for opening a specific file and line inside
 * `DiffViewer.svelte` (for example, clicking "Open in diff" on an automated
 * pre-review finding in `AttemptReview.svelte`).
 */
import { writable } from "svelte/store";
import type { DiffOutline } from "./outline";
import type { AnnotatedDiffLine } from "./wordDiff";

export interface DiffJumpTarget {
  readonly filePath: string;
  readonly line: number;
}

export const pendingDiffJump = writable<DiffJumpTarget | null>(null);

/**
 * Resolves the index in `lines` matching `target.filePath` and `target.line`.
 *
 * Prefers an exact `newNo` match inside the matching file section, then falls
 * back to `oldNo`, then to the nearest numbered line in that section, and
 * finally to the file section header itself. Returns `null` when the file is
 * not present in `outline`.
 */
export function findDiffLineIndex(
  lines: readonly AnnotatedDiffLine[],
  outline: DiffOutline,
  target: DiffJumpTarget,
): number | null {
  const normalized = target.filePath.replace(/^[ab]\//, "").trim();
  if (!normalized || lines.length === 0) return null;

  const section =
    outline.files.find((f) => f.path === normalized || f.oldPath === normalized) ??
    outline.files.find(
      (f) =>
        f.path.endsWith(`/${normalized}`) ||
        normalized.endsWith(`/${f.path}`),
    );
  if (!section) return null;

  let oldMatch: number | null = null;
  let nearestIndex: number | null = null;
  let nearestDistance = Number.POSITIVE_INFINITY;

  for (let i = section.index; i < section.end && i < lines.length; i += 1) {
    const row = lines[i];
    if (row.newNo === target.line) return i;
    if (oldMatch === null && row.oldNo === target.line) {
      oldMatch = i;
    }
    const candidate = row.newNo ?? row.oldNo;
    if (candidate !== undefined) {
      const dist = Math.abs(candidate - target.line);
      if (dist < nearestDistance) {
        nearestDistance = dist;
        nearestIndex = i;
      }
    }
  }

  return oldMatch ?? nearestIndex ?? section.index;
}
