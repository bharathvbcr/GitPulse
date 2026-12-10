import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  CODE_ZOOM_MAX,
  CODE_ZOOM_MIN,
  DENSITY_SURFACES,
  INTERACTIVE_LIST_SURFACES,
  ROW_HEIGHTS_3STEP,
  resolveRowHeight,
  rowHeight,
  rowHeightFor,
  type DensitySurface,
} from "./density";
import { MAX_UI_SCALE, MIN_UI_SCALE } from "./uiScale";
import { branchRowHeight, sidebarRowHeight } from "../sidebar/metrics";
import { GRAPH_DENSITY_CONFIGS, GraphRenderer, resolveGraphDensityConfig } from "../canvas/GraphRenderer";
import { railGraphConfig } from "../diff/historyRail";
import type { Density } from "./appearance/density";

const read = (path: string) =>
  readFileSync(new URL(`../components/${path}`, import.meta.url), "utf8");

const DENSITIES: readonly Density[] = ["compact", "comfortable", "spacious"];

describe("rowHeight (legacy two-step)", () => {
  it.each(DENSITY_SURFACES)("gives %s a tighter row when compact", (surface) => {
    expect(rowHeight(surface, "compact")).toBeLessThan(rowHeight(surface, "spacious"));
  });

  it.each(DENSITY_SURFACES)("keeps %s tall enough to be legible", (surface) => {
    // Below about 16px monospace text starts clipping descenders.
    expect(rowHeight(surface, "compact")).toBeGreaterThanOrEqual(16);
  });

  it.each(INTERACTIVE_LIST_SURFACES)(
    "keeps interactive list surface %s at or above the 24px WCAG 2.2 SC 2.5.8 floor in compact mode",
    (surface) => {
      expect(rowHeight(surface, "compact")).toBeGreaterThanOrEqual(24);
      expect(rowHeightFor(surface, "compact")).toBeGreaterThanOrEqual(24);
    },
  );

  it("falls back to spacious rather than returning a NaN height", () => {
    // A NaN row height collapses a virtual list to an empty window, which
    // reads to the user as "this file has no content".
    const bogus = "gigantic" as unknown as "compact";
    for (const surface of DENSITY_SURFACES) {
      expect(Number.isFinite(rowHeight(surface, bogus))).toBe(true);
      expect(rowHeight(surface, bogus)).toBe(rowHeight(surface, "spacious"));
    }
  });

  it.each(["fileTree", "coverageFile", "diffFileRail"] as const)(
    "enforces the 24px WCAG 2.2 SC 2.5.8 minimum on interactive list surface %s in compact mode",
    (surface) => {
      expect(rowHeight(surface, "compact")).toBeGreaterThanOrEqual(24);
      expect(rowHeightFor(surface, "compact")).toBeGreaterThanOrEqual(24);
    },
  );

  it("keeps comfortable identical to the constants each pane used to hard-code", () => {
    const previous: Record<DensitySurface, number> = {
      diff: 20,
      code: 20,
      fileTree: 26,
      diffFileRail: 26,
      blame: 24,
      coverageFile: 26,
      coverageSource: 24,
      sidebarChange: 30,
      diffHistoryRail: 26,
      fleetRow: 44,
    };
    for (const [surface, height] of Object.entries(previous)) {
      expect(rowHeightFor(surface as DensitySurface, "comfortable")).toBe(height);
    }
  });
  it.each(["fileTree", "coverageFile"] as const)(
    "keeps interactive list surface %s at or above the 24px WCAG 2.2 target floor",
    (surface) => {
      expect(rowHeight(surface, "compact")).toBeGreaterThanOrEqual(24);
      expect(rowHeight(surface, "spacious")).toBeGreaterThanOrEqual(24);
      expect(rowHeightFor(surface, "compact")).toBeGreaterThanOrEqual(24);
      expect(rowHeightFor(surface, "comfortable")).toBeGreaterThanOrEqual(24);
      expect(rowHeightFor(surface, "spacious")).toBeGreaterThanOrEqual(24);
    },
  );
});

