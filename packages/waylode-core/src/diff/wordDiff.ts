/**
 * Pure TypeScript unified diff parser and bounded intra-line word diff engine.
 * Extracted from `src/lib/diff/wordDiff.ts` with zero Svelte/DOM/Tauri imports.
 */

export type DiffChunkKind = "Equal" | "Added" | "Removed";

export interface DiffSegment {
  kind: DiffChunkKind;
  text: string;
}

export interface IntraLineDiff {
  original_segments: DiffSegment[];
  modified_segments: DiffSegment[];
}

const MAX_TOKENS = 500;
const MAX_LINE_CHARS = 50_000;

function tokenizeLine(line: string, maxTokens: number): string[] {
  const tokens: string[] = [];
  const len = line.length;
  let i = 0;
  while (i < len) {
    if (tokens.length >= maxTokens) {
      tokens.push(line.slice(i));
      break;
    }
    const start = i;
    const isAlnum = isWordCode(line.charCodeAt(i));
    i += 1;
    while (i < len && isWordCode(line.charCodeAt(i)) === isAlnum) {
      i += 1;
    }
    tokens.push(line.slice(start, i));
  }
  return tokens;
}

/**
 * ASCII word-character check matching `/[A-Za-z0-9_]/` without per-character
 * regex overhead. Non-ASCII code units (including both halves of UTF-16
 * surrogate pairs) return `false` so surrogate pairs stay grouped together.
 */
function isWordCode(code: number): boolean {
  return (
    (code >= 48 && code <= 57) || // 0-9
    (code >= 65 && code <= 90) || // A-Z
    (code >= 97 && code <= 122) || // a-z
    code === 95 // _
  );
}

/**
 * Computes a flat LCS length table over integer token IDs.
 * Callers cap each side at `MAX_TOKENS + 1` (501), so values never exceed 501
 * and fit comfortably in a `Uint16Array`.
 */
function computeLcsTable(a: Int32Array, b: Int32Array): Uint16Array {
  const m = a.length;
  const n = b.length;
  const cols = n + 1;
  const dp = new Uint16Array((m + 1) * cols);
  for (let i = 1; i <= m; i++) {
    const ai = a[i - 1];
    const rowOffset = i * cols;
    const prevRowOffset = rowOffset - cols;
    for (let j = 1; j <= n; j++) {
      if (ai === b[j - 1]) {
        dp[rowOffset + j] = dp[prevRowOffset + j - 1] + 1;
      } else {
        const up = dp[prevRowOffset + j];
        const left = dp[rowOffset + j - 1];
        dp[rowOffset + j] = up >= left ? up : left;
      }
    }
  }
  return dp;
}

function mergeConsecutive(segments: DiffSegment[]): DiffSegment[] {
  const merged: DiffSegment[] = [];
  for (const seg of segments) {
    const last = merged[merged.length - 1];
    if (last && last.kind === seg.kind) {
      last.text += seg.text;
    } else {
      merged.push({ ...seg });
    }
  }
  return merged;
}

