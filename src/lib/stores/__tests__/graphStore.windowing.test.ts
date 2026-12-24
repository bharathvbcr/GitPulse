// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import fixture from "../../graph/__tests__/fixtures/binary-graph-parity.fixture.json";
import { IpcError } from "../../ipc/invoke";
import { getLaneSegmentTable } from "../../graph/binaryGraph";
import {
  createGraphStore,
  INITIAL_VIEWPORT_ROWS,
  type CommitGraphSlice,
  type CrossingEdge,
  type InvokeFn,
} from "../graphStore";

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(new ArrayBuffer(hex.length / 2));
  for (let i = 0; i < out.length; i++) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

const DETAILS = {
  id: "c0",
  summary: "commit 0",
  changed_files: [],
  total_additions: 0,
  total_deletions: 0,
};

function makeRow(index: number) {
  return {
    id: `c${index}`,
    parent_ids: index + 1 < 5000 ? [`c${index + 1}`] : [],
    summary: `commit ${index}`,
    author_name: "Ada",
    author_email: "ada@example.com",
    timestamp: 1_700_000_000 - index * 60,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [
      {
        from_lane: 0,
        to_lane: 0,
        to_row_offset: 1,
        color_index: 0,
        is_merge: false,
        is_dangling: false,
      },
    ],
    is_merge: false,
    is_root: false,
    is_mainline: true,
  };
}

function makeSlice(
  handle: string,
  startRow: number,
  count: number,
  totalRows: number,
  crossingEdges: CrossingEdge[] = [],
): CommitGraphSlice {
  const end = Math.min(totalRows, startRow + count);
  const rows = [];
  for (let i = startRow; i < end; i++) {
    rows.push(makeRow(i));
  }
  return {
    handle,
    start_row: startRow,
    total_rows: totalRows,
    max_lane: 4,
    rows,
    boundary_active_lanes: [0, 1],
    boundary_active_lane_colors: [0, 1],
    crossing_edges: crossingEdges,
  };
}

