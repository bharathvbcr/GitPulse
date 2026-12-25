// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which lines differ between two versions of a file, for the marks beside the
 * code. It runs again as the text is typed, so it is bounded: past the limits
 * it says so (`null`, or `exact: false`) instead of taking a frame.
 *
 * Line endings are not compared: the editor holds every file with LF, and
 * marking a whole CRLF file as changed would say nothing about the edit.
 */

/** Zero-based and end-exclusive on both sides. An empty side is a pure insertion or deletion. */
export interface LineHunk {
  baseStart: number;
  baseEnd: number;
  start: number;
  end: number;
}

export interface LineDiff {
  /** In order, never touching each other. */
  hunks: LineHunk[];
  /** False when the versions differ too much to line up: one hunk then covers all of it. */
  exact: boolean;
}

/** As many lines as the viewer draws. */
export const MAX_DIFF_LINES = 80_000;
/** Edits looked for between lines both versions have. Work and memory grow with its square. */
export const MAX_DIFF_EDITS = 1_200;

const bare = (line: string) => (line.endsWith("\r") ? line.slice(0, -1) : line);
const same = (a: string, b: string) => a === b || (a.length !== b.length && bare(a) === bare(b));

/** Null when either side is over `MAX_DIFF_LINES`. */
export function diffLines(base: readonly string[], text: readonly string[]): LineDiff | null {
  if (base.length > MAX_DIFF_LINES || text.length > MAX_DIFF_LINES) return null;
  let from = 0;
  let baseEnd = base.length;
  let end = text.length;
  while (from < baseEnd && from < end && same(base[from], text[from])) from += 1;
  while (baseEnd > from && end > from && same(base[baseEnd - 1], text[end - 1])) {
    baseEnd -= 1;
    end -= 1;
  }
  if (from === baseEnd && from === end) return { hunks: [], exact: true };
  const whole = { baseStart: from, baseEnd, start: from, end };
  if (from === baseEnd || from === end) return { hunks: [whole], exact: true };

  // Only lines both versions have can match, so the rest need no search. That
  // is what keeps a file rewritten from top to bottom cheap.
  const ids = new Map<string, number>();
  for (let i = from; i < baseEnd; i += 1) {
    const line = bare(base[i]);
    if (!ids.has(line)) ids.set(line, ids.size);
  }
  const shared = new Uint8Array(ids.size);
  const textAt: number[] = [];
  const textIds: number[] = [];
  for (let i = from; i < end; i += 1) {
    const id = ids.get(bare(text[i]));
    if (id === undefined) continue;
    shared[id] = 1;
    textAt.push(i);
    textIds.push(id);
  }
  const baseAt: number[] = [];
  const baseIds: number[] = [];
  for (let i = from; i < baseEnd; i += 1) {
    const id = ids.get(bare(base[i])) as number;
    if (shared[id] === 0) continue;
    baseAt.push(i);
    baseIds.push(id);
  }
  const pairs = matchPairs(baseIds, textIds);
  if (!pairs) return { hunks: [whole], exact: false };

  const hunks: LineHunk[] = [];
  let baseNext = from;
  let next = from;
  const close = (baseTo: number, to: number) => {
    if (baseTo > baseNext || to > next) hunks.push({ baseStart: baseNext, baseEnd: baseTo, start: next, end: to });
  };
  for (let i = 0; i < pairs.length; i += 2) {
    const b = baseAt[pairs[i]];
    const t = textAt[pairs[i + 1]];
    close(b, t);
    baseNext = b + 1;
    next = t + 1;
  }
  close(baseEnd, end);
  return { hunks, exact: true };
}

/** Myers' greedy search: matching index pairs, flat and in order. Null past `MAX_DIFF_EDITS`. */
function matchPairs(a: readonly number[], b: readonly number[]): number[] | null {
  const n = a.length;
  const m = b.length;
  const limit = Math.min(n + m, MAX_DIFF_EDITS);
  if (Math.abs(n - m) > limit) return null;
  const offset = limit + 1;
  const reach = new Int32Array(2 * limit + 3);
  const trail: Int32Array[] = [];
  let edits = -1;
  for (let d = 0; d <= limit && edits < 0; d += 1) {
    trail.push(reach.slice(offset - d - 1, offset + d + 2));
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && reach[offset + k - 1] < reach[offset + k + 1]) ? reach[offset + k + 1] : reach[offset + k - 1] + 1;
      while (x < n && x - k < m && a[x] === b[x - k]) x += 1;
      reach[offset + k] = x;
      if (x >= n && x - k >= m) {
        edits = d;
        break;
      }
    }
  }
  if (edits < 0) return null;
  const pairs: number[] = [];
  let x = n;
  let y = m;
  for (let d = edits; d >= 0; d -= 1) {
    const before = trail[d];
    const at = (k: number) => before[k + d + 1];
    const k = x - y;
    const down = k === -d || (k !== d && at(k - 1) < at(k + 1));
    const fromX = d === 0 ? 0 : down ? at(k + 1) : at(k - 1);
    const fromY = d === 0 ? 0 : fromX - (down ? k + 1 : k - 1);
    const startX = d === 0 ? 0 : down ? fromX : fromX + 1;
    while (x > startX) {
      x -= 1;
      y -= 1;
      pairs.push(y, x);
    }
    x = fromX;
    y = fromY;
  }
  return pairs.reverse();
}
