/**
 * Pure TypeScript resumable chunked reassembler for `FrameClass::Workspace` streams.
 *
 * Mirrors `src-tauri/crates/waylode-protocol/src/workspace_stream.rs` with zero
 * DOM, Node, or Tauri dependencies.
 */

import {
  MAX_WORKSPACE_CHUNK_RAW_BYTES,
  type WorkspaceInspectionPayload,
  type WorkspaceStreamChunk,
  type WorkspaceStreamKind,
} from "./types";

export const MAX_WORKSPACE_PAYLOAD_BYTES = 16 * 1024 * 1024;

const B64_ALPHABET =
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_LOOKUP = new Int16Array(128).fill(-1);
for (let i = 0; i < B64_ALPHABET.length; i += 1) {
  B64_LOOKUP[B64_ALPHABET.charCodeAt(i)] = i;
}

/** Pure-JS base64 decoder (zero Node Buffer or DOM atob dependency). */
export function decodeBase64ToBytes(b64: string): Uint8Array {
  const clean = b64.replace(/\s+/g, "");
  if (clean.length === 0) return new Uint8Array(0);
  if (clean.length % 4 !== 0) {
    throw new Error("Invalid base64 length");
  }
  const padding = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
  const outLen = (clean.length / 4) * 3 - padding;
  const out = new Uint8Array(outLen);
  let outIdx = 0;
  for (let i = 0; i < clean.length; i += 4) {
    const c0 = clean.charCodeAt(i);
    const c1 = clean.charCodeAt(i + 1);
    const c2 = clean.charCodeAt(i + 2);
    const c3 = clean.charCodeAt(i + 3);
    const v0 = c0 < 128 ? B64_LOOKUP[c0] : -1;
    const v1 = c1 < 128 ? B64_LOOKUP[c1] : -1;
    const v2 = c2 === 61 ? 0 : c2 < 128 ? B64_LOOKUP[c2] : -1;
    const v3 = c3 === 61 ? 0 : c3 < 128 ? B64_LOOKUP[c3] : -1;
    if (v0 < 0 || v1 < 0 || v2 < 0 || v3 < 0) {
      throw new Error("Invalid base64 character");
    }
    const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
    if (outIdx < outLen) out[outIdx++] = (triple >> 16) & 0xff;
    if (outIdx < outLen) out[outIdx++] = (triple >> 8) & 0xff;
    if (outIdx < outLen) out[outIdx++] = triple & 0xff;
  }
  return out;
}