describe("graphStore server-side viewport windowing", () => {
  it("stores handle metadata from initial windowed payload and sends viewportRows", async () => {
    const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
          refs: [],
          head_id: "c0",
          has_more: false,
          graph_token: "tok-1",
          handle: "h-1",
          total_rows: 5000,
          max_lane: 4,
        } as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/big");
    await store.loadGraph("/r/big");

    const state = get(store);
    expect(calls[0]?.cmd).toBe("cmd_get_commit_graph");
    expect(calls[0]?.args?.viewportRows).toBe(INITIAL_VIEWPORT_ROWS);
    expect(state.graphHandle).toBe("h-1");
    expect(state.totalRows).toBe(5000);
    expect(state.maxLane).toBe(4);
    expect(state.sliceStart).toBe(0);
    expect(state.rows).toHaveLength(250);
    expect(state.rowWindow.size).toBe(250);
  });

  it("fetches overscan slices on scroll, updates crossingEdges, and bounds rowWindow size", async () => {
    const sliceCalls: Array<{ handle: unknown; startRow: unknown; count: unknown }> = [];
    const crossEdge: CrossingEdge = {
      child_row: 10,
      target_row: 1500,
      from_lane: 1,
      to_lane: 0,
      color_index: 1,
      is_merge: false,
    };

    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
          refs: [],
          head_id: "c0",
          has_more: false,
          graph_token: "tok-1",
          handle: "h-1",
          total_rows: 5000,
          max_lane: 4,
        } as never;
      }
      if (cmd === "cmd_get_commit_graph_slice") {
        sliceCalls.push({
          handle: args?.handle,
          startRow: args?.startRow,
          count: args?.count,
        });
        return makeSlice(
          String(args?.handle),
          Number(args?.startRow),
          Number(args?.count),
          5000,
          [crossEdge],
        ) as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/big");
    await store.loadGraph("/r/big");

    // Request inside the initial [0..250) slice should be a no-op (no IPC).
    await store.requestViewportRange(20, 40, "/r/big");
    expect(sliceCalls).toHaveLength(0);

    // Jump to row 1000..1040 -> should fetch with 64-row overscan and at least INITIAL_VIEWPORT_ROWS.
    await store.requestViewportRange(1000, 40, "/r/big");
    expect(sliceCalls).toHaveLength(1);
    expect(sliceCalls[0]?.handle).toBe("h-1");
    expect(Number(sliceCalls[0]?.startRow)).toBe(1000 - 64);
    expect(Number(sliceCalls[0]?.count)).toBe(INITIAL_VIEWPORT_ROWS);

    const stateAfterJump = get(store);
    expect(stateAfterJump.sliceStart).toBe(936);
    expect(stateAfterJump.crossingEdges).toEqual([crossEdge]);
    expect(stateAfterJump.rows[0]?.id).toBe("c936");

    // Fetch several distant windows and confirm the sparse rowWindow stays bounded <= 1200.
    for (const start of [1500, 2000, 2500, 3000, 3500, 4000, 4500]) {
      await store.requestViewportRange(start, 200, "/r/big");
    }
    expect(get(store).rowWindow.size).toBeLessThanOrEqual(1200);
  });

  it("decodes GPBG binary slices, preserves LaneSegmentTable, and updates rowWindow in place without cloning", async () => {
    const binarySliceBytes = hexToBytes(fixture.viewport_slice.binary_hex);
    const expectedSlice = fixture.viewport_slice.expected as CommitGraphSlice;

    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
          refs: [],
          head_id: "c0",
          has_more: false,
          graph_token: "tok-bin-1",
          handle: "gh-parity-slice",
          total_rows: 5000,
          max_lane: 4,
        } as never;
      }
      if (cmd === "cmd_get_commit_graph_slice") {
        // Return a fresh ArrayBuffer copy of a real Rust-encoded GPBG binary slice on the first scroll,
        // and plain mock slices for distant stress windows to verify bounded eviction without cloning.
        if (Number(args?.startRow) === 1000 - 64) {
          return binarySliceBytes.buffer.slice(0) as never;
        }
        return makeSlice(
          String(args?.handle),
          Number(args?.startRow),
          Number(args?.count),
          5000,
        ) as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/binary-slices");
    await store.loadGraph("/r/binary-slices");

    const initialRowWindow = get(store).rowWindow;
    expect(initialRowWindow.size).toBe(250);

    await store.requestViewportRange(1000, 40, "/r/binary-slices");
    const afterBinarySlice = get(store);
    expect(afterBinarySlice.sliceStart).toBe(expectedSlice.start_row);
    expect(afterBinarySlice.crossingEdges).toEqual(expectedSlice.crossing_edges);
    expect(afterBinarySlice.rows.length).toBe(expectedSlice.rows.length);
    expect(afterBinarySlice.rows[0]?.id).toBe(expectedSlice.rows[0]?.id);
    // Decoded binary slice rows must retain their LaneSegmentTable for GraphRenderer's fast path.
    expect(getLaneSegmentTable(afterBinarySlice.rows)).not.toBeNull();
    // rowWindow must be updated in place, not cloned with `new Map(current.rowWindow)`.
    expect(afterBinarySlice.rowWindow).toBe(initialRowWindow);

    // Confirm bounded eviction <= 1200 still preserves the same Map instance across many slices.
    for (const start of [1500, 2000, 2500, 3000, 3500, 4000, 4500]) {
      await store.requestViewportRange(start, 200, "/r/binary-slices");
      const current = get(store);
      expect(current.rowWindow).toBe(initialRowWindow);
      expect(current.rowWindow.size).toBeLessThanOrEqual(1200);
    }
  });

  it("cancels stale slice requests so out-of-order responses never clobber the latest viewport", async () => {
    const resolvers: Array<(slice: CommitGraphSlice) => void> = [];
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
          refs: [],
          head_id: "c0",
          has_more: false,
          graph_token: "tok-1",
          handle: "h-1",
          total_rows: 5000,
          max_lane: 4,
        } as never;
      }
      if (cmd === "cmd_get_commit_graph_slice") {
        return await new Promise<CommitGraphSlice>((resolve) => {
          resolvers.push(resolve);
        }) as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/big");
    await store.loadGraph("/r/big");

    const first = store.requestViewportRange(800, 40, "/r/big");
    const second = store.requestViewportRange(2400, 40, "/r/big");

    expect(resolvers).toHaveLength(2);
    // Resolve the newer request first, then the stale request.
    resolvers[1]!(makeSlice("h-1", 2336, 168, 5000));
    await second;
    expect(get(store).sliceStart).toBe(2336);

    resolvers[0]!(makeSlice("h-1", 736, 168, 5000));
    await first;
    // Stale response must be ignored because its AbortController was aborted.
    expect(get(store).sliceStart).toBe(2336);
    expect(get(store).rows[0]?.id).toBe("c2336");
  });

  it("transparently re-opens an evicted handle and retries the slice request", async () => {
    let graphCalls = 0;
    const sliceHandles: string[] = [];

    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        graphCalls += 1;
        return {
          rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
          refs: [],
          head_id: "c0",
          has_more: false,
          graph_token: `tok-${graphCalls}`,
          handle: `h-${graphCalls}`,
          total_rows: 5000,
          max_lane: 4,
        } as never;
      }
      if (cmd === "cmd_get_commit_graph_slice") {
        const handle = String(args?.handle);
        sliceHandles.push(handle);
        if (handle === "h-1") {
          // What cmd_get_commit_graph_slice sends: the kind decides, not the text.
          throw new IpcError("graph_session_evicted", "graph session evicted: handle h-1 not found");
        }
        return makeSlice(handle, Number(args?.startRow), Number(args?.count), 5000) as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/big");
    await store.loadGraph("/r/big");
    expect(get(store).graphHandle).toBe("h-1");

    await store.requestViewportRange(1500, 50, "/r/big");

    expect(graphCalls).toBe(2);
    expect(sliceHandles).toEqual(["h-1", "h-2"]);
    expect(get(store).graphHandle).toBe("h-2");
    expect(get(store).sliceStart).toBe(1500 - 64);
    expect(get(store).rows[0]?.id).toBe("c1436");
  });

  it("preserves handle and slice state on unchanged and window_unchanged short-circuits", async () => {
    let graphCalls = 0;
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") {
        graphCalls += 1;
        if (graphCalls === 1) {
          return {
            rows: Array.from({ length: 250 }, (_, i) => makeRow(i)),
            refs: [],
            head_id: "c0",
            has_more: false,
            graph_token: "tok-1",
            handle: "h-1",
            total_rows: 5000,
            max_lane: 4,
          } as never;
        }
        if (graphCalls === 2) {
          return {
            rows: [],
            refs: [],
            head_id: "c0",
            has_more: false,
            graph_token: "tok-1",
            unchanged: true,
          } as never;
        }
        return {
          rows: [],
          refs: [{ name: "main", kind: "local", commit_id: "c0", is_head: true }],
          head_id: "c0",
          has_more: false,
          graph_token: "tok-2",
          window_unchanged: true,
        } as never;
      }
      if (cmd === "cmd_get_commit_details") return DETAILS as never;
      throw new Error(`unexpected cmd: ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/r/big");
    await store.loadGraph("/r/big");
    const initialRows = get(store).rows;

    // unchanged short-circuit
    await store.loadGraph("/r/big");
    expect(get(store).rows).toBe(initialRows);
    expect(get(store).graphHandle).toBe("h-1");
    expect(get(store).totalRows).toBe(5000);
    expect(get(store).maxLane).toBe(4);

    // window_unchanged short-circuit
    await store.loadGraph("/r/big");
    expect(get(store).rows).toBe(initialRows);
    expect(get(store).graphHandle).toBe("h-1");
    expect(get(store).totalRows).toBe(5000);
    expect(get(store).refs).toHaveLength(1);
  });
});
