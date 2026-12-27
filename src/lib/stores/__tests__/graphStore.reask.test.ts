// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { IpcError } from "../../ipc/invoke";
import { createGraphStore, type InvokeFn } from "../graphStore";

const TOTAL = 5000;
const REPO = "/r";

const rowAt = (index: number) => ({
  id: `c${index}`,
  parent_ids: index + 1 < TOTAL ? [`c${index + 1}`] : [],
  summary: `commit ${index}`,
  author_name: "Ada",
  author_email: "ada@example.com",
  timestamp: 1_700_000_000 - index * 60,
  lane: 0,
  color_index: 0,
  active_lanes: [0],
  active_lane_colors: [0],
  connections: [],
  is_merge: false,
  is_root: false,
  is_mainline: true,
});

type Reload = "identical" | "unchanged" | "refs only" | "failed" | "new history";
interface SliceCall {
  handle: string;
  start: number;
  count: number;
  land: () => void;
  fail: (err: unknown) => void;
}

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));

/** A loaded graph whose slices, and whose reloads, land only when told to. */
async function openGraph() {
  const slices: SliceCall[] = [];
  const reloads: Array<(kind: Reload, handle?: string) => void> = [];
  let loads = 0;
  const page = (handle: string, headId = "c0") => ({
    rows: Array.from({ length: 250 }, (_, i) => rowAt(i)),
    refs: [],
    head_id: headId,
    has_more: false,
    graph_token: "tok",
    handle,
    total_rows: TOTAL,
    max_lane: 1,
  });
  const invoke = ((cmd: string, args?: Record<string, unknown>, options?: { signal?: AbortSignal }) => {
    if (cmd !== "cmd_get_commit_graph" && cmd !== "cmd_get_commit_graph_slice") {
      return Promise.resolve({ id: "c0", changed_files: [] });
    }
    if (cmd === "cmd_get_commit_graph" && ++loads === 1) return Promise.resolve(page("h1"));
    return new Promise<unknown>((resolve, reject) => {
      options?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), {
        once: true,
      });
      if (cmd === "cmd_get_commit_graph") {
        reloads.push((kind, handle = "h1") => {
          const same = { rows: [], refs: [], head_id: "c0", has_more: false, graph_token: "tok", handle };
          if (kind === "failed") reject(new Error("git timed out"));
          else if (kind === "unchanged") resolve({ ...same, unchanged: true });
          else if (kind === "refs only") resolve({ ...same, window_unchanged: true, graph_token: "tok2" });
          else resolve(page(handle, kind === "identical" ? "c0" : "c9"));
        });
        return;
      }
      const start = Number(args?.startRow);
      const count = Number(args?.count);
      const handle = String(args?.handle);
      slices.push({
        handle,
        start,
        count,
        land: () =>
          resolve({
            handle,
            start_row: start,
            total_rows: TOTAL,
            max_lane: 1,
            rows: Array.from({ length: count }, (_, i) => rowAt(start + i)),
            boundary_active_lanes: [],
            boundary_active_lane_colors: [],
            crossing_edges: [],
          }),
        fail: reject,
      });
    });
  }) as unknown as InvokeFn;
  const store = createGraphStore({ invoke });
  store.showRepo(REPO);
  await store.loadGraph(REPO);
  const shows = (start: number, count: number) => {
    const state = get(store);
    return state.sliceStart <= start && start + count <= state.sliceStart + state.rows.length;
  };
  return { store, slices, reloads, shows };
}