describe("ROW_HEIGHTS_3STEP and resolveRowHeight", () => {
  it("covers every fixed-row virtualized surface in DENSITY_SURFACES", () => {
    expect(new Set(DENSITY_SURFACES)).toEqual(
      new Set<DensitySurface>([
        "diff",
        "code",
        "fileTree",
        "blame",
        "coverageFile",
        "coverageSource",
        "sidebarChange",
        "diffFileRail",
        "diffHistoryRail",
        "fleetRow",
      ]),
    );
    expect(Object.keys(ROW_HEIGHTS_3STEP)).toEqual(DENSITY_SURFACES);
  });

  it.each(DENSITY_SURFACES)(
    "produces three strictly increasing heights for %s across compact, comfortable, and spacious",
    (surface) => {
      const compact = resolveRowHeight(surface, "compact", 1);
      const comfortable = resolveRowHeight(surface, "comfortable", 1);
      const spacious = resolveRowHeight(surface, "spacious", 1);
      expect(compact).toBeGreaterThanOrEqual(16);
      expect(compact).toBeLessThan(comfortable);
      expect(comfortable).toBeLessThan(spacious);
    },
  );

  it.each(DENSITY_SURFACES)("scales %s proportionally under css-fallback scale 1.5", (surface) => {
    for (const density of DENSITIES) {
      const base = resolveRowHeight(surface, density, 1);
      const scaled = resolveRowHeight(surface, density, 1.5);
      expect(scaled).toBe(Math.round(base * 1.5));
      expect(scaled).toBeGreaterThan(base);
      expect(Number.isInteger(scaled)).toBe(true);
    }
  });

  it("composes cssScale with optional localZoomPercent for CodeViewer", () => {
    const base = resolveRowHeight("code", "comfortable", 1, 100);
    expect(base).toBe(20);
    expect(resolveRowHeight("code", "comfortable", 1.5, 100)).toBe(30);
    expect(resolveRowHeight("code", "comfortable", 1.5, 120)).toBe(36);
    expect(resolveRowHeight("code", "comfortable", 1, CODE_ZOOM_MIN - 50)).toBe(
      resolveRowHeight("code", "comfortable", 1, CODE_ZOOM_MIN),
    );
    expect(resolveRowHeight("code", "comfortable", 1, CODE_ZOOM_MAX + 50)).toBe(
      resolveRowHeight("code", "comfortable", 1, CODE_ZOOM_MAX),
    );
  });

  it("fails closed to finite positive integers on NaN, Infinity, or out-of-range inputs", () => {
    const hostileScales = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 0, -5, 999];
    const hostileZooms = [undefined, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 0, -100, 9999];
    for (const surface of DENSITY_SURFACES) {
      for (const density of [...DENSITIES, "bogus" as unknown as Density]) {
        for (const scale of hostileScales) {
          for (const zoom of hostileZooms) {
            const h = resolveRowHeight(surface, density, scale, zoom);
            expect(Number.isFinite(h)).toBe(true);
            expect(Number.isInteger(h)).toBe(true);
            expect(h).toBeGreaterThan(0);
          }
        }
      }
    }
    expect(resolveRowHeight("diff", "comfortable", Number.NaN)).toBe(20);
    expect(resolveRowHeight("diff", "comfortable", 0)).toBe(Math.round(20 * MIN_UI_SCALE));
    expect(resolveRowHeight("diff", "comfortable", 10)).toBe(Math.round(20 * MAX_UI_SCALE));
    expect(resolveRowHeight("unknown" as unknown as DensitySurface, "comfortable", 1)).toBeGreaterThan(0);
  });
});

