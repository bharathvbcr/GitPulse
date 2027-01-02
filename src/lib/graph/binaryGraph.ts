// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Compact binary decoder for `cmd_get_commit_graph` (`GPBG` v1).
 *
 * Rust (`src-tauri/src/graph/binary.rs`) serializes solved commit graphs as a
 * fixed 64-byte little-endian header followed by 4/8-byte aligned columnar
 * typed-array blocks, lane-lifecycle segments (replacing per-row `active_lanes`
 * and `active_lane_colors` duplication), UTF-8 string tables, and a small
 * metadata JSON tail.
 *
 * This module only unpacks solved columns and lane segments — Rust remains the
 * sole owner of lane placement, mainline pinning, and color assignment.
 */

import type {
  CollapsedLinearRun,
  LaneConnection,
  SupernodeMetadata,
  VisualCommitRow,
} from "../canvas/GraphRenderer";
import type {
  CommitGraphPayload,
  CommitGraphSlice,
  CrossingEdge,
  RefDecoration,
} from "../stores/graphStore";
import type { CommitGraphState } from "../storage/types";

const MAGIC = 0x47425047; // "GPBG" in little-endian
const VERSION = 1;
const HEADER_BYTES = 64;

const FLAG_HAS_MORE = 1 << 0;
const FLAG_UNCHANGED = 1 << 1;
const FLAG_WINDOW_UNCHANGED = 1 << 2;
const FLAG_RAW_SHA1_OIDS = 1 << 3;
const FLAG_WIDE_LANES = 1 << 4;
const FLAG_SEPARATE_FROM_LANE = 1 << 5;
const FLAG_SEPARATE_PARENT_STARTS = 1 << 6;
const FLAG_WIDE_AUTHORS = 1 << 7;
const FLAG_COMPRESSED_SUMMARIES = 1 << 8;

const ROW_FLAG_IS_MERGE = 1 << 0;
const ROW_FLAG_IS_ROOT = 1 << 1;
const ROW_FLAG_IS_MAINLINE = 1 << 2;

const CONN_OFFSET_MASK = 0x3fff_ffff;
const CONN_FLAG_IS_MERGE = 0x4000_0000;
const CONN_FLAG_IS_DANGLING = 0x8000_0000;

const IS_LITTLE_ENDIAN = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;

const HEX_BYTES: readonly string[] = Array.from({ length: 256 }, (_, i) =>
  i.toString(16).padStart(2, "0"),
);

const textDecoder = new TextDecoder("utf-8", { fatal: true });

/**
 * Compact lane-lifecycle segment table attached to a decoded `rows` array via
 * WeakMap so `GraphRenderer` and `laneDisplay` can render pass-through rails
 * and compute peak width without allocating per-row `active_lanes` arrays.
 */
export interface LaneSegmentTable {
  readonly rowCount: number;
  readonly segmentCount: number;
  readonly maxOccupiedLane: number;
  readonly startRow: Uint32Array;
  readonly endRowExcl: Uint32Array;
  readonly column: Uint32Array;
  readonly color: Uint32Array;
  /** Prefix maximum of `endRowExcl[0..=i]` for O(log S + K) range queries. */
  readonly prefixMaxEnd: Uint32Array;
  /** Fast O(1) lookup of a row's own lane column without touching lazy getters. */
  laneOfRow(rowIndex: number): number;
}

const segmentTables = new WeakMap<object, LaneSegmentTable>();
const binaryRowSignatures = new WeakMap<object, string>();

/** Returns the lane-lifecycle segment table for binary-decoded rows, or null for legacy rows. */
export function getLaneSegmentTable(rows: readonly unknown[]): LaneSegmentTable | null {
  return segmentTables.get(rows as object) ?? null;
}

/** Returns the precomputed canonical rows signature for binary-decoded rows, or null for legacy rows. */
export function getBinaryRowsSignature(rows: readonly unknown[]): string | null {
  return binaryRowSignatures.get(rows as object) ?? null;
}

/** True when `value` is a binary IPC buffer returned by `tauri::ipc::Response`. */
export function isBinaryCommitGraph(value: unknown): value is ArrayBuffer | Uint8Array {
  return value instanceof ArrayBuffer || value instanceof Uint8Array;
}

function alignUp(offset: number, align: number): number {
  const rem = offset % align;
  return rem === 0 ? offset : offset + (align - rem);
}

