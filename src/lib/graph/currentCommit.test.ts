// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  planCommitReconcile,
  resolveCurrentCommitId,
  scrollTopForNewFilter,
  scrollTopForOrderTransition,
  type ReconcileInput,
} from "./currentCommit";

const rows = [{ id: "a" }, { id: "b" }, { id: "c" }];

describe("resolveCurrentCommitId", () => {
  it("fresh open: the repo store names nothing, so the graph's auto-selected commit wins", () => {
    expect(resolveCurrentCommitId(null, "a", rows)).toBe("a");
  });

  it("a filter excluded the clicked commit: the repo id is not in the rows, so the graph id wins", () => {
    expect(resolveCurrentCommitId("gone", "a", rows)).toBe("a");
  });

  it("inspect then mount: a repo id that is in the rows wins over the graph's auto-selection", () => {
    expect(resolveCurrentCommitId("c", "a", rows)).toBe("c");
  });

  it("names nothing when neither store selects a loaded commit", () => {
    expect(resolveCurrentCommitId(null, null, rows)).toBeNull();
    expect(resolveCurrentCommitId("gone", null, [])).toBeNull();
  });
});

describe("scrollTopForNewFilter", () => {
  const many = Array.from({ length: 100 }, (_, i) => ({ id: `c${i}` }));
  const base = { rows: many, rowHeight: 36, viewportHeight: 360 };

  it("returns to the top when the current commit is not in the new rows", () => {
    expect(scrollTopForNewFilter({ ...base, currentId: "gone" })).toBe(0);
    expect(scrollTopForNewFilter({ ...base, currentId: null })).toBe(0);
  });

  it("returns to the top when the current commit is already in the first screenful", () => {
    expect(scrollTopForNewFilter({ ...base, currentId: "c3" })).toBe(0);
  });

  it("brings a surviving current commit below the first screenful into view, centred", () => {
    const top = scrollTopForNewFilter({ ...base, currentId: "c50" });
    // Row 50 starts at 1800 and must lie inside [top, top + viewport).
    expect(top).toBeLessThanOrEqual(50 * 36);
    expect(top + 360).toBeGreaterThanOrEqual(50 * 36 + 36);
    expect(top).toBe(50 * 36 - (360 - 36) / 2);
  });

  it("never scrolls past the end of the list", () => {
    const top = scrollTopForNewFilter({ ...base, currentId: "c99" });
    expect(top).toBe(100 * 36 - 360);
  });

  it("is safe before the viewport is measured or for a degenerate row height", () => {
    expect(scrollTopForNewFilter({ ...base, viewportHeight: 0, currentId: "c5" })).toBe(5 * 36);
    expect(scrollTopForNewFilter({ ...base, rowHeight: 0, currentId: "c5" })).toBe(0);
  });
});

describe("scrollTopForOrderTransition", () => {
  it("keeps the selected commit at the exact same pixel offset when Phase 2 reorders rows", () => {
    const prevRows = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"].map((id) => ({ id }));
    // Phase 2 --topo-order moves `e` from index 4 down to index 8.
    const nextRows = ["a", "x1", "x2", "x3", "x4", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"].map(
      (id) => ({ id }),
    );
    const rowHeight = 36;
    const prevScrollTop = 2 * rowHeight + 12; // row 4 (`e`) sits at 4*36 - (72+12) = 60px from viewport top
    const nextScrollTop = scrollTopForOrderTransition({
      prevRows,
      nextRows,
      anchorId: "e",
      prevScrollTop,
      rowHeight,
      viewportHeight: 200,
    });
    const prevVisualY = 4 * rowHeight - prevScrollTop;
    const nextVisualY = 8 * rowHeight - nextScrollTop;
    expect(nextVisualY).toBe(prevVisualY);
  });

  it("falls back to the top visible row when no commit is selected", () => {
    const prevRows = ["a", "b", "c", "d", "e"].map((id) => ({ id }));
    const nextRows = ["a", "x", "y", "b", "c", "d", "e", "f", "g", "h"].map((id) => ({ id }));
    const nextScrollTop = scrollTopForOrderTransition({
      prevRows,
      nextRows,
      anchorId: null,
      prevScrollTop: 72, // row 2 (`c`) at offset 0
      rowHeight: 36,
      viewportHeight: 144,
    });
    // `c` moved from index 2 to index 4 -> scrollTop shifts from 72 to 144 so `c` stays at top.
    expect(nextScrollTop).toBe(4 * 36);
  });

  it("clamps to [0, maxScroll] when the anchor moves near the top or bottom", () => {
    const prevRows = ["a", "b", "c", "d", "e"].map((id) => ({ id }));
    const nextRows = ["e", "a", "b", "c", "d"].map((id) => ({ id }));
    expect(
      scrollTopForOrderTransition({
        prevRows,
        nextRows,
        anchorId: "e",
        prevScrollTop: 36,
        rowHeight: 36,
        viewportHeight: 108,
      }),
    ).toBe(0);
  });
});