describe("canvas and DOM row height parity", () => {
  it("keeps CommitTable canvas height identical to resolveGraphDensityConfig across all densities and scales", () => {
    const renderer = new GraphRenderer();
    for (const scale of [1, 1.25, 1.5]) {
      const heights = DENSITIES.map((density) => {
        renderer.setGlobalDensity(density, scale);
        const cfg = resolveGraphDensityConfig(density, scale);
        expect(renderer.getConfig().rowHeight).toBe(cfg.rowHeight);
        expect(cfg.rowHeight).toBe(Math.round(GRAPH_DENSITY_CONFIGS[density].rowHeight * scale));
        return cfg.rowHeight;
      });
      expect(heights[0]).toBeLessThan(heights[1]);
      expect(heights[1]).toBeLessThan(heights[2]);
    }
  });

  it("keeps DiffHistoryGraph rail canvas height identical to resolveRowHeight('diffHistoryRail') across all densities and scales", () => {
    const renderer = new GraphRenderer();
    for (const scale of [1, 1.25, 1.5]) {
      const heights = DENSITIES.map((density) => {
        const cfg = railGraphConfig(density, scale);
        renderer.setConfig(cfg);
        const resolved = resolveRowHeight("diffHistoryRail", density, scale);
        expect(cfg.rowHeight).toBe(resolved);
        expect(renderer.getConfig().rowHeight).toBe(resolved);
        return cfg.rowHeight;
      });
      expect(heights[0]).toBeLessThan(heights[1]);
      expect(heights[1]).toBeLessThan(heights[2]);
    }
  });
});

describe("the density and scale settings reach every virtualized surface", () => {
  const RESOLVED_PANES: Array<[string, DensitySurface]> = [
    ["DiffViewer.svelte", "diff"],
    ["files/CodeViewer.svelte", "code"],
    ["files/FileTreePanel.svelte", "fileTree"],
    ["BlameViewer.svelte", "blame"],
    ["CoverageViewer.svelte", "coverageFile"],
    ["CoverageViewer.svelte", "coverageSource"],
    ["Sidebar.svelte", "sidebarChange"],
    ["DiffFileRail.svelte", "diffFileRail"],
    ["FleetView.svelte", "fleetRow"],
  ];

  it.each(RESOLVED_PANES)("%s sizes %s via resolveRowHeight and effectiveCssScale", (file, surface) => {
    const source = read(file);
    expect(source).toContain("resolveRowHeight(");
    expect(source).toContain(`"${surface}"`);
    expect(source).toContain("$effectiveCssScale");
  });

  it.each(RESOLVED_PANES)("%s no longer hard-codes a row height", (file) => {
    const source = read(file);
    expect(source).not.toMatch(/const ROW_HEIGHT = \d+;/);
    expect(source).not.toMatch(/const CHANGE_ROW_HEIGHT = \d+;/);
    expect(source).not.toMatch(/const FLEET_ROW_(?:SPACIOUS|COMPACT) = \d+;/);
    expect(source).not.toMatch(/rowHeight=\{2[0-9]\}/);
  });

  it("wires CommitTable, CommitRow, DiffHistoryGraph, and BranchList to three-step density and effectiveCssScale", () => {
    const commitTable = read("CommitTable.svelte");
    expect(commitTable).toContain("resolveGraphDensityConfig");
    expect(commitTable).toContain("$effectiveCssScale");
    expect(commitTable).toContain("density={$interfaceStore.density}");
    expect(commitTable).toContain("{rowHeight}");

    const commitRow = read("CommitRow.svelte");
    expect(commitRow).toContain('style="height: {resolvedRowHeight}px"');
    expect(commitRow).not.toContain("h-[26px]");

    const historyGraph = read("DiffHistoryGraph.svelte");
    expect(historyGraph).toContain("railGraphConfig");
    expect(historyGraph).toContain("$effectiveCssScale");

    const branchList = read("BranchList.svelte");
    expect(branchList).toContain("$effectiveCssScale");
    expect(branchList).toContain("$interfaceStore.density");
  });

  it("agrees with the sidebar about three-step density ordering", () => {
    expect(branchRowHeight("compact")).toBeLessThan(branchRowHeight("comfortable"));
    expect(branchRowHeight("comfortable")).toBeLessThan(branchRowHeight("spacious"));
    for (const layout of ["one-line", "two-line", "three-line"] as const) {
      expect(sidebarRowHeight("branch", "compact", layout)).toBeLessThan(
        sidebarRowHeight("branch", "comfortable", layout),
      );
      expect(sidebarRowHeight("branch", "comfortable", layout)).toBeLessThan(
        sidebarRowHeight("branch", "spacious", layout),
      );
    }
  });
});
