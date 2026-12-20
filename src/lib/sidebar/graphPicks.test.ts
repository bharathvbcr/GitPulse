// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createSidebarGraphPicks, type SidebarGraphPickDeps } from "./graphPicks";

function harness(selected: string | null = null) {
  const calls: string[] = [];
  const deps: SidebarGraphPickDeps = {
    selectHistoryCommit: (id) => calls.push(`select ${id}`),
    showDiff: () => calls.push("show diff"),
    selectCompareDiff: async (base, target) => {
      calls.push(`compare ${base}..${target}`);
    },
    previewUncommitted: async () => {
      calls.push("uncommitted");
    },
    selectedCommitId: () => selected,
    revealView: () => calls.push("reveal"),
  };
  return { calls, picks: createSidebarGraphPicks(deps) };
}

describe("sidebar Graph picks", () => {
  it("opens a commit by revealing the view, selecting it everywhere, then bringing its diff forward", () => {
    // The sidebar sits beside every view; selecting alone would change a
    // pane that may not be on screen, or one under an expanded terminal dock.
    const { calls, picks } = harness();
    picks.openCommit("a1b2c3d4");
    expect(calls).toEqual(["reveal", "select a1b2c3d4", "show diff"]);
  });

  it("ignores an empty id rather than selecting nothing and switching views", () => {
    const { calls, picks } = harness();
    picks.openCommit("");
    expect(calls).toEqual([]);
  });

  it("compares through the store's comparison entry, in the order the graph resolved", () => {
    const { calls, picks } = harness();
    picks.compare("b2c3", "a1b2");
    expect(calls).toEqual(["reveal", "compare b2c3..a1b2"]);
  });

  it("leaves a comparison for its target commit, and does nothing with nothing on screen", () => {
    const on = harness("a1b2c3d4");
    on.picks.exitCompare();
    expect(on.calls).toEqual(["reveal", "select a1b2c3d4", "show diff"]);
    const off = harness(null);
    off.picks.exitCompare();
    expect(off.calls).toEqual([]);
  });

  it("shows uncommitted work through the working-tree preview", () => {
    const { calls, picks } = harness();
    picks.pickWorkingTree();
    expect(calls).toEqual(["reveal", "uncommitted"]);
  });
});