export function computeWordDiff(oldLine: string, newLine: string): IntraLineDiff {
  if (oldLine === newLine) {
    return {
      original_segments: [{ kind: "Equal", text: oldLine }],
      modified_segments: [{ kind: "Equal", text: newLine }],
    };
  }
  if (oldLine.length > MAX_LINE_CHARS || newLine.length > MAX_LINE_CHARS) {
    return {
      original_segments: [{ kind: "Removed", text: oldLine }],
      modified_segments: [{ kind: "Added", text: newLine }],
    };
  }

  const oldTokens = tokenizeLine(oldLine, MAX_TOKENS);
  const newTokens = tokenizeLine(newLine, MAX_TOKENS);
  const oldLen = oldTokens.length;
  const newLen = newTokens.length;
  const minLen = Math.min(oldLen, newLen);

  let prefixLen = 0;
  while (prefixLen < minLen && oldTokens[prefixLen] === newTokens[prefixLen]) {
    prefixLen += 1;
  }

  let suffixLen = 0;
  const maxSuffix = minLen - prefixLen;
  while (
    suffixLen < maxSuffix &&
    oldTokens[oldLen - 1 - suffixLen] === newTokens[newLen - 1 - suffixLen]
  ) {
    suffixLen += 1;
  }

  const origParts: DiffSegment[] = [];
  const modParts: DiffSegment[] = [];

  if (prefixLen > 0) {
    const prefixText = prefixLen === 1 ? oldTokens[0] : oldTokens.slice(0, prefixLen).join("");
    origParts.push({ kind: "Equal", text: prefixText });
    modParts.push({ kind: "Equal", text: prefixText });
  }

  const midOldLen = oldLen - prefixLen - suffixLen;
  const midNewLen = newLen - prefixLen - suffixLen;

  if (midOldLen === 0) {
    if (midNewLen > 0) {
      const addedText =
        midNewLen === 1
          ? newTokens[prefixLen]
          : newTokens.slice(prefixLen, prefixLen + midNewLen).join("");
      modParts.push({ kind: "Added", text: addedText });
    }
  } else if (midNewLen === 0) {
    const removedText =
      midOldLen === 1
        ? oldTokens[prefixLen]
        : oldTokens.slice(prefixLen, prefixLen + midOldLen).join("");
    origParts.push({ kind: "Removed", text: removedText });
  } else {
    const tokenIds = new Map<string, number>();
    let nextId = 0;
    const oldIds = new Int32Array(midOldLen);
    for (let k = 0; k < midOldLen; k++) {
      const tok = oldTokens[prefixLen + k];
      let id = tokenIds.get(tok);
      if (id === undefined) {
        id = nextId++;
        tokenIds.set(tok, id);
      }
      oldIds[k] = id;
    }
    const newIds = new Int32Array(midNewLen);
    for (let k = 0; k < midNewLen; k++) {
      const id = tokenIds.get(newTokens[prefixLen + k]);
      newIds[k] = id === undefined ? -1 : id;
    }

    const cols = midNewLen + 1;
    const dp = computeLcsTable(oldIds, newIds);

    let i = midOldLen;
    let j = midNewLen;
    const origMidRev: DiffSegment[] = [];
    const modMidRev: DiffSegment[] = [];

    while (i > 0 || j > 0) {
      if (i > 0 && j > 0 && oldIds[i - 1] === newIds[j - 1]) {
        const tok = oldTokens[prefixLen + i - 1];
        origMidRev.push({ kind: "Equal", text: tok });
        modMidRev.push({ kind: "Equal", text: tok });
        i -= 1;
        j -= 1;
      } else if (j > 0 && (i === 0 || dp[i * cols + (j - 1)] >= dp[(i - 1) * cols + j])) {
        modMidRev.push({ kind: "Added", text: newTokens[prefixLen + j - 1] });
        j -= 1;
      } else if (i > 0) {
        origMidRev.push({ kind: "Removed", text: oldTokens[prefixLen + i - 1] });
        i -= 1;
      }
    }

    for (let k = origMidRev.length - 1; k >= 0; k--) {
      origParts.push(origMidRev[k]);
    }
    for (let k = modMidRev.length - 1; k >= 0; k--) {
      modParts.push(modMidRev[k]);
    }
  }

  if (suffixLen > 0) {
    const suffixStart = oldLen - suffixLen;
    const suffixText = suffixLen === 1 ? oldTokens[suffixStart] : oldTokens.slice(suffixStart).join("");
    origParts.push({ kind: "Equal", text: suffixText });
    modParts.push({ kind: "Equal", text: suffixText });
  }

  return {
    original_segments: mergeConsecutive(origParts),
    modified_segments: mergeConsecutive(modParts),
  };
}

export interface AnnotatedDiffLine {
  type: "add" | "del" | "ctx" | "hdr" | "meta" | "binary";
  content: string;
  oldNo?: number;
  newNo?: number;
  segments?: DiffSegment[];
  noNewline?: boolean;
}