class BinaryReader {
  readonly bytes: Uint8Array;
  readonly view: DataView;
  readonly baseOffset: number;
  readonly buffer: ArrayBuffer;
  pos = 0;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.buffer = bytes.buffer as ArrayBuffer;
    this.baseOffset = bytes.byteOffset;
    this.view = new DataView(this.buffer, this.baseOffset, bytes.byteLength);
  }

  private requireRange(byteLen: number, label: string): number {
    if (byteLen < 0 || this.pos + byteLen > this.bytes.byteLength) {
      throw new Error(
        `GPBG binary graph truncated while reading ${label} at offset ${this.pos} (need ${byteLen} bytes, have ${this.bytes.byteLength - this.pos})`,
      );
    }
    const start = this.pos;
    this.pos += byteLen;
    return start;
  }

  align(alignment: number): void {
    const next = alignUp(this.pos, alignment);
    if (next > this.bytes.byteLength) {
      throw new Error(
        `GPBG binary graph truncated while aligning to ${alignment} bytes at offset ${this.pos}`,
      );
    }
    this.pos = next;
  }

  readU32Array(count: number, label: string): Uint32Array {
    this.align(4);
    if (count === 0) return new Uint32Array(0);
    const start = this.requireRange(count * 4, label);
    const absOffset = this.baseOffset + start;
    if (IS_LITTLE_ENDIAN && absOffset % 4 === 0) {
      return new Uint32Array(this.buffer, absOffset, count);
    }
    const out = new Uint32Array(count);
    for (let i = 0; i < count; i++) {
      out[i] = this.view.getUint32(start + i * 4, true);
    }
    return out;
  }

  readU16Array(count: number, label: string): Uint16Array {
    this.align(4);
    if (count === 0) return new Uint16Array(0);
    const start = this.requireRange(count * 2, label);
    const absOffset = this.baseOffset + start;
    if (IS_LITTLE_ENDIAN && absOffset % 2 === 0) {
      return new Uint16Array(this.buffer, absOffset, count);
    }
    const out = new Uint16Array(count);
    for (let i = 0; i < count; i++) {
      out[i] = this.view.getUint16(start + i * 2, true);
    }
    return out;
  }

  readI64Numbers(count: number, label: string): Float64Array {
    this.align(8);
    if (count === 0) return new Float64Array(0);
    const start = this.requireRange(count * 8, label);
    const out = new Float64Array(count);
    const absOffset = this.baseOffset + start;
    if (IS_LITTLE_ENDIAN && absOffset % 4 === 0) {
      const u32 = new Uint32Array(this.buffer, absOffset, count * 2);
      const i32 = new Int32Array(this.buffer, absOffset, count * 2);
      for (let i = 0; i < count; i++) {
        out[i] = u32[i * 2] + i32[i * 2 + 1] * 4294967296;
      }
      return out;
    }
    for (let i = 0; i < count; i++) {
      const lo = this.view.getUint32(start + i * 8, true);
      const hi = this.view.getInt32(start + i * 8 + 4, true);
      out[i] = lo + hi * 4294967296;
    }
    return out;
  }

  readU8Slice(count: number, label: string, align = 1): Uint8Array {
    if (align > 1) this.align(align);
    if (count === 0) return new Uint8Array(0);
    const start = this.requireRange(count, label);
    return this.bytes.subarray(start, start + count);
  }
}

function validateMonotonicOffsets(
  offsets: Uint32Array,
  expectedCount: number,
  maxBytes: number,
  label: string,
): void {
  if (expectedCount === 0) return;
  if (offsets.length !== expectedCount + 1) {
    throw new Error(`GPBG ${label} offsets length mismatch`);
  }
  if (offsets[0] !== 0) {
    throw new Error(`GPBG ${label} offsets must start at 0`);
  }
  let prev = 0;
  for (let i = 1; i <= expectedCount; i++) {
    const cur = offsets[i];
    if (cur < prev || cur > maxBytes) {
      throw new Error(`GPBG ${label} offset out of bounds at ${i}: ${cur} (max ${maxBytes})`);
    }
    prev = cur;
  }
}

