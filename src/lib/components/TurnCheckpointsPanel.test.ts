import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsPanel pagination and preview contract", () => {
  it("loads older checkpoints with offset, deduplicates by id, and collapses long lists behind ListPreviewToggle", () => {
    expect(source).toContain("listTurnCheckpoints(repoPath, PAGE_SIZE, listData.next_offset)");
    expect(source).toContain("new Set(listData.entries.map((entry) => entry.id))");
    expect(source).toContain("Load older checkpoints");
    expect(source).toContain("<ListPreviewToggle");
    expect(source).toContain("previewSlice(filtered, expanded, LIST_PREVIEW_ROWS)");
    expect(source).not.toContain("Showing {listData.entries.length} of {listData.total} checkpoints.");
  });
});
