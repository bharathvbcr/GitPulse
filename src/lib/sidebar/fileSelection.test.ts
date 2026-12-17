import { describe, expect, it } from "vitest";
import {
  applyRowClick,
  clearSelection,
  emptySelection,
  isPathSelected,
  pruneSelection,
  selectAllInSection,
  selectedPathsForSection,
} from "./fileSelection";

const UNSTAGED = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"];
const STAGED = ["s1.ts", "s2.ts", "s3.ts"];

describe("sidebar fileSelection", () => {
  it("plain click clears multi-select, records the anchor, and requests diff preview", () => {
    let state = selectAllInSection("unstaged", UNSTAGED);
    expect(selectedPathsForSection(state, "unstaged")).toEqual(UNSTAGED);

    const plain = applyRowClick(state, "unstaged", "b.ts", UNSTAGED, {});
    expect(plain.openDiff).toBe(true);
    expect(plain.state.paths).toEqual([]);
    expect(plain.state.anchor).toBe("b.ts");
    expect(isPathSelected(plain.state, "unstaged", "b.ts")).toBe(false);

    // Follow-up Shift+click uses the plain-click anchor for a 2-step range select.
    const range = applyRowClick(plain.state, "unstaged", "d.ts", UNSTAGED, { shiftKey: true });
    expect(range.openDiff).toBe(false);
    expect(range.state.paths).toEqual(["b.ts", "c.ts", "d.ts"]);
    expect(range.state.anchor).toBe("b.ts");
  });

  it("Cmd/Ctrl+click toggles paths on and off without opening the diff", () => {
    let res = applyRowClick(emptySelection(), "unstaged", "a.ts", UNSTAGED, { metaKey: true });
    expect(res.openDiff).toBe(false);
    expect(res.state.paths).toEqual(["a.ts"]);

    res = applyRowClick(res.state, "unstaged", "d.ts", UNSTAGED, { ctrlKey: true });
    expect(res.openDiff).toBe(false);
    expect(res.state.paths).toEqual(["a.ts", "d.ts"]);
    expect(isPathSelected(res.state, "unstaged", "a.ts")).toBe(true);
    expect(isPathSelected(res.state, "unstaged", "d.ts")).toBe(true);

    // Toggle off one item
    res = applyRowClick(res.state, "unstaged", "a.ts", UNSTAGED, { metaKey: true });
    expect(res.state.paths).toEqual(["d.ts"]);

    // Toggle off the last item returns to empty selection
    res = applyRowClick(res.state, "unstaged", "d.ts", UNSTAGED, { ctrlKey: true });
    expect(res.state).toEqual(emptySelection());
  });

  it("Shift+click selects forward and backward ranges and supports Shift+Cmd/Ctrl union", () => {
    const start = applyRowClick(emptySelection(), "unstaged", "d.ts", UNSTAGED, { metaKey: true });
    const backward = applyRowClick(start.state, "unstaged", "b.ts", UNSTAGED, { shiftKey: true });
    expect(backward.state.paths).toEqual(["b.ts", "c.ts", "d.ts"]);
    expect(backward.state.anchor).toBe("d.ts");

    // Pivoting forward from the same anchor replaces the range
    const forward = applyRowClick(backward.state, "unstaged", "e.ts", UNSTAGED, { shiftKey: true });
    expect(forward.state.paths).toEqual(["d.ts", "e.ts"]);

    // Shift+Cmd+click unions a new range into existing paths
    const union = applyRowClick(forward.state, "unstaged", "a.ts", UNSTAGED, {
      shiftKey: true,
      metaKey: true,
    });
    expect(union.state.paths).toEqual(["d.ts", "e.ts", "a.ts", "b.ts", "c.ts"]);
  });

  it("keeps staged and unstaged selections mutually exclusive across sections", () => {
    const unstaged = applyRowClick(emptySelection(), "unstaged", "a.ts", UNSTAGED, {
      metaKey: true,
    }).state;
    expect(selectedPathsForSection(unstaged, "unstaged")).toEqual(["a.ts"]);
    expect(selectedPathsForSection(unstaged, "staged")).toEqual([]);

    const crossedToggle = applyRowClick(unstaged, "staged", "s2.ts", STAGED, {
      ctrlKey: true,
    }).state;
    expect(selectedPathsForSection(crossedToggle, "unstaged")).toEqual([]);
    expect(selectedPathsForSection(crossedToggle, "staged")).toEqual(["s2.ts"]);

    const crossedRange = applyRowClick(crossedToggle, "unstaged", "c.ts", UNSTAGED, {
      shiftKey: true,
    }).state;
    expect(selectedPathsForSection(crossedRange, "staged")).toEqual([]);
    expect(selectedPathsForSection(crossedRange, "unstaged")).toEqual(["c.ts"]);
  });

  it("selectAllInSection and clearSelection manage whole-section selection", () => {
    const all = selectAllInSection("staged", STAGED);
    expect(all.section).toBe("staged");
    expect(all.paths).toEqual(STAGED);
    expect(selectAllInSection("staged", [])).toEqual(emptySelection());
    expect(clearSelection()).toEqual(emptySelection());
  });

  it("prunes stale paths when filtering or status refreshes hide rows and preserves reference when unchanged", () => {
    const state = applyRowClick(
      applyRowClick(emptySelection(), "unstaged", "a.ts", UNSTAGED, { metaKey: true }).state,
      "unstaged",
      "d.ts",
      UNSTAGED,
      { shiftKey: true },
    ).state;
    expect(state.paths).toEqual(["a.ts", "b.ts", "c.ts", "d.ts"]);

    // Unchanged list preserves object identity
    expect(pruneSelection(state, STAGED, UNSTAGED)).toBe(state);

    // Filter hides a.ts (the anchor) and c.ts
    const filtered = pruneSelection(state, STAGED, ["b.ts", "d.ts", "e.ts"]);
    expect(filtered.section).toBe("unstaged");
    expect(filtered.paths).toEqual(["b.ts", "d.ts"]);
    expect(filtered.anchor).toBe("d.ts");

    // Refresh moves remaining files out of unstaged
    const emptied = pruneSelection(filtered, [...STAGED, "b.ts", "d.ts"], ["e.ts"]);
    expect(emptied).toEqual(emptySelection());
  });
});