function decodeHexOid(bytes: Uint8Array, rowIndex: number): string {
  const base = rowIndex * 20;
  return (
    HEX_BYTES[bytes[base]] +
    HEX_BYTES[bytes[base + 1]] +
    HEX_BYTES[bytes[base + 2]] +
    HEX_BYTES[bytes[base + 3]] +
    HEX_BYTES[bytes[base + 4]] +
    HEX_BYTES[bytes[base + 5]] +
    HEX_BYTES[bytes[base + 6]] +
    HEX_BYTES[bytes[base + 7]] +
    HEX_BYTES[bytes[base + 8]] +
    HEX_BYTES[bytes[base + 9]] +
    HEX_BYTES[bytes[base + 10]] +
    HEX_BYTES[bytes[base + 11]] +
    HEX_BYTES[bytes[base + 12]] +
    HEX_BYTES[bytes[base + 13]] +
    HEX_BYTES[bytes[base + 14]] +
    HEX_BYTES[bytes[base + 15]] +
    HEX_BYTES[bytes[base + 16]] +
    HEX_BYTES[bytes[base + 17]] +
    HEX_BYTES[bytes[base + 18]] +
    HEX_BYTES[bytes[base + 19]]
  );
}

function findOverrideIndex(indices: Uint32Array, target: number): number {
  let lo = 0;
  let hi = indices.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const v = indices[mid];
    if (v === target) return mid;
    if (v < target) lo = mid + 1;
    else hi = mid - 1;
  }
  return -1;
}

/** First index `i` where `arr[i] >= value`, or `arr.length`. */
export function upperBound(arr: Uint32Array, value: number): number {
  let lo = 0;
  let hi = arr.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (arr[mid] < value) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** Collects active `(lane, color)` pairs at `rowIndex` sorted ascending by column. */
function queryActiveLanesAt(
  table: LaneSegmentTable,
  rowIndex: number,
): { lanes: number[]; colors: number[] } {
  if (table.segmentCount === 0) return { lanes: [], colors: [] };
  const end = upperBound(table.startRow, rowIndex + 1);
  const pairs: Array<[number, number]> = [];
  for (let s = end - 1; s >= 0; s--) {
    if (table.prefixMaxEnd[s] <= rowIndex) break;
    if (table.endRowExcl[s] > rowIndex) {
      pairs.push([table.column[s], table.color[s]]);
    }
  }
  if (pairs.length > 1) {
    pairs.sort((a, b) => a[0] - b[0]);
  }
  const lanes = new Array<number>(pairs.length);
  const colors = new Array<number>(pairs.length);
  for (let i = 0; i < pairs.length; i++) {
    lanes[i] = pairs[i][0];
    colors[i] = pairs[i][1];
  }
  return { lanes, colors };
}

/**
 * Fast 64-bit FNV-1a-style hash (split into two 32-bit lanes) over the
 * canonical binary row/edge/segment bytes so `graphStore` can detect identical
 * 100k-row reloads in ~1 ms without materializing lazy row getters.
 */
function computeBinarySignature(bytes: Uint8Array, endOffset: number): string {
  let h1 = 0x811c9dc5 >>> 0;
  let h2 = 0x01000193 >>> 0;
  const wordEnd = endOffset & ~3;
  const view = new DataView(bytes.buffer, bytes.byteOffset, endOffset);
  for (let i = 0; i < wordEnd; i += 4) {
    const w = view.getUint32(i, true);
    h1 = Math.imul(h1 ^ w, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ (w ^ (i >>> 2)), 0x85ebca6b) >>> 0;
  }
  for (let i = wordEnd; i < endOffset; i++) {
    const b = bytes[i];
    h1 = Math.imul(h1 ^ b, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) >>> 0;
  }
  return `gpbg:${endOffset}:${h1.toString(16).padStart(8, "0")}${h2.toString(16).padStart(8, "0")}`;
}

interface BinaryMetaTail {
  head_id?: string | null;
  refs?: RefDecoration[];
  warnings?: string[];
  notices?: string[];
  mainline_id?: string | null;
  mainline_name?: string | null;
  graph_token?: string | null;
  handle?: string | null;
  total_rows?: number | null;
  max_lane?: number | null;
  start_row?: number | null;
  boundary_active_lanes?: number[];
  boundary_active_lane_colors?: number[];
  crossing_edges?: CrossingEdge[];
  supernodes?: Array<[number, SupernodeMetadata]>;
  collapsed_runs?: Array<[number, CollapsedLinearRun]>;
  provisional?: boolean;
  commit_graph_state?: CommitGraphState | null;
}

interface DecodedGpbgFrame {
  rows: VisualCommitRow[];
  meta: BinaryMetaTail;
  hasMore: boolean;
  unchanged: boolean;
  windowUnchanged: boolean;
  maxOccupiedLane: number;
}

/**
 * Inflates a raw deflate (`deflate-raw`) byte slice using Web `DecompressionStream`,
 * streaming writes concurrently with reads and capping output at `expectedLen + 1`
 * bytes to prevent zip-bomb memory exhaustion and reject length mismatches.
 */
async function inflateRawBounded(
  compressed: Uint8Array,
  expectedLen: number,
): Promise<Uint8Array> {
  const ds = new DecompressionStream("deflate-raw");
  const writer = ds.writable.getWriter();
  const reader = ds.readable.getReader();

  // Copy into a standalone ArrayBuffer-backed Uint8Array and write concurrently
  // so backpressure on large inflated payloads cannot deadlock the stream.
  const inputCopy = new Uint8Array(compressed.byteLength);
  inputCopy.set(compressed);
  const writePromise = writer
    .write(inputCopy)
    .then(() => writer.close())
    .catch((err: unknown) => err);

  const chunks: Uint8Array[] = [];
  let total = 0;
  const limit = expectedLen + 1;
  let overflowed = false;

  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      if (value && value.byteLength > 0) {
        total += value.byteLength;
        if (total >= limit) {
          overflowed = true;
          await reader.cancel("GPBG inflated summary_bytes exceeded expected length");
          break;
        }
        chunks.push(value);
      }
    }
  } catch (err) {
    await writePromise;
    throw new Error(
      `GPBG failed to inflate summary_bytes: ${err instanceof Error ? err.message : String(err)}`,
    );
  } finally {
    reader.releaseLock();
  }

  const writeErr = await writePromise;
  if (overflowed) {
    throw new Error(`GPBG inflated summary_bytes exceeded expected length ${expectedLen}`);
  }
  if (writeErr !== undefined) {
    throw new Error(
      `GPBG failed to inflate summary_bytes: ${writeErr instanceof Error ? writeErr.message : String(writeErr)}`,
    );
  }
  if (total !== expectedLen) {
    throw new Error(
      `GPBG inflated summary_bytes length mismatch: got ${total}, expected ${expectedLen}`,
    );
  }

  if (chunks.length === 1) {
    return chunks[0];
  }
  const out = new Uint8Array(expectedLen);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

