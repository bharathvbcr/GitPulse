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

    // Jump down to row 1000..1040 -> a wide slice, most of it ahead of the visible rows.
    await store.requestViewportRange(1000, 40, "/r/big");
    expect(sliceCalls).toHaveLength(1);
    expect(sliceCalls[0]?.handle).toBe("h-1");
    expect(Number(sliceCalls[0]?.startRow)).toBe(1000 - 160);
    expect(Number(sliceCalls[0]?.count)).toBe(600);

    const stateAfterJump = get(store);
    expect(stateAfterJump.sliceStart).toBe(840);
    expect(stateAfterJump.crossingEdges).toEqual([crossEdge]);
    expect(stateAfterJump.rows[0]?.id).toBe("c840");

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
        if (Number(args?.startRow) === 1000 - 160) {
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
    expect(get(store).sliceStart).toBe(1500 - 160);
    expect(get(store).rows[0]?.id).toBe("c1340");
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

/** A store over a `total`-row graph whose slice calls the test answers itself. */
async function openWindowed(total = 5000) {
  const slices: Array<{
    start: number;
    count: number;
    handle: string;
    land: (totalRows?: number) => void;
    fail: (error?: Error) => void;
  }> = [];
  const graph = { handle: "h-1", total };
  const invoke: InvokeFn = async (cmd, args) => {
    if (cmd === "cmd_get_commit_graph") {
      return {
        rows: Array.from({ length: Math.min(250, graph.total) }, (_, i) => makeRow(i)),
        refs: [],
        head_id: "c0",
        has_more: false,
        graph_token: `tok-${graph.handle}`,
        handle: graph.handle,
        total_rows: graph.total,
        max_lane: 4,
      } as never;
    }
    if (cmd === "cmd_get_commit_graph_slice") {
      const start = Number(args?.startRow);
      const count = Number(args?.count);
      const handle = String(args?.handle);
      return (await new Promise<CommitGraphSlice>((resolve, reject) => {
        slices.push({
          start,
          count,
          handle,
          land: (totalRows = graph.total) => resolve(makeSlice(handle, start, count, totalRows)),
          fail: (error = new Error("read failed")) => reject(error),
        });
      })) as never;
    }
    if (cmd === "cmd_get_commit_details") return DETAILS as never;
    throw new Error(`unexpected cmd: ${cmd}`);
  };
  const failures: string[] = [];
  const store = createGraphStore({
    invoke,
    diagnostics: { warn: (source: string, detail: unknown) => void (source === "graph-slice" && failures.push(String(detail))) },
  });
  store.showRepo("/r");
  await store.loadGraph("/r");
  // Not a timer: Windows rounds one up to its clock tick, and a test here settles thousands of times.
  const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
  /** Whether every visible row is in the slice the table draws from. */
  const shows = (start: number, count: number) => {
    const s = get(store);
    const end = Math.min(s.totalRows, start + count);
    return start >= s.sliceStart && end <= s.sliceStart + s.rows.length && s.rows[start - s.sliceStart]?.id === `c${start}`;
  };
  return { store, slices, graph, settle, shows, failures };
}

describe("graphStore slice requests over a scroll", () => {
  const VISIBLE = 46;

  it("asks for a handful of slices over a thousand one-row steps, and always holds the visible rows", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    let landed = 0;
    const step = async (row: number) => {
      void store.requestViewportRange(row, VISIBLE, "/r");
      while (landed < slices.length) slices[landed++]!.land();
      await settle();
      expect(shows(row, VISIBLE)).toBe(true);
    };
    for (let row = 0; row < 1000; row++) await step(row);
    // 1,000 rows at 330 or so per slice, less the 250 the load itself brought.
    expect(slices.length).toBeLessThanOrEqual(4);
    const down = slices.length;
    for (let row = 999; row >= 0; row--) await step(row);
    expect(slices.length - down).toBeLessThanOrEqual(4);
  });

  it("never shows a missing row while slices take several scroll steps to arrive", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    const LATENCY_STEPS = 4;
    const due: Array<{ at: number; land: () => void }> = [];
    let seen = 0;
    let missing = 0;
    let at = 0;
    for (let row = 0; row < 2000; row += 5, at++) {
      void store.requestViewportRange(row, VISIBLE, "/r");
      while (seen < slices.length) due.push({ at: at + LATENCY_STEPS, land: slices[seen++]!.land });
      while (due[0] && due[0].at <= at) due.shift()!.land();
      await settle();
      if (!shows(row, VISIBLE)) missing++;
    }
    expect(missing).toBe(0);
    expect(slices.length).toBeLessThanOrEqual(8);
  });

  it("keeps a request that covers the rows scrolled to, and drops one that no longer does", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    void store.requestViewportRange(1000, VISIBLE, "/r");
    void store.requestViewportRange(1050, VISIBLE, "/r");
    expect(slices).toHaveLength(1);
    // Back among rows already held: the far slice must not land on top of them.
    void store.requestViewportRange(20, VISIBLE, "/r");
    expect(slices).toHaveLength(1);
    slices[0]!.land();
    await settle();
    expect(shows(20, VISIBLE)).toBe(true);
  });

  it("asks again for the rows last scrolled to when the request covering them fails", async () => {
    const { store, slices, settle, shows, failures } = await openWindowed();
    void store.requestViewportRange(1000, VISIBLE, "/r");
    void store.requestViewportRange(1100, VISIBLE, "/r");
    slices[0]!.fail();
    await settle();
    expect(failures).toHaveLength(1);
    expect(slices).toHaveLength(2);
    slices[1]!.land();
    await settle();
    expect(shows(1100, VISIBLE)).toBe(true);
  });

  it("stops after a second failure, and the next step asks afresh", async () => {
    const { store, slices, settle, shows, failures } = await openWindowed();
    void store.requestViewportRange(1000, VISIBLE, "/r");
    slices[0]!.fail();
    await settle();
    slices[1]!.fail();
    await settle();
    expect(slices).toHaveLength(2);
    expect(failures).toHaveLength(2);
    void store.requestViewportRange(1001, VISIBLE, "/r");
    expect(slices).toHaveLength(3);
    slices[2]!.land();
    await settle();
    expect(shows(1001, VISIBLE)).toBe(true);
  });

  it("asks again after a reload drops the request covering the visible rows", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    void store.requestViewportRange(1000, VISIBLE, "/r");
    await store.loadGraph("/r");
    void store.requestViewportRange(1000, VISIBLE, "/r");
    expect(slices).toHaveLength(2);
    slices[1]!.land();
    await settle();
    expect(shows(1000, VISIBLE)).toBe(true);
  });

  it("does not draw a slice of a graph that a reload replaced", async () => {
    const { store, slices, graph, settle } = await openWindowed();
    graph.handle = "h-2";
    const load = store.loadGraph("/r");
    // Sent while the reload is still out, so it names the old session.
    void store.requestViewportRange(1000, VISIBLE, "/r");
    await load;
    // Once settled, the reload asks the new session for the same rows itself.
    expect(slices.map((s) => s.handle)).toEqual(["h-1", "h-2"]);
    slices[0]!.land();
    await settle();
    expect(get(store).graphHandle).toBe("h-2");
    expect(get(store).sliceStart).toBe(0);
  });

  it("asks the new session even while a request to the replaced one covers the rows", async () => {
    const { store, slices, graph, settle, shows } = await openWindowed();
    graph.handle = "h-2";
    const load = store.loadGraph("/r");
    void store.requestViewportRange(1000, VISIBLE, "/r");
    await load;
    void store.requestViewportRange(1000, VISIBLE, "/r");
    expect(slices.map((s) => s.handle)).toEqual(["h-1", "h-2"]);
    slices[1]!.land();
    await settle();
    expect(shows(1000, VISIBLE)).toBe(true);
  });

  it("puts the slice ahead of the reader both ways, and a turn alone costs nothing", async () => {
    const { store, slices, settle } = await openWindowed();
    const ask = async (row: number) => {
      const before = slices.length;
      void store.requestViewportRange(row, VISIBLE, "/r");
      const fresh = slices[before];
      fresh?.land();
      await settle();
      return fresh ? { start: fresh.start, end: fresh.start + fresh.count } : null;
    };
    expect(await ask(2000)).toEqual({ start: 1840, end: 2440 });
    for (let row = 1999; row >= 1904; row--) expect(await ask(row)).toBeNull();
    // 64 rows left above: the next slice reaches up, not down.
    expect(await ask(1903)).toEqual({ start: 1903 + VISIBLE + 160 - 600, end: 1903 + VISIBLE + 160 });
    for (let row = 1904; row <= 1990; row++) expect(await ask(row)).toBeNull();
  });

  it("holds still at both ends of the graph and asks for no row outside it", async () => {
    const { store, slices, settle, shows } = await openWindowed(700);
    void store.requestViewportRange(680, VISIBLE, "/r");
    expect(slices).toMatchObject([{ start: 100, count: 600 }]);
    slices[0]!.land();
    await settle();
    expect(shows(680, VISIBLE)).toBe(true);
    void store.requestViewportRange(690, VISIBLE, "/r");
    expect(slices).toHaveLength(1);
    void store.requestViewportRange(0, VISIBLE, "/r");
    expect(slices[1]).toMatchObject({ start: 0, count: 600 });
    slices[1]!.land();
    await settle();
    void store.requestViewportRange(0, VISIBLE, "/r");
    expect(slices).toHaveLength(2);
  });

  it("takes the new total when the graph turns out shorter, and moves back onto it", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    void store.requestViewportRange(3000, VISIBLE, "/r");
    slices[0]!.land(1200);
    await settle();
    expect(get(store).totalRows).toBe(1200);
    void store.requestViewportRange(3000, VISIBLE, "/r");
    expect(slices[1]).toMatchObject({ start: 600, count: 600 });
    slices[1]!.land(1200);
    await settle();
    expect(shows(1199, VISIBLE)).toBe(true);
  });

  it("covers a viewport taller than a slice", async () => {
    const { store, slices, settle, shows } = await openWindowed();
    void store.requestViewportRange(1000, 700, "/r");
    slices[0]!.land();
    await settle();
    expect(shows(1000, 700)).toBe(true);
    void store.requestViewportRange(1000, 700, "/r");
    expect(slices).toHaveLength(1);
  });
});
