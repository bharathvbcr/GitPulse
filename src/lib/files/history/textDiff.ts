// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A unified diff of two texts held here. "Compare with current" needs it: the
 * current side can be an unsaved draft and the old side can have another name,
 * and Git's own diff sees neither.
 */

const CONTEXT = 3;
/**
 * Edits searched for before the changed middle is shown as one replacement.
 * The result is still a correct diff, only not the shortest one.
 */
export const MAX_EDITS = 3000;

interface Side {
  lines: string[];
  /** The last line has no line break. */
  open: boolean;
}

function sideOf(text: string): Side {
  if (text === "") return { lines: [], open: false };
  const lines = text.split("\n");
  if (lines[lines.length - 1] !== "") return { lines, open: true };
  lines.pop();
  return { lines, open: false };
}

type Op = { type: " " | "-" | "+"; text: string; open: boolean };

/** Myers' shortest edit script, as the pairs of equal lines; null past the edit budget. */
function matches(a: readonly string[], b: readonly string[]): [number, number][] | null {
  const limit = Math.min(a.length + b.length, MAX_EDITS);
  const offset = limit + 1;
  const furthest = new Int32Array(2 * limit + 3);
  const trace: Int32Array[] = [];
  for (let edits = 0; edits <= limit; edits += 1) {
    trace.push(furthest.slice(offset - edits - 1, offset + edits + 2));
    for (let k = -edits; k <= edits; k += 2) {
      const down = k === -edits || (k !== edits && furthest[offset + k - 1] < furthest[offset + k + 1]);
      let x = down ? furthest[offset + k + 1] : furthest[offset + k - 1] + 1;
      let y = x - k;
      while (x < a.length && y < b.length && a[x] === b[y]) {
        x += 1;
        y += 1;
      }
      furthest[offset + k] = x;
      if (x < a.length || y < b.length) continue;
      const pairs: [number, number][] = [];
      for (let d = edits; d >= 0; d -= 1) {
        const row = trace[d];
        const at = (diagonal: number) => row[diagonal + d + 1];
        const diagonal = x - y;
        const fromDown = diagonal === -d || (diagonal !== d && at(diagonal - 1) < at(diagonal + 1));
        const before = d === 0 ? 0 : fromDown ? at(diagonal + 1) : at(diagonal - 1);
        const beforeY = d === 0 ? 0 : before - (fromDown ? diagonal + 1 : diagonal - 1);
        const startX = d === 0 ? 0 : fromDown ? before : before + 1;
        while (x > startX) {
          x -= 1;
          y -= 1;
          pairs.push([x, y]);
        }
        x = before;
        y = beforeY;
      }
      return pairs.reverse();
    }
  }
  return null;
}

function script(from: string, to: string): Op[] {
  const a = sideOf(from);
  const b = sideOf(to);
  // A last line without its break differs from the same line with one.
  const keyed = (side: Side) => (side.open ? [...side.lines.slice(0, -1), `${side.lines[side.lines.length - 1]}\n`] : side.lines);
  const left = keyed(a);
  const right = keyed(b);
  let head = 0;
  while (head < left.length && head < right.length && left[head] === right[head]) head += 1;
  let tail = 0;
  while (tail < left.length - head && tail < right.length - head && left[left.length - 1 - tail] === right[right.length - 1 - tail]) tail += 1;
  const middle = matches(left.slice(head, left.length - tail), right.slice(head, right.length - tail)) ?? [];
  const ops: Op[] = [];
  const push = (type: Op["type"], side: Side, at: number) =>
    ops.push({ type, text: side.lines[at], open: side.open && at === side.lines.length - 1 });
  for (let at = 0; at < head; at += 1) push(" ", a, at);
  let x = head;
  let y = head;
  for (const [i, j] of [...middle.map(([i, j]) => [i + head, j + head]), [left.length - tail, right.length - tail]]) {
    while (x < i) push("-", a, x++);
    while (y < j) push("+", b, y++);
    if (i < left.length - tail) {
      push(" ", a, x++);
      y += 1;
    }
  }
  for (let at = left.length - tail; at < left.length; at += 1) push(" ", a, at);
  return ops;
}

/**
 * The comparison a person asks for. CRLF and LF count as the same line break:
 * a draft typed here holds LF whatever its file has, and `autocrlf` commits LF
 * for a CRLF file, so comparing the bytes would mark every line as changed.
 * `endingsIgnored` says when that hid a difference.
 */
export function compareTexts(from: string, to: string): { text: string; endingsIgnored: boolean } {
  const [before, after] = [from, to].map((text) => text.replaceAll("\r\n", "\n"));
  return {
    text: unifiedTextDiff(before, after),
    endingsIgnored: from !== to && (before === after || (before === from) !== (after === to)),
  };
}

/** The hunks alone, without file headers; empty when the texts are the same. */
export function unifiedTextDiff(from: string, to: string): string {
  if (from === to) return "";
  const ops = script(from, to);
  const out: string[] = [];
  let oldNo = 1;
  let newNo = 1;
  let at = 0;
  while (at < ops.length) {
    if (ops[at].type === " ") {
      at += 1;
      oldNo += 1;
      newNo += 1;
      continue;
    }
    const start = Math.max(0, at - CONTEXT);
    let end = at;
    let quiet = 0;
    while (end < ops.length && quiet <= 2 * CONTEXT) {
      quiet = ops[end].type === " " ? quiet + 1 : 0;
      end += 1;
    }
    end -= Math.max(0, quiet - CONTEXT);
    // The lines before `start` in this hunk's lead were already counted.
    const oldStart = oldNo - (at - start);
    const newStart = newNo - (at - start);
    const hunk = ops.slice(start, end);
    const oldCount = hunk.filter((op) => op.type !== "+").length;
    const newCount = hunk.filter((op) => op.type !== "-").length;
    out.push(`@@ -${oldCount ? oldStart : oldStart - 1},${oldCount} +${newCount ? newStart : newStart - 1},${newCount} @@`);
    for (const op of hunk) {
      out.push(op.type + op.text);
      if (op.open) out.push("\\ No newline at end of file");
    }
    oldNo = oldStart + oldCount;
    newNo = newStart + newCount;
    at = end;
  }
  return out.length ? `${out.join("\n")}\n` : "";
}
