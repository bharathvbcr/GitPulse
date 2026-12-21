// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  applyCommitSelection,
  EMPTY_COMMIT_SELECTION,
  MAX_REPLAY_COMMITS,
  orderedReplayCommitIds,
  pruneCommitSelection,
  type SelectableCommitRow,
} from "./commitSelection";

const rows: SelectableCommitRow[] = [
  { id: "c5-newest" },
  { id: "c4" },
  { id: "supernode-span", supernode: { span_id: "s1", commit_count: 3 } },
  { id: "c3" },
  { id: "c2" },
  { id: "c1-oldest" },
];

describe("commitSelection", () => {
  it("matches backend MAX_REPLAY_COMMITS limit of 200", () => {
    expect(MAX_REPLAY_COMMITS).toBe(200);
  });

  it("plain click selects a single commit and sets the anchor", () => {
    const state = applyCommitSelection(EMPTY_COMMIT_SELECTION, rows, "c4");
    expect([...state.selectedIds]).toEqual(["c4"]);
    expect(state.anchorId).toBe("c4");
  });

  it("Cmd/Ctrl-click toggles commits and seeds from fallbackAnchorId when starting from single selection", () => {
    const seeded = applyCommitSelection(
      EMPTY_COMMIT_SELECTION,
      rows,
      "c2",
      { metaKey: true },
      "c4",
    );
    expect(seeded.selectedIds).toEqual(new Set(["c4", "c2"]));
    expect(seeded.anchorId).toBe("c2");

    const added = applyCommitSelection(seeded, rows, "c5-newest", { ctrlKey: true });
    expect(added.selectedIds).toEqual(new Set(["c4", "c2", "c5-newest"]));

    const removed = applyCommitSelection(added, rows, "c4", { metaKey: true });
    expect(removed.selectedIds).toEqual(new Set(["c2", "c5-newest"]));
  });

  it("Shift-click selects a contiguous range in either direction and excludes supernode rows", () => {
    const start = applyCommitSelection(EMPTY_COMMIT_SELECTION, rows, "c5-newest");
    const downward = applyCommitSelection(start, rows, "c2", { shiftKey: true });
    expect(downward.selectedIds).toEqual(new Set(["c5-newest", "c4", "c3", "c2"]));
    expect(downward.selectedIds.has("supernode-span")).toBe(false);
    expect(downward.anchorId).toBe("c5-newest");

    const reverseAnchor = applyCommitSelection(EMPTY_COMMIT_SELECTION, rows, "c1-oldest");
    const upward = applyCommitSelection(reverseAnchor, rows, "c4", { shiftKey: true });
    expect(upward.selectedIds).toEqual(new Set(["c4", "c3", "c2", "c1-oldest"]));
    expect(upward.selectedIds.has("supernode-span")).toBe(false);
  });

  it("ignores clicks on supernode rows without corrupting existing selection", () => {
    const start = applyCommitSelection(EMPTY_COMMIT_SELECTION, rows, "c4");
    const afterSupernode = applyCommitSelection(start, rows, "supernode-span", {
      metaKey: true,
    });
    expect(afterSupernode).toBe(start);
  });

  it("orders selected commits topological oldest-first and excludes supernodes", () => {
    const selected = new Set(["c5-newest", "supernode-span", "c2", "c4"]);
    expect(orderedReplayCommitIds(rows, selected)).toEqual(["c2", "c4", "c5-newest"]);
  });

  it("prunes stale IDs and anchors after a refresh or filter change", () => {
    const state = {
      selectedIds: new Set(["c4", "gone-commit", "supernode-span"]),
      anchorId: "gone-commit",
    };
    const pruned = pruneCommitSelection(state, rows);
    expect(pruned.selectedIds).toEqual(new Set(["c4"]));
    expect(pruned.anchorId).toBeNull();
  });
});