const HUNK_RE = /^@@\s+-(\d+)(?:,\d+)?\s+\+(\d+)(?:,\d+)?\s+@@/;

const META_PREFIXES = [
  "diff --git ",
  "index ",
  "new file mode ",
  "deleted file mode ",
  "old mode ",
  "new mode ",
  "rename from ",
  "rename to ",
  "copy from ",
  "copy to ",
  "similarity index ",
  "dissimilarity index ",
];

const PATCH_BODY_PREFIX_RE = /^[-+ \\@]/;

export function classifyMetaLine(line: string): "meta" | "binary" | null {
  if (!line) return null;
  if (line.startsWith("Binary files ") || line.startsWith("GIT binary patch")) return "binary";
  if (META_PREFIXES.some((prefix) => line.startsWith(prefix))) return "meta";
  return PATCH_BODY_PREFIX_RE.test(line) ? null : "meta";
}

export function parseUnifiedDiff(raw: string | null | undefined): AnnotatedDiffLine[] {
  const out: AnnotatedDiffLine[] = [];
  let oldNo = 0;
  let newNo = 0;
  let inHunk = false;
  let inBinaryPayload = false;
  const rows = (raw || "").split("\n");
  if (rows.length > 0 && rows[rows.length - 1] === "") rows.pop();

  for (const line of rows) {
    if (inBinaryPayload) {
      if (line.startsWith("diff --git ")) {
        inBinaryPayload = false;
      } else {
        out.push({ type: "binary", content: line });
        continue;
      }
    }
    if (line.startsWith("@@")) {
      const match = HUNK_RE.exec(line);
      if (match) {
        oldNo = parseInt(match[1], 10);
        newNo = parseInt(match[2], 10);
      } else {
        oldNo = 0;
        newNo = 0;
      }
      out.push({ type: "hdr", content: line });
      inHunk = true;
      continue;
    }
    const metaKind = classifyMetaLine(line);
    if (metaKind) {
      if (line.startsWith("diff --git ")) inHunk = false;
      out.push({ type: metaKind, content: line });
      if (line === "GIT binary patch") inBinaryPayload = true;
      continue;
    }
    if (!inHunk && (line.startsWith("+++") || line.startsWith("---"))) {
      out.push({ type: "hdr", content: line });
      continue;
    }
    if (line.startsWith("+")) {
      out.push({ type: "add", content: line, newNo: newNo || undefined });
      if (newNo) newNo += 1;
    } else if (line.startsWith("-")) {
      out.push({ type: "del", content: line, oldNo: oldNo || undefined });
      if (oldNo) oldNo += 1;
    } else if (line.startsWith("\\")) {
      if (inHunk) {
        const prev = out[out.length - 1];
        if (prev && (prev.type === "add" || prev.type === "del" || prev.type === "ctx")) {
          prev.noNewline = true;
        }
      }
      out.push({ type: "hdr", content: line });
    } else if (inHunk) {
      out.push({
        type: "ctx",
        content: line,
        oldNo: oldNo || undefined,
        newNo: newNo || undefined,
      });
      if (oldNo) oldNo += 1;
      if (newNo) newNo += 1;
    } else {
      out.push({ type: "meta", content: line });
    }
  }
  return out;
}

export interface ParseCache {
  parse(input: string | null): AnnotatedDiffLine[];
}

export function createParseCache(): ParseCache {
  let lastInput: string | null = null;
  let lastOutput: AnnotatedDiffLine[] = [];
  return {
    parse(input: string | null): AnnotatedDiffLine[] {
      if (input === lastInput) return lastOutput;
      lastInput = input;
      lastOutput = parseUnifiedDiff(input ?? "");
      return lastOutput;
    },
  };
}

export interface ReplacementBlock {
  start: number;
  addStart: number;
  end: number;
}

export function replacementBlockBounds(
  lines: AnnotatedDiffLine[],
  index: number,
): [number, number] | null {
  const block = replacementBlock(lines, index);
  return block ? [block.start, block.end] : null;
}

