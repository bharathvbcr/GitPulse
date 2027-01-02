// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import fixture from "./fixtures/binary-graph-parity.fixture.json";
import {
  decodeBinaryCommitGraphSlice,
  decodeCommitGraphBinary,
  getBinaryRowsSignature,
  getLaneSegmentTable,
  isBinaryCommitGraph,
} from "../binaryGraph";
import { GraphRenderer, type VisualCommitRow } from "../../canvas/GraphRenderer";
import { collectLiveLanes, maxOccupiedLane } from "../../canvas/laneDisplay";
import {
  createGraphStore,
  graphPayloadSignature,
  type CommitGraphPayload,
  type CommitGraphSlice,
} from "../../stores/graphStore";

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(new ArrayBuffer(hex.length / 2));
  for (let i = 0; i < out.length; i++) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function materializeRow(row: VisualCommitRow): VisualCommitRow {
  return {
    id: row.id,
    parent_ids: [...row.parent_ids],
    summary: row.summary,
    author_name: row.author_name,
    author_email: row.author_email,
    timestamp: row.timestamp,
    lane: row.lane,
    color_index: row.color_index,
    active_lanes: [...row.active_lanes],
    active_lane_colors: [...row.active_lane_colors],
    connections: row.connections.map((c) => ({
      from_lane: c.from_lane,
      to_lane: c.to_lane,
      to_row_offset: c.to_row_offset,
      is_merge: c.is_merge,
      color_index: c.color_index,
      is_dangling: c.is_dangling,
    })),
    is_merge: row.is_merge,
    is_root: row.is_root,
    is_mainline: row.is_mainline,
  };
}

function materializePayload(payload: CommitGraphPayload): CommitGraphPayload {
  return {
    rows: payload.rows.map(materializeRow),
    head_id: payload.head_id,
    refs: payload.refs,
    has_more: payload.has_more,
    warnings: payload.warnings,
    notices: payload.notices,
    mainline_id: payload.mainline_id,
    mainline_name: payload.mainline_name,
    graph_token: payload.graph_token,
    unchanged: payload.unchanged,
    window_unchanged: payload.window_unchanged,
  };
}

