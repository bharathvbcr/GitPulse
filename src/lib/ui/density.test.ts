import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { DENSITY_SURFACES, rowHeight, type DensitySurface } from "./density";
import { branchRowHeight } from "../sidebar/metrics";

const read = (path: string) =>
  readFileSync(new URL(`../components/${path}`, import.meta.url), "utf8");

describe("rowHeight", () => {
  it.each(DENSITY_SURFACES)("gives %s a tighter row when compact", (surface) => {
    expect(rowHeight(surface, "compact")).toBeLessThan(rowHeight(surface, "spacious"));
  });

  it.each(DENSITY_SURFACES)("keeps %s tall enough to be legible", (surface) => {
    // Below about 16px monospace text starts clipping descenders.
    expect(rowHeight(surface, "compact")).toBeGreaterThanOrEqual(16);
  });

  it("falls back to spacious rather than returning a NaN height", () => {
    // A NaN row height collapses a virtual list to an empty window, which
    // reads to the user as "this file has no content".
    const bogus = "gigantic" as unknown as "compact";
    for (const surface of DENSITY_SURFACES) {
      expect(Number.isFinite(rowHeight(surface, bogus))).toBe(true);
      expect(rowHeight(surface, bogus)).toBe(rowHeight(surface, "spacious"));
    }
  });

  it("keeps spacious identical to the constants each pane used to hard-code", () => {
    // Turning the setting to Spacious must reproduce today's layout exactly;
    // Compact is the only new geometry this introduces.
    const previous: Record<DensitySurface, number> = {
      diff: 20,
      code: 20,
      fileTree: 26,
      blame: 24,
      coverageFile: 26,
      coverageSource: 24,
    };
    for (const [surface, height] of Object.entries(previous)) {
      expect(rowHeight(surface as DensitySurface, "spacious")).toBe(height);
    }
  });
});

describe("the density setting reaches every fixed-row surface", () => {
  const VIRTUAL_LIST_PANES: Array<[string, string]> = [
    ["DiffViewer.svelte", "ROW_HEIGHT_TOKENS.diff"],
    ["files/CodeViewer.svelte", "ROW_HEIGHT_TOKENS.code"],
    ["files/FileTreePanel.svelte", "ROW_HEIGHT_TOKENS.fileTree"],
    ["BlameViewer.svelte", "ROW_HEIGHT_TOKENS.blame"],
    ["CoverageViewer.svelte", "ROW_HEIGHT_TOKENS.coverageFile"],
    ["Sidebar.svelte", "ROW_HEIGHT_TOKENS.sidebar"],
    ["DiffFileRail.svelte", "ROW_HEIGHT_TOKENS.rail"],
    ["FleetView.svelte", "ROW_HEIGHT_TOKENS.fleet"],
  ];

  const OBSERVER_PANES: Array<[string, string]> = [
    ["BranchList.svelte", "ROW_HEIGHT_TOKENS.branchHeader"],
    ["CommitTable.svelte", "ROW_HEIGHT_TOKENS.commit"],
    ["DiffHistoryGraph.svelte", "ROW_HEIGHT_TOKENS.history"],
  ];

  it.each(VIRTUAL_LIST_PANES)("%s sizes its VirtualList rows from CSS row-height tokens", (file, tokenRef) => {
    const source = read(file);
    expect(source).toContain(tokenRef);
    expect(source).toContain("rowHeightToken=");
  });

  it.each(OBSERVER_PANES)("%s observes CSS row-height tokens via observeTokenHeight", (file, tokenRef) => {
    const source = read(file);
    expect(source).toContain(tokenRef);
    expect(source).toContain("observeTokenHeight(");
  });

  it.each([...VIRTUAL_LIST_PANES, ...OBSERVER_PANES])("%s no longer hard-codes a row height", (file) => {
    const source = read(file);
    expect(source).not.toMatch(/const (?:CHANGE_|FLEET_)?ROW_HEIGHT\s*=\s*\d+;/);
    expect(source).not.toMatch(/rowHeight=\{2[0-9]\}/);
  });

  it("agrees with the sidebar about which direction compact goes", () => {
    // Two owners disagreeing about what one step of density means is how the
    // commit list ended up tighter per step than the branch list.
    expect(branchRowHeight("compact")).toBeLessThan(branchRowHeight("spacious"));
  });
});