export function replacementBlock(
  lines: AnnotatedDiffLine[],
  index: number,
): ReplacementBlock | null {
  const line = lines[index];
  if (!line || (line.type !== "del" && line.type !== "add")) return null;
  let start = index;
  if (line.type === "add") {
    while (start > 0 && lines[start - 1].type === "add") start -= 1;
  }
  while (start > 0 && lines[start - 1].type === "del") start -= 1;
  let addStart = start;
  while (addStart < lines.length && lines[addStart].type === "del") addStart += 1;
  let end = addStart;
  while (end < lines.length && lines[end].type === "add") end += 1;
  return { start, addStart, end };
}

export const WORD_DIFF_PAIR_HALO = 24;
export const WORD_DIFF_CELL_BUDGET = 1_000_000;

function pairCellCost(oldLen: number, newLen: number): number {
  return (Math.min(oldLen, MAX_TOKENS + 1) + 1) * (Math.min(newLen, MAX_TOKENS + 1) + 1);
}

export function annotateAround(
  lines: AnnotatedDiffLine[],
  index: number,
  block: ReplacementBlock | null = replacementBlock(lines, index),
  halo: number = WORD_DIFF_PAIR_HALO,
): void {
  if (!block) return;
  const pairCount = Math.min(block.addStart - block.start, block.end - block.addStart);
  const k = index < block.addStart ? index - block.start : index - block.addStart;
  if (k < 0 || k >= pairCount) return;
  let spent = 0;
  const annotatePair = (offset: number, force: boolean): void => {
    if (offset < 0 || offset >= pairCount) return;
    const delLine = lines[block.start + offset];
    const addLine = lines[block.addStart + offset];
    if (delLine.segments || addLine.segments) return;
    const cost = pairCellCost(delLine.content.length - 1, addLine.content.length - 1);
    if (!force && spent + cost > WORD_DIFF_CELL_BUDGET) return;
    spent += cost;
    const diff = computeWordDiff(delLine.content.slice(1), addLine.content.slice(1));
    delLine.segments = diff.original_segments;
    addLine.segments = diff.modified_segments;
  };
  annotatePair(k, true);
  for (let d = 1; d <= halo; d += 1) {
    annotatePair(k - d, false);
    annotatePair(k + d, false);
  }
}

export function annotateRange(
  lines: AnnotatedDiffLine[],
  start: number,
  end: number,
): AnnotatedDiffLine[] {
  const lo = Math.max(0, start);
  const hi = Math.min(lines.length, end);
  const slice = lines.slice(lo, hi);
  let i = 0;
  while (i < slice.length) {
    if (slice[i].type === "del") {
      const delStart = i;
      while (i < slice.length && slice[i].type === "del") i += 1;
      const addStart = i;
      while (i < slice.length && slice[i].type === "add") i += 1;
      const pairCount = Math.min(addStart - delStart, i - addStart);
      for (let k = 0; k < pairCount; k++) {
        const delLine = slice[delStart + k];
        const addLine = slice[addStart + k];
        if (!delLine.segments && !addLine.segments) {
          const diff = computeWordDiff(delLine.content.slice(1), addLine.content.slice(1));
          delLine.segments = diff.original_segments;
          addLine.segments = diff.modified_segments;
        }
      }
    } else {
      i += 1;
    }
  }
  return slice;
}

export function isImagePath(path: string | null | undefined): boolean {
  if (!path) return false;
  return /\.(png|jpe?g|gif|webp|bmp|svg)$/i.test(path);
}

export function annotateUnifiedDiff(raw: string): AnnotatedDiffLine[] {
  const parsed = parseUnifiedDiff(raw);
  return annotateRange(parsed, 0, parsed.length);
}

export function emptyDiffCopy(isMerge: boolean): { title: string; hint: string } {
  if (isMerge) {
    return {
      title: "Merge commit — no textual diff",
      hint: "Git omits the combined diff for merges that resolved cleanly. Open one of its parents or pick a changed file from the commit details.",
    };
  }
  return {
    title: "No diff selected",
    hint: "Select a changed file from the sidebar or a commit from the graph to view diffs.",
  };
}
