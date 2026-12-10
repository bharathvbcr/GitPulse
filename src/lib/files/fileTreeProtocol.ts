/**
 * Message protocol and compact transferable row encoding for the file-tree Web
 * Worker.
 *
 * Returning 100,000 `{ kind, key, path, name, depth }` JS objects through
 * `postMessage` incurs a large structured-clone deserialization stall on the
 * UI thread. Packing rows into four flat typed arrays (`kinds`, `depths`,
 * `pathOffsets`, `pathBytes`) lets the worker transfer ownership with zero-copy
 * `ArrayBuffer` transfer and lets the main thread decode only the ~30-50
 * visible rows inside `VirtualList`.
 */

import type { FileRow } from "./fileTree";

export type StatusFilter = "all" | "modified" | "staged" | "untracked" | "conflicted";
export type SortOrder = "name-asc" | "name-desc" | "status" | "churn";

export interface WorkerStatusEntry {
  path: string;
  status_code: string;
  is_staged: boolean;
  is_conflicted: boolean;
  additions: number;
  deletions: number;
}

export interface FileTreeQueryInput {
  raw: string;
  repoRoot: string | null;
}

export interface FileTreePatch {
  files?: readonly string[];
  statuses?: readonly WorkerStatusEntry[];
  query?: FileTreeQueryInput;
  statusFilter?: StatusFilter;
  selectedExt?: string | null;
  collapsed?: Record<string, boolean>;
  sortOrder?: SortOrder;
  /** Optional synthetic per-read clock increment (ms) when main-thread Date.now is stubbed in harnesses. */
  filterClockStepMs?: number;
}

export interface FileTreeWorkerRequest {
  type: "update";
  seq: number;
  patch: FileTreePatch;
}

export interface CompactFileRowsPayload {
  /** Total number of rows. */
  count: number;
  /** 0 = dir, 1 = file (length = count). */
  kinds: Uint8Array;
  /** Nesting depth per row (length = count). */
  depths: Uint16Array;
  /** UTF-8 byte offsets into `pathBytes` (length = count + 1). */
  pathOffsets: Uint32Array;
  /** Concatenated UTF-8 encoded paths for all rows. */
  pathBytes: Uint8Array;
}

export interface FileTreeWorkerResponse {
  type: "result";
  seq: number;
  rows: CompactFileRowsPayload;
  listedCount: number;
  filteredCount: number;
  filterTruncated: boolean;
  allCollapsed: boolean;
  availableExts: string[];
  buildsPerformed: number;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

/**
 * Encodes `FileRow[]` into four transferable typed arrays.
 * Uses a fast ASCII loop for the common case and falls back to `TextEncoder`
 * for paths containing non-ASCII code units.
 */
export function encodeCompactFileRows(rows: readonly FileRow[]): CompactFileRowsPayload {
  const count = rows.length;
  const kinds = new Uint8Array(count);
  const depths = new Uint16Array(count);
  const pathOffsets = new Uint32Array(count + 1);

  if (count === 0) {
    return {
      count: 0,
      kinds,
      depths,
      pathOffsets,
      pathBytes: new Uint8Array(0),
    };
  }

  let capacity = Math.max(256, count * 48);
  let bytes = new Uint8Array(capacity);
  let offset = 0;

  const ensureCapacity = (needed: number): void => {
    if (needed <= capacity) return;
    while (capacity < needed) {
      capacity *= 2;
    }
    const grown = new Uint8Array(capacity);
    grown.set(bytes.subarray(0, offset));
    bytes = grown;
  };

  for (let i = 0; i < count; i += 1) {
    const row = rows[i];
    kinds[i] = row.kind === "dir" ? 0 : 1;
    depths[i] = row.depth;
    pathOffsets[i] = offset;

    const path = row.path;
    const len = path.length;
    // Worst-case UTF-8 expansion is 3 bytes per UTF-16 code unit (4 for surrogate pairs, which are 2 code units).
    ensureCapacity(offset + len * 3);

    let ascii = true;
    const startOffset = offset;
    for (let j = 0; j < len; j += 1) {
      const code = path.charCodeAt(j);
      if (code >= 0x80) {
        ascii = false;
        break;
      }
      bytes[offset] = code;
      offset += 1;
    }

    if (!ascii) {
      offset = startOffset;
      const encoded = textEncoder.encodeInto(path, bytes.subarray(offset));
      offset += encoded.written;
    }
  }

  pathOffsets[count] = offset;

  // Trim to exact byte length so the transferred buffer holds no slack.
  const pathBytes = offset === bytes.byteLength ? bytes : bytes.slice(0, offset);

  return {
    count,
    kinds,
    depths,
    pathOffsets,
    pathBytes,
  };
}

/**
 * Read-only view over a `CompactFileRowsPayload` that materializes `FileRow`
 * objects lazily per index and performs zero-allocation byte comparisons for
 * lookups (`findIndexByPath`, `findIndexByKey`, `parentDirectoryRowIndex`).
 */
export class CompactFileRows {
  readonly length: number;
  readonly payload: CompactFileRowsPayload;

