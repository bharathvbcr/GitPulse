// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { VisualCommitRow } from "../canvas/GraphRenderer";
import CommitContextMenu from "./CommitContextMenu.svelte";

const row: VisualCommitRow = {
  id: "a".repeat(40),
  parent_ids: [],
  summary: "feat: one",
  author_name: "Ada",
  author_email: "ada@example.com",
  timestamp: 1_700_000_000,
  lane: 0,
  color_index: 0,
  active_lanes: [0],
  active_lane_colors: [0],
  connections: [],
  is_merge: false,
  is_root: true,
};

// What choosing an item does is exercised in harness/graph-drag-drop.html, on the mounted menu.
describe("the commit graph's row menu", () => {
  it("offers every fixup mode the composer has, and the archive export", () => {
    const { body } = render(CommitContextMenu, {
      props: { row, anchor: { x: 0, y: 0 }, onClose: () => {} },
    });
    for (const label of [
      "Create fixup! commit",
      "Create fixup=amend! commit",
      "Create fixup=reword! commit",
      "Create squash! commit",
      "Export archive…",
    ]) {
      expect(body).toContain(`<span>${label}</span>`);
    }
  });
});