describe("rows asked for when a reload drops their request", () => {
  it.each(["identical", "unchanged", "refs only", "failed"] as const)(
    "asks again once a reload that keeps the rows has settled: %s",
    async (kind) => {
      const { store, slices, reloads, shows } = await openGraph();
      void store.requestViewportRange(1000, 46, REPO);
      const reload = store.loadGraph(REPO);
      expect(slices).toHaveLength(1);
      reloads[0](kind);
      await reload;
      expect(slices).toHaveLength(2);
      slices[1].land();
      await settle();
      expect(shows(1000, 46)).toBe(true);
    },
  );

  it("asks for the rows last looked at, with the handle the reload brought", async () => {
    const { store, slices, reloads, shows } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const reload = store.loadGraph(REPO);
    void store.requestViewportRange(3000, 46, REPO);
    slices.at(-1)!.land();
    await settle();
    void store.requestViewportRange(4500, 46, REPO);
    reloads[0]("identical", "h2");
    await reload;
    expect(slices.at(-1)!.handle).toBe("h2");
    slices.at(-1)!.land();
    await settle();
    expect(shows(4500, 46)).toBe(true);
  });

  it("still asks when a second reload overtakes the first", async () => {
    const { store, slices, reloads, shows } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const first = store.loadGraph(REPO);
    const second = store.loadGraph(REPO);
    reloads[1]("unchanged");
    await Promise.all([first, second]);
    expect(slices).toHaveLength(2);
    slices[1].land();
    await settle();
    expect(shows(1000, 46)).toBe(true);
  });

  it("asks for nothing when the rows on screen are already held", async () => {
    const { store, slices, reloads } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    slices[0].land();
    await settle();
    for (const kind of ["identical", "unchanged", "refs only", "failed"] as const) {
      const reload = store.loadGraph(REPO);
      reloads.at(-1)!(kind);
      await reload;
    }
    expect(slices).toHaveLength(1);
  });

  it("leaves new history to the list, which asks for its own rows", async () => {
    const { store, slices, reloads } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const changed = store.loadGraph(REPO);
    reloads[0]("new history");
    await changed;
    const after = store.loadGraph(REPO);
    reloads[1]("unchanged");
    await after;
    expect(slices).toHaveLength(1);
  });

  it("asks for nothing for a repository that is not on screen", async () => {
    const { store, slices, reloads } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const reload = store.loadGraph(REPO);
    store.showRepo("/other");
    reloads[0]("unchanged");
    await reload;
    expect(slices).toHaveLength(1);
  });

  it("keeps the one retry of a scroll that joins the repeated request", async () => {
    const { store, slices, reloads, shows } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const reload = store.loadGraph(REPO);
    reloads[0]("unchanged");
    await reload;
    void store.requestViewportRange(1003, 46, REPO);
    expect(slices).toHaveLength(2);
    slices[1].fail(new Error("read failed"));
    await settle();
    slices.at(-1)!.land();
    await settle();
    expect(shows(1003, 46)).toBe(true);
  });

  it("opens a new session when the repeated request finds the old one gone", async () => {
    const { store, slices, reloads, shows } = await openGraph();
    void store.requestViewportRange(1000, 46, REPO);
    const reload = store.loadGraph(REPO);
    reloads[0]("failed");
    await reload;
    slices[1].fail(new IpcError("graph_session_evicted", "graph session evicted: h1"));
    await settle();
    reloads[1]("identical", "h2");
    await settle();
    expect(slices.at(-1)!.handle).toBe("h2");
    slices.at(-1)!.land();
    await settle();
    expect(shows(1000, 46)).toBe(true);
  });

  it("stops after one try when the backend keeps losing the session", async () => {
    const { store, slices, reloads } = await openGraph();
    const evicted = () => new IpcError("graph_session_evicted", "graph session evicted: h1");
    void store.requestViewportRange(1000, 46, REPO);
    const reload = store.loadGraph(REPO);
    reloads[0]("failed");
    await reload;
    for (let i = 0; i < 20; i++) {
      slices.at(-1)!.fail(evicted());
      reloads.at(-1)?.(i % 2 === 0 ? "failed" : "identical");
      await settle();
      await settle();
    }
    expect(slices.length).toBeLessThanOrEqual(3);
    expect(reloads.length).toBeLessThanOrEqual(2);
  });
});
