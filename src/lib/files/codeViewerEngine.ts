import { EMPTY_SEARCH, findMatches, type SearchOptions, type SearchResult } from "../text/lineSearch";

/**
 * Line count above which line indexing and full-file search offload to a
 * dedicated Web Worker instead of running synchronously on the main thread.
 */
export const CODE_VIEWER_WORKER_LINE_THRESHOLD = 10_000;

/**
 * Byte/UTF-16 length above which CodeViewer offloads line indexing and search
 * to a worker without needing to count newlines first.
 */
export const CODE_VIEWER_WORKER_BYTE_THRESHOLD = 256_000;

/**
 * Read-only view of a document's lines backed by a compact `Uint32Array` of
 * line-start offsets rather than an array of `N` substring allocations.
 */
export interface LineTable {
  readonly length: number;
  at(index: number): string;
  lineLength(index: number): number;
  offsetOf(index: number): number;
  slice(start: number, end?: number): string[];
}

export const EMPTY_LINE_TABLE: LineTable = {
  length: 0,
  at: () => "",
  lineLength: () => 0,
  offsetOf: () => 0,
  slice: () => [],
};

/**
 * Returns true when `text` exceeds the size/line threshold for off-main-thread
 * indexing and search.
 */
export function shouldUseCodeViewerWorker(text: string): boolean {
  if (text.length >= CODE_VIEWER_WORKER_BYTE_THRESHOLD) return true;
  let newlines = 0;
  let pos = -1;
  while ((pos = text.indexOf("\n", pos + 1)) !== -1) {
    newlines += 1;
    if (newlines >= CODE_VIEWER_WORKER_LINE_THRESHOLD) return true;
  }
  return false;
}

/**
 * Computes the start offset of every `\n`-delimited line in `text`.
 *
 * The resulting array has the exact same length and line boundaries as
 * `text.split("\n")`, but allocates a single `Uint32Array` instead of tens of
 * thousands of JS strings.
 */
export function computeLineOffsets(text: string): Uint32Array {
  let newlineCount = 0;
  let pos = -1;
  while ((pos = text.indexOf("\n", pos + 1)) !== -1) {
    newlineCount += 1;
  }
  const offsets = new Uint32Array(newlineCount + 1);
  offsets[0] = 0;
  let lineIdx = 1;
  pos = -1;
  while ((pos = text.indexOf("\n", pos + 1)) !== -1) {
    offsets[lineIdx] = pos + 1;
    lineIdx += 1;
  }
  return offsets;
}

/**
 * Wraps `text` and its precomputed `offsets` into a zero-allocation `LineTable`.
 */
export function createLineTable(text: string, offsets: Uint32Array): LineTable {
  const count = offsets.length;
  const textLen = text.length;

  function lineEnd(index: number): number {
    return index + 1 < count ? offsets[index + 1] - 1 : textLen;
  }

  return {
    length: count,
    at(index: number): string {
      if (index < 0 || index >= count) return "";
      return text.slice(offsets[index], lineEnd(index));
    },
    lineLength(index: number): number {
      if (index < 0 || index >= count) return 0;
      return Math.max(0, lineEnd(index) - offsets[index]);
    },
    offsetOf(index: number): number {
      if (index <= 0) return 0;
      if (index >= count) return textLen;
      return offsets[index];
    },
    slice(start: number, end = count): string[] {
      const lo = Math.max(0, Math.min(count, start));
      const hi = Math.max(lo, Math.min(count, end));
      const out = new Array<string>(hi - lo);
      for (let i = lo; i < hi; i += 1) {
        out[i - lo] = text.slice(offsets[i], lineEnd(i));
      }
      return out;
    },
  };
}

/**
 * Computes the character offset and clamped column for `(lineNum, column)` in
 * raw text without splitting the entire string into an array.
 */
export function textOffsetForLineCol(
  text: string,
  lineNum: number,
  column: number,
): { offset: number; lineLength: number } {
  const targetLine = Math.max(1, lineNum);
  let lineStart = 0;
  let currentLine = 1;
  while (currentLine < targetLine) {
    const nl = text.indexOf("\n", lineStart);
    if (nl === -1) {
      lineStart = text.length;
      break;
    }
    lineStart = nl + 1;
    currentLine += 1;
  }
  const nextNl = text.indexOf("\n", lineStart);
  const lineEnd = nextNl === -1 ? text.length : nextNl;
  const lineLength = Math.max(0, lineEnd - lineStart);
  const clampedCol = Math.max(1, Math.min(column, lineLength + 1));
  return { offset: lineStart + clampedCol - 1, lineLength };
}

/**
 * Worker-side engine owning the current document text and its `Uint32Array`
 * line offset index for off-main-thread line splitting and `findMatches`.
 */
export class CodeViewerWorkerEngine {
  private docId = 0;
  private table: LineTable = EMPTY_LINE_TABLE;

  indexDocument(docId: number, text: string): { docId: number; lineCount: number; offsets: Uint32Array } {
    const offsets = computeLineOffsets(text);
    this.docId = docId;
    this.table = createLineTable(text, offsets);
    return {
      docId,
      lineCount: offsets.length,
      offsets,
    };
  }

  search(docId: number, query: string, options: SearchOptions = {}): SearchResult {
    if (docId !== this.docId || !query.trim() || this.table.length === 0) {
      return EMPTY_SEARCH;
    }
    return findMatches(this.table, query, options);
  }

  clear(): void {
    this.docId = 0;
    this.table = EMPTY_LINE_TABLE;
  }
}