/** Pure-JS UTF-8 decoder with `TextDecoder` fast path when available. */
export function decodeUtf8Bytes(bytes: Uint8Array): string {
  if (typeof TextDecoder !== "undefined") {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  }
  let out = "";
  for (let i = 0; i < bytes.length; ) {
    const b0 = bytes[i++];
    if (b0 < 0x80) {
      out += String.fromCharCode(b0);
    } else if ((b0 & 0xe0) === 0xc0) {
      const b1 = bytes[i++];
      out += String.fromCharCode(((b0 & 0x1f) << 6) | (b1 & 0x3f));
    } else if ((b0 & 0xf0) === 0xe0) {
      const b1 = bytes[i++];
      const b2 = bytes[i++];
      out += String.fromCharCode(
        ((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f),
      );
    } else {
      const b1 = bytes[i++];
      const b2 = bytes[i++];
      const b3 = bytes[i++];
      const cp =
        (((b0 & 0x07) << 18) |
          ((b1 & 0x3f) << 12) |
          ((b2 & 0x3f) << 6) |
          (b3 & 0x3f)) -
        0x10000;
      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
    }
  }
  return out;
}

export interface WorkspaceStreamProgress {
  readonly stream_id: string;
  readonly session_key: string;
  readonly kind: WorkspaceStreamKind;
  readonly received_chunks: number;
  readonly total_chunks: number;
  readonly received_bytes: number;
  readonly total_bytes: number;
  readonly complete: boolean;
}

/**
 * Reassembles multi-frame `WorkspaceStreamChunk`s for a single `stream_id`,
 * rejecting duplicate/replayed chunks, metadata drift, and oversized payloads.
 */
export class WorkspaceStreamAssembler {
  readonly streamId: string;
  readonly sessionKey: string;
  readonly kind: WorkspaceStreamKind;
  readonly totalChunks: number;
  readonly totalBytes: number;
  readonly payloadSha256: string;

  private readonly chunks = new Map<number, Uint8Array>();
  private receivedBytes = 0;

  constructor(firstChunk: WorkspaceStreamChunk) {
    if (!firstChunk.stream_id || firstChunk.total_chunks < 1) {
      throw new Error("Invalid workspace stream header");
    }
    if (firstChunk.total_bytes > MAX_WORKSPACE_PAYLOAD_BYTES) {
      throw new Error(
        `Workspace stream total_bytes ${firstChunk.total_bytes} exceeds ${MAX_WORKSPACE_PAYLOAD_BYTES}`,
      );
    }
    if (!/^[0-9a-f]{64}$/.test(firstChunk.payload_sha256)) {
      throw new Error("Invalid workspace payload_sha256");
    }
    this.streamId = firstChunk.stream_id;
    this.sessionKey = firstChunk.session_key;
    this.kind = firstChunk.kind;
    this.totalChunks = firstChunk.total_chunks;
    this.totalBytes = firstChunk.total_bytes;
    this.payloadSha256 = firstChunk.payload_sha256;
    this.pushChunk(firstChunk);
  }

  pushChunk(chunk: WorkspaceStreamChunk): void {
    if (
      chunk.stream_id !== this.streamId ||
      chunk.session_key !== this.sessionKey ||
      chunk.kind !== this.kind ||
      chunk.total_chunks !== this.totalChunks ||
      chunk.total_bytes !== this.totalBytes ||
      chunk.payload_sha256 !== this.payloadSha256
    ) {
      throw new Error("Workspace chunk metadata mismatch");
    }
    if (
      !Number.isInteger(chunk.chunk_index) ||
      chunk.chunk_index < 0 ||
      chunk.chunk_index >= this.totalChunks
    ) {
      throw new Error(`Workspace chunk_index ${chunk.chunk_index} out of range`);
    }
    if (this.chunks.has(chunk.chunk_index)) {
      throw new Error(`Replay detected: duplicate workspace chunk ${chunk.chunk_index}`);
    }
    if (!/^[0-9a-f]{64}$/.test(chunk.chunk_sha256)) {
      throw new Error("Invalid workspace chunk_sha256");
    }
    const raw = decodeBase64ToBytes(chunk.data_b64);
    if (raw.byteLength > MAX_WORKSPACE_CHUNK_RAW_BYTES) {
      throw new Error(
        `Workspace chunk raw length ${raw.byteLength} exceeds ${MAX_WORKSPACE_CHUNK_RAW_BYTES}`,
      );
    }
    if (this.receivedBytes + raw.byteLength > this.totalBytes) {
      throw new Error("Workspace chunk bytes exceed declared total_bytes");
    }
    this.receivedBytes += raw.byteLength;
    this.chunks.set(chunk.chunk_index, raw);
  }

  isComplete(): boolean {
    return this.chunks.size === this.totalChunks;
  }

  highestContiguousChunk(): number | undefined {
    let highest: number | undefined;
    for (let idx = 0; idx < this.totalChunks; idx += 1) {
      if (this.chunks.has(idx)) {
        highest = idx;
      } else {
        break;
      }
    }
    return highest;
  }

  getProgress(): WorkspaceStreamProgress {
    return {
      stream_id: this.streamId,
      session_key: this.sessionKey,
      kind: this.kind,
      received_chunks: this.chunks.size,
      total_chunks: this.totalChunks,
      received_bytes: this.receivedBytes,
      total_bytes: this.totalBytes,
      complete: this.isComplete(),
    };
  }

  finishPayload(): WorkspaceInspectionPayload {
    if (!this.isComplete()) {
      throw new Error(
        `Workspace stream incomplete (${this.chunks.size}/${this.totalChunks})`,
      );
    }
    const combined = new Uint8Array(this.totalBytes);
    let offset = 0;
    for (let idx = 0; idx < this.totalChunks; idx += 1) {
      const part = this.chunks.get(idx);
      if (!part) {
        throw new Error(`Missing workspace chunk ${idx}`);
      }
      combined.set(part, offset);
      offset += part.byteLength;
    }
    if (offset !== this.totalBytes) {
      throw new Error(
        `Reassembled byte count ${offset} != declared total_bytes ${this.totalBytes}`,
      );
    }
    return JSON.parse(decodeUtf8Bytes(combined)) as WorkspaceInspectionPayload;
  }
}
