// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createGraphStore, type CommitGraphPayload, type InvokeFn } from "./graphStore";
import type { VisualCommitRow } from "../canvas/GraphRenderer";
import { scrollTopForOrderTransition } from "../graph/currentCommit";

function makeRow(id: string, summary = `commit ${id}`): VisualCommitRow {
  return {
    id,
    parent_ids: [],
    summary,
    author_name: "Alice",
    author_email: "alice@example.com",
    timestamp: 1_700_000_000,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: false,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("graphStore two-phase provisional date-order with background topo-order refinement", () => {
  it("renders fast Phase 1 provisional rows, refines to Phase 2 --topo-order, keeps selected row stationary, and never writes commit-graph", async () => {
    const phase1Rows = ["c1", "c2", "c3", "c4", "c5"].map((id) => makeRow(id));
    // Phase 2 --topo-order moves `c3` from index 2 down to index 5.
    const phase2Rows = ["c1", "b1", "b2", "b3", "c2", "c3", "c4", "c5", "c6", "c7"].map((id) =>
      makeRow(id),
    );
    const phase2Deferred = deferred<CommitGraphPayload>();
    const calls: Array<{ cmd: string; args?: Record<string, unknown>; signal?: AbortSignal }> = [];

    const invoke: InvokeFn = (cmd, args, options) => {
      calls.push({ cmd, args, signal: options?.signal });
      if (cmd === "cmd_get_commit_details") {
        return Promise.resolve({
          id: String(args?.commitId ?? "c1"),
          parent_ids: [],
          author_name: "Alice",
          author_email: "alice@example.com",
          author_date: "",
          committer_name: "Alice",
          committer_email: "alice@example.com",
          committer_date: "",
          summary: "",
          body: "",
          co_authors: [],
          changed_files: [],
          total_additions: 0,
          total_deletions: 0,
        }) as never;
      }
      if (cmd === "cmd_get_commit_graph") {
        if (args?.allowProvisional === true) {
          return Promise.resolve({
            rows: phase1Rows,
            head_id: "c1",
            refs: [],
            has_more: true,
            warnings: [],
            notices: [
              "Showing fast date-ordered history while topological order loads (no commit-graph file found).",
            ],
            provisional: true,
            commit_graph_state: "missing",
            total_rows: phase1Rows.length,
          } satisfies CommitGraphPayload) as never;
        }
        return phase2Deferred.promise as never;
      }
      return Promise.resolve(null) as never;
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/linux");
    await store.loadGraph("/repo/linux");

    // Phase 1 landed immediately with provisional rows, and Phase 2 is in flight.
    const duringPhase1 = get(store);
    expect(duringPhase1.isLoading).toBe(false);
    expect(duringPhase1.provisional).toBe(true);
    expect(duringPhase1.refiningTopo).toBe(true);
    expect(duringPhase1.commitGraphState).toBe("missing");
    expect(duringPhase1.rows.map((r) => r.id)).toEqual(["c1", "c2", "c3", "c4", "c5"]);
    expect(duringPhase1.notices.some((n) => n.includes("date-ordered"))).toBe(true);

    // User selects `c3` (index 2) while scrolled to 1 row down before Phase 2 finishes.
    store.selectCommit(phase1Rows[2]);
    expect(get(store).selectedCommit?.id).toBe("c3");
    const rowHeight = 36;
    const scrollBefore = 36; // `c3` at index 2 is 36px below viewport top.
    const visualYBefore = 2 * rowHeight - scrollBefore;

    // Verify Phase 2 was triggered with allowProvisional: false and no write was invoked.
    const graphCalls = calls.filter((c) => c.cmd === "cmd_get_commit_graph");
    expect(graphCalls).toHaveLength(2);
    expect(graphCalls[0].args?.allowProvisional).toBe(true);
    expect(graphCalls[1].args?.allowProvisional).toBe(false);
    expect(calls.some((c) => c.cmd === "cmd_commit_graph_write")).toBe(false);

    // Resolve Phase 2 --topo-order refinement.
    phase2Deferred.resolve({
      rows: phase2Rows,
      head_id: "c1",
      refs: [],
      has_more: false,
      warnings: [],
      notices: [],
      provisional: false,
      total_rows: phase2Rows.length,
    });
    await new Promise((r) => setTimeout(r, 0));

    const afterPhase2 = get(store);
    expect(afterPhase2.provisional).toBe(false);
    expect(afterPhase2.refiningTopo).toBe(false);
    expect(afterPhase2.topoRefinedSeq).toBe(1);
    expect(afterPhase2.rows.map((r) => r.id)).toEqual(phase2Rows.map((r) => r.id));
    // Selected commit stays on `c3`!
    expect(afterPhase2.selectedCommit?.id).toBe("c3");
    // CommitTable's scroll anchor keeps `c3` at the exact same pixel offset (zero jump).
    const scrollAfter = scrollTopForOrderTransition({
      prevRows: phase1Rows,
      nextRows: afterPhase2.rows,
      anchorId: afterPhase2.selectedCommit?.id ?? null,
      prevScrollTop: scrollBefore,
      rowHeight,
      viewportHeight: 200,
      totalRows: afterPhase2.totalRows,
    });
    const nextIndex = afterPhase2.rows.findIndex((r) => r.id === "c3");
    expect(nextIndex).toBe(5);
    expect(nextIndex * rowHeight - scrollAfter).toBe(visualYBefore);
    // Commit-graph was never written unasked.
    expect(calls.some((c) => c.cmd === "cmd_commit_graph_write")).toBe(false);
  });

  it("cancels Phase 2 background walk and discards stale response on tab switch", async () => {
    const phase2Deferred = deferred<CommitGraphPayload>();
    let phase2Signal: AbortSignal | undefined;

    const invoke: InvokeFn = (cmd, args, options) => {
      if (cmd === "cmd_get_commit_graph") {
        if (args?.allowProvisional === true) {
          return Promise.resolve({
            rows: [makeRow("p1")],
            head_id: "p1",
            refs: [],
            has_more: true,
            provisional: true,
            commit_graph_state: "missing",
          } satisfies CommitGraphPayload) as never;
        }
        phase2Signal = options?.signal;
        return phase2Deferred.promise as never;
      }
      return Promise.resolve(null) as never;
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/a");
    await store.loadGraph("/repo/a");
    expect(phase2Signal?.aborted).toBe(false);

    // Switch to another tab while Phase 2 is still running.
    store.showRepo("/repo/b");
    expect(phase2Signal?.aborted).toBe(true);

    // Even if the stale Phase 2 promise resolves late, it is discarded.
    phase2Deferred.resolve({
      rows: [makeRow("stale_topo")],
      head_id: "stale_topo",
      refs: [],
      has_more: false,
      provisional: false,
    });
    await new Promise((r) => setTimeout(r, 0));

    store.showRepo("/repo/a");
    expect(get(store).rows.map((r) => r.id)).toEqual(["p1"]);
    expect(get(store).refiningTopo).toBe(false);
  });

  it("cancels Phase 2 background walk and discards stale response when user edits filter", async () => {
    const phase2Deferred = deferred<CommitGraphPayload>();
    let phase2Signal: AbortSignal | undefined;

    const invoke: InvokeFn = (cmd, args, options) => {
      if (cmd === "cmd_get_commit_graph") {
        if (args?.query === "author:alice") {
          return Promise.resolve({
            rows: [makeRow("filtered_1")],
            head_id: "filtered_1",
            refs: [],
            has_more: false,
            provisional: false,
          } satisfies CommitGraphPayload) as never;
        }
        if (args?.allowProvisional === true) {
          return Promise.resolve({
            rows: [makeRow("p1")],
            head_id: "p1",
            refs: [],
            has_more: true,
            provisional: true,
            commit_graph_state: "stale",
          } satisfies CommitGraphPayload) as never;
        }
        phase2Signal = options?.signal;
        return phase2Deferred.promise as never;
      }
      return Promise.resolve(null) as never;
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/a");
    await store.loadGraph("/repo/a");
    expect(phase2Signal?.aborted).toBe(false);

    // User edits filter during Phase 2.
    await store.loadGraph("/repo/a", "author:alice");
    expect(phase2Signal?.aborted).toBe(true);
    expect(get(store).rows.map((r) => r.id)).toEqual(["filtered_1"]);

    // Late stale Phase 2 resolution must not overwrite filtered rows.
    phase2Deferred.resolve({
      rows: [makeRow("stale_topo")],
      head_id: "stale_topo",
      refs: [],
      has_more: false,
      provisional: false,
    });
    await new Promise((r) => setTimeout(r, 0));

    expect(get(store).rows.map((r) => r.id)).toEqual(["filtered_1"]);
  });

  it("skips Phase 2 completely when the repository has a fresh commit-graph", async () => {
    let graphCallCount = 0;
    const invoke: InvokeFn = (cmd) => {
      if (cmd === "cmd_get_commit_graph") {
        graphCallCount += 1;
        return Promise.resolve({
          rows: [makeRow("c1"), makeRow("c2")],
          head_id: "c1",
          refs: [],
          has_more: false,
          provisional: false,
          commit_graph_state: "present",
        } satisfies CommitGraphPayload) as never;
      }
      return Promise.resolve(null) as never;
    };

    const store = createGraphStore({ invoke });
    store.showRepo("/repo/fresh");
    await store.loadGraph("/repo/fresh");
    await new Promise((r) => setTimeout(r, 0));

    expect(graphCallCount).toBe(1);
    expect(get(store).provisional).toBe(false);
    expect(get(store).refiningTopo).toBe(false);
    expect(get(store).commitGraphState).toBe("present");
  });

  describe("a provisional page whose refinement did not finish", () => {
    /** Phase 1 answers at once, always the same; each Phase 2 waits for the test. */
    function provisionalRepo() {
      const phase2: Array<ReturnType<typeof deferred<CommitGraphPayload>>> = [];
      const phase1: Array<Record<string, unknown> | undefined> = [];
      const invoke: InvokeFn = (cmd, args) => {
        if (cmd !== "cmd_get_commit_graph") return Promise.resolve(null) as never;
        if (args?.allowProvisional === true) {
          phase1.push(args);
          return Promise.resolve({
            rows: [makeRow("p1"), makeRow("p2")],
            head_id: "p1",
            refs: [],
            has_more: true,
            provisional: true,
            commit_graph_state: "missing",
          } satisfies CommitGraphPayload) as never;
        }
        const next = deferred<CommitGraphPayload>();
        phase2.push(next);
        return next.promise as never;
      };
      const store = createGraphStore({ invoke });
      store.showRepo("/repo/a");
      return { store, phase1, phase2 };
    }
    const settle = () => new Promise((r) => setTimeout(r, 0));
    const topo = (): CommitGraphPayload => ({
      rows: [makeRow("p1"), makeRow("t1"), makeRow("p2")],
      head_id: "p1",
      refs: [],
      has_more: false,
      provisional: false,
    });
    const shown = (store: ReturnType<typeof createGraphStore>) => get(store).rows.map((r) => r.id);

    it("is refined by an identical reload that cancelled it", async () => {
      const { store, phase2 } = provisionalRepo();
      await store.loadGraph("/repo/a");
      await store.loadGraph("/repo/a");
      expect(phase2).toHaveLength(2);
      expect(get(store).refiningTopo).toBe(true);
      phase2[1].resolve(topo());
      await settle();
      expect(shown(store)).toEqual(["p1", "t1", "p2"]);
      expect(get(store).provisional).toBe(false);
    });

    it("is refined by the next reload after Phase 2 failed", async () => {
      const { store, phase2 } = provisionalRepo();
      await store.loadGraph("/repo/a");
      phase2[0].reject(new Error("git log timed out"));
      await settle();
      expect(get(store).refiningTopo).toBe(false);
      await store.loadGraph("/repo/a");
      phase2[1].resolve(topo());
      await settle();
      expect(shown(store)).toEqual(["p1", "t1", "p2"]);
    });

    it("is refined on coming back to its tab, with the view it had", async () => {
      const { store, phase1, phase2 } = provisionalRepo();
      await store.loadGraph("/repo/a", "", null, { refScope: "all" });
      store.showRepo("/repo/b");
      store.showRepo("/repo/a");
      // Shown again while that load is still out: it is not asked twice.
      store.showRepo("/repo/a");
      await settle();
      expect(phase1).toHaveLength(2);
      expect(phase1[1]).toEqual(phase1[0]);
      expect(phase2).toHaveLength(2);
      phase2[1].resolve(topo());
      await settle();
      expect(shown(store)).toEqual(["p1", "t1", "p2"]);
      // Settled, so another visit asks for nothing.
      store.showRepo("/repo/b");
      store.showRepo("/repo/a");
      await settle();
      expect(phase1).toHaveLength(2);
    });

    it("no longer says it is refining while the load that cancelled it is out", async () => {
      const { store } = provisionalRepo();
      await store.loadGraph("/repo/a");
      const reload = store.loadGraph("/repo/a");
      expect(get(store).refiningTopo).toBe(false);
      await reload;
    });
  });
});