async function decodeGpbgFrame(input: ArrayBuffer | Uint8Array): Promise<DecodedGpbgFrame> {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (bytes.byteLength < HEADER_BYTES) {
    throw new Error(
      `GPBG binary graph too short for header (${bytes.byteLength} < ${HEADER_BYTES})`,
    );
  }

  const reader = new BinaryReader(bytes);
  const header = reader.readU32Array(16, "header");
  const magic = header[0];
  const version = header[1];
  if (magic !== MAGIC) {
    throw new Error(`GPBG invalid magic: 0x${magic.toString(16)}`);
  }
  if (version !== VERSION) {
    throw new Error(`GPBG unsupported version: ${version}`);
  }

  const flags = header[2];
  const rowCount = header[3];
  const connCount = header[4];
  const parentCount = header[5];
  const segmentCount = header[6];
  const authorCount = header[7];
  const overrideParentCount = header[8];
  const maxOccupiedLane = header[9];
  const idBytesLen = header[10];
  const summaryBytesLen = header[11];
  const authorBytesLen = header[12];
  const overrideParentBytesLen = header[13];
  const metaJsonLen = header[14];
  const compressedSummaryBytesLen = header[15];

  const hasMore = (flags & FLAG_HAS_MORE) !== 0;
  const unchanged = (flags & FLAG_UNCHANGED) !== 0;
  const windowUnchanged = (flags & FLAG_WINDOW_UNCHANGED) !== 0;
  const rawSha1Oids = (flags & FLAG_RAW_SHA1_OIDS) !== 0;
  const wideLanes = (flags & FLAG_WIDE_LANES) !== 0;
  const separateFromLane = (flags & FLAG_SEPARATE_FROM_LANE) !== 0;
  const separateParentStarts = (flags & FLAG_SEPARATE_PARENT_STARTS) !== 0;
  const wideAuthors = (flags & FLAG_WIDE_AUTHORS) !== 0;
  const compressedSummaries = (flags & FLAG_COMPRESSED_SUMMARIES) !== 0;

  if (rawSha1Oids && idBytesLen !== rowCount * 20) {
    throw new Error(
      `GPBG raw SHA-1 OID byte length mismatch: ${idBytesLen} !== ${rowCount * 20}`,
    );
  }
  if (!compressedSummaries && compressedSummaryBytesLen !== 0) {
    throw new Error(
      `GPBG compressed_summary_bytes_len must be 0 without FLAG_COMPRESSED_SUMMARIES (got ${compressedSummaryBytesLen})`,
    );
  }
  if (compressedSummaries && summaryBytesLen > 0 && compressedSummaryBytesLen === 0) {
    throw new Error(
      "GPBG compressed_summary_bytes_len must be non-zero when FLAG_COMPRESSED_SUMMARIES is set for non-empty summaries",
    );
  }
  if (compressedSummaries && rowCount === 0 && compressedSummaryBytesLen !== 0) {
    throw new Error(
      `GPBG compressed_summary_bytes_len must be 0 for empty graph (got ${compressedSummaryBytesLen})`,
    );
  }

  // 1. Timestamps
  const timestamps = reader.readI64Numbers(rowCount, "timestamps");

  // 2. Row lane / color / flags
  let rowPacked: Uint32Array | null = null;
  let rowLaneWide: Uint32Array | null = null;
  let rowColorWide: Uint32Array | null = null;
  let rowFlagsWide: Uint8Array | null = null;
  if (!wideLanes) {
    rowPacked = reader.readU32Array(rowCount, "row_packed");
  } else {
    rowLaneWide = reader.readU32Array(rowCount, "row_lane");
    rowColorWide = reader.readU32Array(rowCount, "row_color");
    rowFlagsWide = reader.readU8Slice(rowCount, "row_flags", 4);
  }

  // 3. Author indices
  const authorIdx: Uint16Array | Uint32Array = wideAuthors
    ? reader.readU32Array(rowCount, "author_idx_u32")
    : reader.readU16Array(rowCount, "author_idx_u16");

  // 4. Connection starts
  const connStarts =
    rowCount > 0 ? reader.readU32Array(rowCount + 1, "conn_starts") : new Uint32Array(0);
  validateMonotonicOffsets(connStarts, rowCount, connCount, "conn_starts");

  // 5. Connections
  const connOffsetFlags = reader.readU32Array(connCount, "conn_offset_flags");
  let connLaneColor: Uint32Array | null = null;
  let connToLaneWide: Uint32Array | null = null;
  let connColorWide: Uint32Array | null = null;
  if (!wideLanes) {
    connLaneColor = reader.readU32Array(connCount, "conn_lane_color");
  } else {
    connToLaneWide = reader.readU32Array(connCount, "conn_to_lane");
    connColorWide = reader.readU32Array(connCount, "conn_color");
  }
  const connFromLane = separateFromLane
    ? reader.readU32Array(connCount, "conn_from_lane")
    : null;

  // 6. Optional parent starts
  const parentStarts =
    separateParentStarts && rowCount > 0
      ? reader.readU32Array(rowCount + 1, "parent_starts")
      : connStarts;
  if (separateParentStarts) {
    validateMonotonicOffsets(parentStarts, rowCount, parentCount, "parent_starts");
  } else if (parentCount !== connCount) {
    throw new Error(
      `GPBG parent count (${parentCount}) must equal connection count (${connCount}) without separate parent starts`,
    );
  }

  // 7. Lane-lifecycle segments
  const segStartRow = reader.readU32Array(segmentCount, "seg_start_row");
  const segEndRowExcl = reader.readU32Array(segmentCount, "seg_end_row_excl");
  const segColumn = reader.readU32Array(segmentCount, "seg_column");
  const segColor = reader.readU32Array(segmentCount, "seg_color");

  const prefixMaxEnd = new Uint32Array(segmentCount);
  let runningMaxEnd = 0;
  for (let s = 0; s < segmentCount; s++) {
    const start = segStartRow[s];
    const end = segEndRowExcl[s];
    if (s > 0 && start < segStartRow[s - 1]) {
      throw new Error(`GPBG segments not sorted by start_row at index ${s}`);
    }
    if (end > rowCount) {
      throw new Error(`GPBG segment end_row_excl out of bounds at ${s}: ${end} > ${rowCount}`);
    }
    if (end > runningMaxEnd) runningMaxEnd = end;
    prefixMaxEnd[s] = runningMaxEnd;
  }

  // 8. Commit IDs
  let idOffsets: Uint32Array | null = null;
  let idBytes: Uint8Array;
  if (rawSha1Oids) {
    idBytes = reader.readU8Slice(idBytesLen, "raw_sha1_oids", 4);
  } else {
    idOffsets =
      rowCount > 0 ? reader.readU32Array(rowCount + 1, "id_offsets") : new Uint32Array(0);
    validateMonotonicOffsets(idOffsets, rowCount, idBytesLen, "id_offsets");
    idBytes = reader.readU8Slice(idBytesLen, "id_bytes", 1);
  }

  // 9. Summaries
  const summaryOffsets =
    rowCount > 0 ? reader.readU32Array(rowCount + 1, "summary_offsets") : new Uint32Array(0);
  validateMonotonicOffsets(summaryOffsets, rowCount, summaryBytesLen, "summary_offsets");
  const summaryBytes =
    rowCount > 0 && compressedSummaries
      ? await inflateRawBounded(
          reader.readU8Slice(compressedSummaryBytesLen, "compressed_summary_bytes", 1),
          summaryBytesLen,
        )
      : reader.readU8Slice(summaryBytesLen, "summary_bytes", 1);

  // 10. Interned authors
  const authorStrOffsets =
    authorCount > 0
      ? reader.readU32Array(authorCount * 2 + 1, "author_str_offsets")
      : new Uint32Array(0);
  validateMonotonicOffsets(authorStrOffsets, authorCount * 2, authorBytesLen, "author_str_offsets");
  const authorBytes = reader.readU8Slice(authorBytesLen, "author_bytes", 1);

  const authorNames = new Array<string>(authorCount);
  const authorEmails = new Array<string>(authorCount);
  for (let a = 0; a < authorCount; a++) {
    const n0 = authorStrOffsets[a * 2];
    const n1 = authorStrOffsets[a * 2 + 1];
    const e1 = authorStrOffsets[a * 2 + 2];
    authorNames[a] = textDecoder.decode(authorBytes.subarray(n0, n1));
    authorEmails[a] = textDecoder.decode(authorBytes.subarray(n1, e1));
  }

  // 11. Override parent IDs
  const overrideParentIdx = reader.readU32Array(overrideParentCount, "override_parent_idx");
  const overrideParentOffsets =
    overrideParentCount > 0
      ? reader.readU32Array(overrideParentCount + 1, "override_parent_offsets")
      : new Uint32Array(0);
  validateMonotonicOffsets(
    overrideParentOffsets,
    overrideParentCount,
    overrideParentBytesLen,
    "override_parent_offsets",
  );
  const overrideParentBytes = reader.readU8Slice(
    overrideParentBytesLen,
    "override_parent_bytes",
    1,
  );

  // Hash everything before the metadata JSON tail as the canonical rows signature.
  const rowsDataEnd = reader.pos;

  // 12. Metadata JSON tail
  const metaBytes = reader.readU8Slice(metaJsonLen, "meta_json", 4);
  const meta: BinaryMetaTail =
    metaJsonLen > 0 ? (JSON.parse(textDecoder.decode(metaBytes)) as BinaryMetaTail) : {};

  let supernodesByRow: Map<number, SupernodeMetadata> | null = null;
  if (meta.supernodes && meta.supernodes.length > 0) {
    supernodesByRow = new Map<number, SupernodeMetadata>();
    for (const [rowIdx, supernode] of meta.supernodes) {
      if (!Number.isInteger(rowIdx) || rowIdx < 0 || rowIdx >= rowCount) {
        throw new Error(
          `GPBG supernode row index out of bounds: ${rowIdx} (rowCount ${rowCount})`,
        );
      }
      supernodesByRow.set(rowIdx, supernode);
    }
  }

  let collapsedRunsByRow: Map<number, CollapsedLinearRun> | null = null;
  if (meta.collapsed_runs && meta.collapsed_runs.length > 0) {
    collapsedRunsByRow = new Map<number, CollapsedLinearRun>();
    for (const [rowIdx, run] of meta.collapsed_runs) {
      if (!Number.isInteger(rowIdx) || rowIdx < 0 || rowIdx >= rowCount) {
        throw new Error(
          `GPBG collapsed_run row index out of bounds: ${rowIdx} (rowCount ${rowCount})`,
        );
      }
      collapsedRunsByRow.set(rowIdx, run);
    }
  }

  const laneOfRow = (i: number): number =>
    rowPacked !== null ? rowPacked[i] & 0xffff : rowLaneWide![i];
  const colorOfRow = (i: number): number =>
    rowPacked !== null ? (rowPacked[i] >>> 16) & 0xff : rowColorWide![i];
  const flagsOfRow = (i: number): number =>
    rowPacked !== null ? (rowPacked[i] >>> 24) & 0xff : rowFlagsWide![i];

  const segTable: LaneSegmentTable = {
    rowCount,
    segmentCount,
    maxOccupiedLane,
    startRow: segStartRow,
    endRowExcl: segEndRowExcl,
    column: segColumn,
    color: segColor,
    prefixMaxEnd,
    laneOfRow,
  };

  // Lazily decoded commit ID cache (only populated for rows whose `id` is read).
  const idCache = new Array<string | undefined>(rowCount);
  const idAt = (i: number): string => {
    const hit = idCache[i];
    if (hit !== undefined) return hit;
    const decoded = rawSha1Oids
      ? decodeHexOid(idBytes, i)
      : textDecoder.decode(idBytes.subarray(idOffsets![i], idOffsets![i + 1]));
    idCache[i] = decoded;
    return decoded;
  };

  const summaryAt = (i: number): string =>
    textDecoder.decode(summaryBytes.subarray(summaryOffsets[i], summaryOffsets[i + 1]));

  const connectionsAt = (i: number): LaneConnection[] => {
    const start = connStarts[i];
    const end = connStarts[i + 1];
    const len = end - start;
    if (len === 0) return [];
    const fromLaneDefault = laneOfRow(i);
    const out = new Array<LaneConnection>(len);
    for (let k = 0; k < len; k++) {
      const e = start + k;
      const offFlags = connOffsetFlags[e];
      const toLane =
        connLaneColor !== null ? connLaneColor[e] & 0xffff : connToLaneWide![e];
      const colorIndex =
        connLaneColor !== null ? (connLaneColor[e] >>> 16) & 0xff : connColorWide![e];
      out[k] = {
        from_lane: connFromLane !== null ? connFromLane[e] : fromLaneDefault,
        to_lane: toLane,
        to_row_offset: offFlags & CONN_OFFSET_MASK,
        is_merge: (offFlags & CONN_FLAG_IS_MERGE) !== 0,
        color_index: colorIndex,
        is_dangling: (offFlags & CONN_FLAG_IS_DANGLING) !== 0,
      };
    }
    return out;
  };

  const parentIdsAt = (i: number): string[] => {
    const start = parentStarts[i];
    const end = parentStarts[i + 1];
    const len = end - start;
    if (len === 0) return [];
    const out = new Array<string>(len);
    for (let k = 0; k < len; k++) {
      const flat = start + k;
      const ov =
        overrideParentCount > 0 ? findOverrideIndex(overrideParentIdx, flat) : -1;
      if (ov >= 0) {
        out[k] = textDecoder.decode(
          overrideParentBytes.subarray(overrideParentOffsets[ov], overrideParentOffsets[ov + 1]),
        );
      } else {
        const offset = connOffsetFlags[flat] & CONN_OFFSET_MASK;
        const target = i + offset;
        out[k] = target < rowCount ? idAt(target) : "";
      }
    }
    return out;
  };

  // Validate author indices in O(N) up front so corrupt indices throw at decode time.
  for (let i = 0; i < rowCount; i++) {
    if (authorIdx[i] >= authorCount) {
      throw new Error(`GPBG author index out of bounds at row ${i}: ${authorIdx[i]}`);
    }
  }

  // Prototype with lazy getters so 100k rows allocate only tiny 1-field wrapper
  // objects (~32 bytes each) and never materialize per-row active_lanes arrays.
  class BinaryVisualCommitRow implements VisualCommitRow {
    readonly _i: number;
    private _summary?: string;
    private _parentIds?: string[];
    private _connections?: LaneConnection[];
    private _active?: { lanes: number[]; colors: number[] };

    constructor(index: number) {
      this._i = index;
    }

    get id(): string {
      return idAt(this._i);
    }

    get parent_ids(): string[] {
      let cached = this._parentIds;
      if (cached === undefined) {
        cached = parentIdsAt(this._i);
        this._parentIds = cached;
      }
      return cached;
    }

    get summary(): string {
      let cached = this._summary;
      if (cached === undefined) {
        cached = summaryAt(this._i);
        this._summary = cached;
      }
      return cached;
    }

    get author_name(): string {
      return authorNames[authorIdx[this._i]];
    }

    get author_email(): string {
      return authorEmails[authorIdx[this._i]];
    }

    get timestamp(): number {
      return timestamps[this._i];
    }

    get lane(): number {
      return laneOfRow(this._i);
    }

    get color_index(): number {
      return colorOfRow(this._i);
    }

    get active_lanes(): number[] {
      let cached = this._active;
      if (cached === undefined) {
        cached = queryActiveLanesAt(segTable, this._i);
        this._active = cached;
      }
      return cached.lanes;
    }

    get active_lane_colors(): number[] {
      let cached = this._active;
      if (cached === undefined) {
        cached = queryActiveLanesAt(segTable, this._i);
        this._active = cached;
      }
      return cached.colors;
    }

    get connections(): LaneConnection[] {
      let cached = this._connections;
      if (cached === undefined) {
        cached = connectionsAt(this._i);
        this._connections = cached;
      }
      return cached;
    }

    get is_merge(): boolean {
      return (flagsOfRow(this._i) & ROW_FLAG_IS_MERGE) !== 0;
    }

    get is_root(): boolean {
      return (flagsOfRow(this._i) & ROW_FLAG_IS_ROOT) !== 0;
    }

    get is_mainline(): boolean {
      return (flagsOfRow(this._i) & ROW_FLAG_IS_MAINLINE) !== 0;
    }

    get collapsed_run(): CollapsedLinearRun | undefined {
      return collapsedRunsByRow?.get(this._i);
    }

    get supernode(): SupernodeMetadata | undefined {
      return supernodesByRow?.get(this._i);
    }
  }

  const rows: VisualCommitRow[] = new Array<VisualCommitRow>(rowCount);
  for (let i = 0; i < rowCount; i++) {
    rows[i] = new BinaryVisualCommitRow(i);
  }

  segmentTables.set(rows, segTable);
  binaryRowSignatures.set(rows, computeBinarySignature(bytes, rowsDataEnd));

  return {
    rows,
    meta,
    hasMore,
    unchanged,
    windowUnchanged,
    maxOccupiedLane,
  };
}