  constructor(payload: CompactFileRowsPayload) {
    this.payload = payload;
    this.length = payload.count;
  }

  static empty(): CompactFileRows {
    return new CompactFileRows({
      count: 0,
      kinds: new Uint8Array(0),
      depths: new Uint16Array(0),
      pathOffsets: new Uint32Array(1),
      pathBytes: new Uint8Array(0),
    });
  }

  static fromRows(rows: readonly FileRow[]): CompactFileRows {
    return new CompactFileRows(encodeCompactFileRows(rows));
  }

  isDir(index: number): boolean {
    return index >= 0 && index < this.length && this.payload.kinds[index] === 0;
  }

  depthAt(index: number): number {
    if (index < 0 || index >= this.length) return 0;
    return this.payload.depths[index];
  }

  pathAt(index: number): string {
    if (index < 0 || index >= this.length) return "";
    const start = this.payload.pathOffsets[index];
    const end = this.payload.pathOffsets[index + 1];
    return textDecoder.decode(this.payload.pathBytes.subarray(start, end));
  }

  keyAt(index: number): string {
    if (index < 0 || index >= this.length) return "";
    const prefix = this.payload.kinds[index] === 0 ? "d:" : "f:";
    return `${prefix}${this.pathAt(index)}`;
  }

  at(index: number): FileRow | undefined {
    if (index < 0 || index >= this.length) return undefined;
    const isDir = this.payload.kinds[index] === 0;
    const path = this.pathAt(index);
    const slash = path.lastIndexOf("/");
    const name = slash >= 0 ? path.slice(slash + 1) : path;
    return {
      kind: isDir ? "dir" : "file",
      key: isDir ? `d:${path}` : `f:${path}`,
      path,
      name,
      depth: this.payload.depths[index],
    };
  }

  private matchBytesAt(index: number, needle: Uint8Array): boolean {
    const start = this.payload.pathOffsets[index];
    const end = this.payload.pathOffsets[index + 1];
    if (end - start !== needle.byteLength) return false;
    const buf = this.payload.pathBytes;
    for (let j = 0; j < needle.byteLength; j += 1) {
      if (buf[start + j] !== needle[j]) return false;
    }
    return true;
  }

  findIndexByPath(path: string): number {
    if (this.length === 0) return -1;
    const needle = textEncoder.encode(path);
    for (let i = 0; i < this.length; i += 1) {
      if (this.matchBytesAt(i, needle)) return i;
    }
    return -1;
  }

  findIndexByKey(key: string): number {
    if (this.length === 0 || key.length < 2) return -1;
    let targetKind: number;
    if (key.startsWith("d:")) {
      targetKind = 0;
    } else if (key.startsWith("f:")) {
      targetKind = 1;
    } else {
      return -1;
    }
    const needle = textEncoder.encode(key.slice(2));
    const kinds = this.payload.kinds;
    for (let i = 0; i < this.length; i += 1) {
      if (kinds[i] !== targetKind) continue;
      if (this.matchBytesAt(i, needle)) return i;
    }
    return -1;
  }

  findDirIndexByPath(dirPath: string): number {
    if (this.length === 0) return -1;
    const needle = textEncoder.encode(dirPath);
    const kinds = this.payload.kinds;
    for (let i = 0; i < this.length; i += 1) {
      if (kinds[i] !== 0) continue;
      if (this.matchBytesAt(i, needle)) return i;
    }
    return -1;
  }

  /**
   * Exact functional equivalent of `parentDirectoryRowIndex(rows, index)` in
   * `fileTree.ts` without materializing all rows.
   */
  parentDirectoryRowIndex(index: number): number {
    if (index < 0 || index >= this.length) return -1;
    const path = this.pathAt(index);
    const separator = path.lastIndexOf("/");
    if (separator <= 0) return -1;
    return this.findDirIndexByPath(path.slice(0, separator));
  }

  /** Returns all directory paths currently visible in this row set. */
  dirPaths(): string[] {
    const dirs: string[] = [];
    const kinds = this.payload.kinds;
    for (let i = 0; i < this.length; i += 1) {
      if (kinds[i] === 0) {
        dirs.push(this.pathAt(i));
      }
    }
    return dirs;
  }

  /** Materializes the full `FileRow[]` (primarily for tests and equivalence checks). */
  toArray(): FileRow[] {
    const out: FileRow[] = new Array(this.length);
    for (let i = 0; i < this.length; i += 1) {
      out[i] = this.at(i)!;
    }
    return out;
  }
}