function input(over: Partial<ReconcileInput>): ReconcileInput {
  return {
    repoId: null,
    graphId: null,
    repoInRows: false,
    prev: null,
    foreignSelection: false,
    diff: { loaded: false, pending: false, error: null },
    ...over,
  };
}

describe("planCommitReconcile", () => {
  it("fresh open: the diff follows the graph's auto-selected commit", () => {
    expect(planCommitReconcile(input({ graphId: "a" }))).toEqual({
      selectGraphId: null,
      loadDiffId: "a",
    });
  });

  it("a filter dropping the clicked commit re-reads the diff for the new top row", () => {
    const plan = planCommitReconcile(
      input({
        repoId: "x",
        graphId: "a",
        repoInRows: false,
        prev: { repoId: "x", graphId: "x", repoInRows: true },
        diff: { loaded: true, pending: false, error: null },
      }),
    );
    expect(plan).toEqual({ selectGraphId: null, loadDiffId: "a" });
  });

  it("inspectCommitInHistory: the graph follows the repo id and its unread diff is fetched", () => {
    const plan = planCommitReconcile(
      input({
        repoId: "c",
        graphId: "a",
        repoInRows: true,
        prev: { repoId: null, graphId: "a", repoInRows: false },
      }),
    );
    expect(plan).toEqual({ selectGraphId: "c", loadDiffId: "c" });
  });

  it("does not refetch a diff that is already loaded for the inspected commit", () => {
    const plan = planCommitReconcile(
      input({
        repoId: "a",
        graphId: "a",
        repoInRows: true,
        diff: { loaded: true, pending: false, error: null },
      }),
    );
    expect(plan).toEqual({ selectGraphId: null, loadDiffId: null });
  });

  it("does not re-read the diff of a commit both stores already show outside the rows", () => {
    // A reflog entry the graph does not draw: the click selects it in the
    // graph store and reads its diff into the repo store. The two ids then
    // agree on a commit outside the rows, which must not plan the same read
    // again (it did, once per toggle back to the commit graph).
    const plan = planCommitReconcile(
      input({
        repoId: "orphan",
        graphId: "orphan",
        repoInRows: false,
        prev: null,
        diff: { loaded: true, pending: false, error: null },
      }),
    );
    expect(plan).toEqual({ selectGraphId: null, loadDiffId: null });
  });

  it("plans nothing when no id changed (a watcher refresh republishing the same ids)", () => {
    const seen = { repoId: "x", graphId: "a", repoInRows: false };
    expect(planCommitReconcile(input({ ...seen, prev: seen }))).toEqual({
      selectGraphId: null,
      loadDiffId: null,
    });
  });

  it("a click is not undone: the graph moved on while the repo id is still the old, in-rows one", () => {
    const plan = planCommitReconcile(
      input({
        repoId: "a",
        graphId: "b",
        repoInRows: true,
        prev: { repoId: "a", graphId: "a", repoInRows: true },
        diff: { loaded: true, pending: true, error: null },
      }),
    );
    expect(plan).toEqual({ selectGraphId: null, loadDiffId: null });
  });

  it("never reads a diff while one is pending", () => {
    const plan = planCommitReconcile(
      input({ graphId: "a", diff: { loaded: false, pending: true, error: null } }),
    );
    expect(plan.loadDiffId).toBeNull();
  });

  it("does not re-fire for a commit whose diff read failed (no loop)", () => {
    // A failed read leaves repoId = the target, selectedDiff null and the error set.
    const failed = planCommitReconcile(
      input({
        repoId: "a",
        graphId: "a",
        repoInRows: true,
        prev: null,
        diff: { loaded: false, pending: false, error: "git exploded" },
      }),
    );
    expect(failed.loadDiffId).toBeNull();
    const seen = { repoId: "a", graphId: "a", repoInRows: true };
    const again = planCommitReconcile(
      input({ ...seen, prev: seen, diff: { loaded: false, pending: false, error: "git exploded" } }),
    );
    expect(again).toEqual({ selectGraphId: null, loadDiffId: null });
  });

  it("does nothing without a graph selection", () => {
    expect(planCommitReconcile(input({}))).toEqual({ selectGraphId: null, loadDiffId: null });
  });

  it("does not replace a working-tree file or range selection with a commit diff", () => {
    const plan = planCommitReconcile(input({ graphId: "a", foreignSelection: true }));
    expect(plan.loadDiffId).toBeNull();
  });
});