/**
 * Decodes a `GPBG` v1 binary commit-graph frame into a `CommitGraphPayload`
 * with lazy row accessors and a zero-duplication `LaneSegmentTable`.
 */
export async function decodeCommitGraphBinary(
  input: ArrayBuffer | Uint8Array,
): Promise<CommitGraphPayload> {
  const { rows, meta, hasMore, unchanged, windowUnchanged } = await decodeGpbgFrame(input);
  const payload: CommitGraphPayload = {
    rows,
    head_id: meta.head_id ?? null,
    refs: meta.refs ?? [],
    has_more: hasMore,
    warnings: meta.warnings ?? [],
    notices: meta.notices ?? [],
    mainline_id: meta.mainline_id ?? null,
    mainline_name: meta.mainline_name ?? null,
    graph_token: meta.graph_token ?? null,
    unchanged,
    window_unchanged: windowUnchanged,
  };
  if (meta.handle != null) {
    payload.handle = meta.handle;
  }
  if (meta.total_rows != null) {
    payload.total_rows = meta.total_rows;
  }
  if (meta.max_lane != null) {
    payload.max_lane = meta.max_lane;
  }
  if (meta.provisional === true) {
    payload.provisional = true;
  }
  if (meta.commit_graph_state != null) {
    payload.commit_graph_state = meta.commit_graph_state;
  }
  return payload;
}

/**
 * Decodes a `GPBG` v1 binary viewport slice frame returned by
 * `cmd_get_commit_graph_slice` into a `CommitGraphSlice`, registering its
 * `LaneSegmentTable` in `segmentTables` so `GraphRenderer.render` stays on its
 * segment fast path past row 250.
 */
export async function decodeBinaryCommitGraphSlice(
  input: ArrayBuffer | Uint8Array,
): Promise<CommitGraphSlice> {
  const { rows, meta, maxOccupiedLane } = await decodeGpbgFrame(input);
  return {
    handle: meta.handle ?? "",
    start_row: meta.start_row ?? 0,
    total_rows: meta.total_rows ?? rows.length,
    max_lane: meta.max_lane ?? maxOccupiedLane,
    rows,
    boundary_active_lanes: meta.boundary_active_lanes ?? [],
    boundary_active_lane_colors: meta.boundary_active_lane_colors ?? [],
    crossing_edges: meta.crossing_edges ?? [],
  };
}