describe("GPBG binary commit-graph Rust-to-TypeScript wire parity", () => {
  it("decodes multi-branch graph with merges, dangling stubs, and pinned mainline field-for-field", async () => {
    const bytes = hexToBytes(fixture.multi_branch.binary_hex);
    expect(isBinaryCommitGraph(bytes)).toBe(true);
    expect(isBinaryCommitGraph(bytes.buffer)).toBe(true);
    expect(isBinaryCommitGraph(fixture.multi_branch.expected)).toBe(false);

    // Decode from ArrayBuffer
    const decoded = await decodeCommitGraphBinary(bytes.buffer);
    const expected = fixture.multi_branch.expected as CommitGraphPayload;

    expect(materializePayload(decoded)).toEqual(expected);

    // Verify lane-lifecycle segment table and zero-duplication helpers match legacy rows
    const segTable = getLaneSegmentTable(decoded.rows);
    expect(segTable).not.toBeNull();
    expect(segTable!.rowCount).toBe(expected.rows.length);
    expect(maxOccupiedLane(decoded.rows)).toBe(maxOccupiedLane(expected.rows));
    for (let i = 0; i < expected.rows.length; i++) {
      expect(collectLiveLanes(decoded.rows[i])).toEqual(collectLiveLanes(expected.rows[i]));
    }
    expect(getBinaryRowsSignature(decoded.rows)).toMatch(/^gpbg:/);

    // Decode from an unaligned Uint8Array view (byteOffset = 1) to verify DataView fallback
    const unalignedBacking = new Uint8Array(bytes.byteLength + 1);
    unalignedBacking.set(bytes, 1);
    const unalignedView = unalignedBacking.subarray(1);
    expect(unalignedView.byteOffset).toBe(1);
    expect(materializePayload(await decodeCommitGraphBinary(unalignedView))).toEqual(expected);
  });

  it("decodes non-SHA1 IDs, unchanged, and window_unchanged frames field-for-field", async () => {
    for (const key of ["non_sha1", "unchanged", "window_unchanged"] as const) {
      const entry = fixture[key];
      const decoded = await decodeCommitGraphBinary(hexToBytes(entry.binary_hex));
      expect(materializePayload(decoded)).toEqual(entry.expected);
    }
  });

  it("decodes compressed_summaries frames above 64 KiB field-for-field", async () => {
    const entry = fixture.compressed_summaries;
    const expected = entry.expected as CommitGraphPayload;
    const bytes = hexToBytes(entry.binary_hex);
    const headerView = new DataView(bytes.buffer, bytes.byteOffset, 64);
    const flags = headerView.getUint32(8, true);
    const uncompressedLen = headerView.getUint32(44, true);
    const compressedLen = headerView.getUint32(60, true);

    expect(flags & (1 << 8)).not.toBe(0);
    expect(uncompressedLen).toBeGreaterThanOrEqual(65_536);
    expect(compressedLen).toBeGreaterThan(0);
    expect(compressedLen).toBeLessThan(uncompressedLen);

    const decoded = await decodeCommitGraphBinary(bytes.buffer);
    expect(materializePayload(decoded)).toEqual(expected);

    // Unaligned Uint8Array view parity check.
    const unalignedBacking = new Uint8Array(bytes.byteLength + 1);
    unalignedBacking.set(bytes, 1);
    const unaligned = await decodeCommitGraphBinary(unalignedBacking.subarray(1));
    expect(materializePayload(unaligned)).toEqual(expected);
  });

  it("renders identical GraphRenderer pass-through lane segments for binary vs legacy rows", async () => {
    const expected = fixture.multi_branch.expected as CommitGraphPayload;
    const decoded = await decodeCommitGraphBinary(hexToBytes(fixture.multi_branch.binary_hex));

    const captureDrawOps = (rows: VisualCommitRow[]) => {
      const ops: string[] = [];
      const ctx = {
        save: () => {},
        restore: () => {},
        clearRect: () => {},
        beginPath: () => ops.push("beginPath"),
        moveTo: (x: number, y: number) => ops.push(`M:${x.toFixed(1)},${y.toFixed(1)}`),
        lineTo: (x: number, y: number) => ops.push(`L:${x.toFixed(1)},${y.toFixed(1)}`),
        bezierCurveTo: (
          cx1: number,
          cy1: number,
          cx2: number,
          cy2: number,
          x: number,
          y: number,
        ) =>
          ops.push(
            `C:${cx1.toFixed(1)},${cy1.toFixed(1)},${cx2.toFixed(1)},${cy2.toFixed(1)},${x.toFixed(1)},${y.toFixed(1)}`,
          ),
        arc: (x: number, y: number, r: number) => ops.push(`A:${x.toFixed(1)},${y.toFixed(1)},${r.toFixed(1)}`),
        stroke: () => ops.push("stroke"),
        fill: () => ops.push("fill"),
        setLineDash: () => {},
        lineWidth: 0,
        lineCap: "butt",
        lineJoin: "miter",
        strokeStyle: "",
        fillStyle: "",
        globalAlpha: 1,
        imageSmoothingEnabled: false,
        canvas: { height: 600, width: 240 } as HTMLCanvasElement,
      } as unknown as CanvasRenderingContext2D;

      const renderer = new GraphRenderer();
      renderer.render(ctx, rows, 0, rows.length, 0, undefined, expected.head_id);
      return ops;
    };

    const legacyOps = captureDrawOps(expected.rows);
    const binaryOps = captureDrawOps(decoded.rows);
    expect(binaryOps.length).toBeGreaterThan(0);
    // Exact set of drawn primitives matches (segment ordering may differ by column, so compare sorted line segments + total count)
    expect(binaryOps.length).toBe(legacyOps.length);
    expect([...binaryOps].sort()).toEqual([...legacyOps].sort());
  });

  it("integrates with graphStore for binary IPC responses and fast signature deduplication", async () => {
    const multiBytes = hexToBytes(fixture.multi_branch.binary_hex);
    const unchangedBytes = hexToBytes(fixture.unchanged.binary_hex);
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(multiBytes.buffer.slice(0))
      .mockResolvedValueOnce(unchangedBytes.buffer.slice(0));

    const store = createGraphStore({ invoke: invoke as never });
    store.showRepo("/tmp/repo");
    await store.loadGraph("/tmp/repo", "", null, { forceLimit: 100 });

    const expected = fixture.multi_branch.expected as CommitGraphPayload;
    const state1 = get(store);
    expect(state1.rows.length).toBe(expected.rows.length);
    expect(state1.rows[0].id).toBe(expected.rows[0].id);
    expect(state1.headId).toBe(expected.head_id);
    expect(state1.mainlineId).toBe(expected.mainline_id);
    expect(state1.mainlineName).toBe(expected.mainline_name);
    expect(state1.hasMore).toBe(expected.has_more);
    expect(state1.warnings).toEqual(expected.warnings);
    expect(state1.notices).toEqual(expected.notices);

    const sig1 = graphPayloadSignature({
      rows: state1.rows,
      head_id: state1.headId,
      refs: state1.refs,
      has_more: state1.hasMore,
      notices: state1.notices,
      mainline_id: state1.mainlineId,
      mainline_name: state1.mainlineName,
    });
    expect(sig1).toContain("gpbg:");

    // Second call returns unchanged binary frame and preserves existing rows
    await store.loadGraph("/tmp/repo", "", null, { forceLimit: 100 });
    const state2 = get(store);
    expect(state2.rows.length).toBe(expected.rows.length);
    expect(state2.rows[0].id).toBe(expected.rows[0].id);
  });

  it("rejects truncated, corrupt, and invalid compressed GPBG binary buffers", async () => {
    await expect(decodeCommitGraphBinary(new Uint8Array(10))).rejects.toThrow(/too short/i);

    const badMagic = new Uint8Array(64);
    badMagic.set([0x4e, 0x4f, 0x50, 0x45], 0);
    await expect(decodeCommitGraphBinary(badMagic)).rejects.toThrow(/invalid magic/i);

    const bytes = hexToBytes(fixture.multi_branch.binary_hex);
    const badVersion = bytes.slice();
    new DataView(badVersion.buffer).setUint32(4, 99, true);
    await expect(decodeCommitGraphBinary(badVersion)).rejects.toThrow(/unsupported version/i);

    for (const cut of [0, 32, 64, Math.floor(bytes.length / 2), bytes.length - 1]) {
      await expect(decodeCommitGraphBinary(bytes.subarray(0, cut))).rejects.toThrow();
    }

    // Non-zero header[15] without FLAG_COMPRESSED_SUMMARIES must be rejected.
    const strayHeader15 = bytes.slice();
    new DataView(strayHeader15.buffer).setUint32(60, 16, true);
    await expect(decodeCommitGraphBinary(strayHeader15)).rejects.toThrow(
      /compressed_summary_bytes_len/i,
    );

    // FLAG_COMPRESSED_SUMMARIES set with header[15] === 0 for non-empty summaries must be rejected.
    const compressedBytes = hexToBytes(fixture.compressed_summaries.binary_hex);
    const zeroCompressedLen = compressedBytes.slice();
    new DataView(zeroCompressedLen.buffer).setUint32(60, 0, true);
    await expect(decodeCommitGraphBinary(zeroCompressedLen)).rejects.toThrow(
      /compressed_summary_bytes_len/i,
    );

    // Corrupt deflate payload must be rejected.
    const corruptCompressed = compressedBytes.slice();
    const authorBytesOffset = Buffer.from(corruptCompressed).indexOf(
      Buffer.from("Adaada@example.com", "utf-8"),
    );
    expect(authorBytesOffset).toBeGreaterThan(64);
    // 2 authors => (2 * 2 + 1) * 4 = 20 bytes of author_str_offsets precede author_bytes.
    const compressedEnd = authorBytesOffset - 20;
    const compressedLen = new DataView(corruptCompressed.buffer).getUint32(60, true);
    const compressedStart = compressedEnd - compressedLen;
    expect(compressedStart).toBeGreaterThan(64);
    for (let i = compressedStart; i < Math.min(compressedStart + 32, compressedEnd); i++) {
      corruptCompressed[i] ^= 0xff;
    }
    await expect(decodeCommitGraphBinary(corruptCompressed)).rejects.toThrow();

    // Inflated output exceeding header[11] (zip-bomb cap) must be rejected.
    const { deflateRawSync } = await import("node:zlib");
    const bombDeflate = new Uint8Array(deflateRawSync(Buffer.alloc(4096, 0x41)));
    // Replace the uncompressed summary bytes in multi_branch with a deflate stream
    // that expands to 4096 bytes (much larger than multi_branch's summaryBytesLen).
    const multiView = new DataView(bytes.buffer, bytes.byteOffset, 64);
    const multiFlags = multiView.getUint32(8, true);
    const multiSummaryLen = multiView.getUint32(44, true);
    const firstSummary = (fixture.multi_branch.expected as CommitGraphPayload).rows[0].summary;
    const summaryStart = Buffer.from(bytes).indexOf(Buffer.from(firstSummary, "utf-8"));
    expect(summaryStart).toBeGreaterThan(64);
    const origAfterSummary = Math.ceil((summaryStart + multiSummaryLen) / 4) * 4;
    const paddedBombLen = Math.ceil((summaryStart + bombDeflate.byteLength) / 4) * 4 - summaryStart;
    const bombFrame = new Uint8Array(
      summaryStart + paddedBombLen + (bytes.byteLength - origAfterSummary),
    );
    bombFrame.set(bytes.subarray(0, summaryStart), 0);
    bombFrame.set(bombDeflate, summaryStart);
    bombFrame.set(bytes.subarray(origAfterSummary), summaryStart + paddedBombLen);
    const bombView = new DataView(bombFrame.buffer);
    bombView.setUint32(8, multiFlags | (1 << 8), true);
    bombView.setUint32(60, bombDeflate.byteLength, true);
    await expect(decodeCommitGraphBinary(bombFrame)).rejects.toThrow(
      /exceeded expected length|length mismatch/i,
    );
  });

  it("decodes a scrolled GPBG binary CommitGraphSlice field-for-field with a non-null LaneSegmentTable", async () => {
    const entry = fixture.viewport_slice;
    const expected = entry.expected as CommitGraphSlice;
    const bytes = hexToBytes(entry.binary_hex);

    const decoded = await decodeBinaryCommitGraphSlice(bytes.buffer);
    expect({
      ...decoded,
      rows: decoded.rows.map(materializeRow),
    }).toEqual(expected);

    // Segment table must remain attached so GraphRenderer stays on its fast path past row 250.
    const segTable = getLaneSegmentTable(decoded.rows);
    expect(segTable).not.toBeNull();
    expect(segTable!.rowCount).toBe(expected.rows.length);
    expect(segTable!.segmentCount).toBeGreaterThan(0);

    // Unaligned Uint8Array view parity check.
    const unalignedBacking = new Uint8Array(bytes.byteLength + 1);
    unalignedBacking.set(bytes, 1);
    const unaligned = await decodeBinaryCommitGraphSlice(unalignedBacking.subarray(1));
    expect({
      ...unaligned,
      rows: unaligned.rows.map(materializeRow),
    }).toEqual(expected);
    expect(getLaneSegmentTable(unaligned.rows)).not.toBeNull();

    // Verify GraphRenderer produces identical primitives for binary vs legacy slice rows at rowOffset > 0.
    const captureSliceOps = (rows: VisualCommitRow[]) => {
      const ops: string[] = [];
      const ctx = {
        save: () => {},
        restore: () => {},
        clearRect: () => {},
        beginPath: () => ops.push("beginPath"),
        moveTo: (x: number, y: number) => ops.push(`M:${x.toFixed(1)},${y.toFixed(1)}`),
        lineTo: (x: number, y: number) => ops.push(`L:${x.toFixed(1)},${y.toFixed(1)}`),
        bezierCurveTo: (
          cx1: number,
          cy1: number,
          cx2: number,
          cy2: number,
          x: number,
          y: number,
        ) =>
          ops.push(
            `C:${cx1.toFixed(1)},${cy1.toFixed(1)},${cx2.toFixed(1)},${cy2.toFixed(1)},${x.toFixed(1)},${y.toFixed(1)}`,
          ),
        arc: (x: number, y: number, r: number) => ops.push(`A:${x.toFixed(1)},${y.toFixed(1)},${r.toFixed(1)}`),
        stroke: () => ops.push("stroke"),
        fill: () => ops.push("fill"),
        setLineDash: () => {},
        lineWidth: 0,
        lineCap: "butt",
        lineJoin: "miter",
        strokeStyle: "",
        fillStyle: "",
        globalAlpha: 1,
        imageSmoothingEnabled: false,
        canvas: { height: 600, width: 240 } as HTMLCanvasElement,
      } as unknown as CanvasRenderingContext2D;

      const renderer = new GraphRenderer();
      renderer.render(
        ctx,
        rows,
        expected.start_row,
        expected.start_row + rows.length,
        0,
        undefined,
        {
          headCommitId: null,
          rowOffset: expected.start_row,
          crossingEdges: expected.crossing_edges,
        },
      );
      return ops;
    };

    const legacyOps = captureSliceOps(expected.rows);
    const binaryOps = captureSliceOps(decoded.rows);
    expect(binaryOps.length).toBeGreaterThan(0);
    expect(binaryOps.length).toBe(legacyOps.length);
    expect([...binaryOps].sort()).toEqual([...legacyOps].sort());
  });

  it("decodes a GPBG binary CommitGraphSlice carrying bottom-exiting crossing edges field-for-field", async () => {
    const entry = fixture.viewport_slice_bottom_exiting;
    const expected = entry.expected as CommitGraphSlice;
    const bytes = hexToBytes(entry.binary_hex);

    const sliceEnd = expected.start_row + expected.rows.length;
    expect(
      expected.crossing_edges.some(
        (e) =>
          e.child_row >= expected.start_row &&
          e.child_row < sliceEnd &&
          e.target_row >= sliceEnd,
      ),
    ).toBe(true);

    const decoded = await decodeBinaryCommitGraphSlice(bytes.buffer);
    expect({
      ...decoded,
      rows: decoded.rows.map(materializeRow),
    }).toEqual(expected);
  });
});
