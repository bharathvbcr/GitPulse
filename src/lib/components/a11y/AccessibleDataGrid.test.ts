import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import AccessibleDataGrid from "./AccessibleDataGrid.svelte";
import { findFirstEnabledCell, findLastEnabledCell, nextGridCell } from "./gridNav";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "AccessibleDataGrid.svelte"), "utf8");

describe("gridNav 2D roving navigation", () => {
  it("moves along all 4 arrow directions and clamps at grid boundaries", () => {
    expect(nextGridCell({ row: 1, col: 1 }, 3, 4, "ArrowRight")).toEqual({ row: 1, col: 2 });
    expect(nextGridCell({ row: 1, col: 3 }, 3, 4, "ArrowRight")).toBeNull();
    expect(nextGridCell({ row: 1, col: 1 }, 3, 4, "ArrowLeft")).toEqual({ row: 1, col: 0 });
    expect(nextGridCell({ row: 1, col: 0 }, 3, 4, "ArrowLeft")).toBeNull();
    expect(nextGridCell({ row: 1, col: 1 }, 3, 4, "ArrowDown")).toEqual({ row: 2, col: 1 });
    expect(nextGridCell({ row: 2, col: 1 }, 3, 4, "ArrowDown")).toBeNull();
    expect(nextGridCell({ row: 1, col: 1 }, 3, 4, "ArrowUp")).toEqual({ row: 0, col: 1 });
    expect(nextGridCell({ row: 0, col: 1 }, 3, 4, "ArrowUp")).toBeNull();
  });

  it("supports Home, End, Ctrl+Home, and Ctrl+End", () => {
    expect(nextGridCell({ row: 1, col: 2 }, 3, 4, "Home")).toEqual({ row: 1, col: 0 });
    expect(nextGridCell({ row: 1, col: 2 }, 3, 4, "End")).toEqual({ row: 1, col: 3 });
    expect(nextGridCell({ row: 2, col: 3 }, 3, 4, "Home", true)).toEqual({ row: 0, col: 0 });
    expect(nextGridCell({ row: 0, col: 0 }, 3, 4, "End", true)).toEqual({ row: 2, col: 3 });
  });

  it("skips disabled/empty cells and handles all-disabled or empty grids safely", () => {
    const disabled = (r: number, c: number) => (r === 0 && c === 0) || (r === 0 && c === 1) || (r === 1 && c === 1);
    expect(findFirstEnabledCell(2, 3, disabled)).toEqual({ row: 0, col: 2 });
    expect(findLastEnabledCell(2, 3, disabled)).toEqual({ row: 1, col: 2 });
    expect(nextGridCell({ row: 1, col: 0 }, 2, 3, "ArrowRight", false, disabled)).toEqual({ row: 1, col: 2 });
    expect(nextGridCell({ row: 1, col: 2 }, 2, 3, "ArrowLeft", false, disabled)).toEqual({ row: 1, col: 0 });
    expect(nextGridCell({ row: 0, col: 2 }, 2, 3, "Home", false, disabled)).toEqual({ row: 0, col: 2 });
    expect(nextGridCell({ row: 1, col: 2 }, 2, 3, "Home", true, disabled)).toEqual({ row: 0, col: 2 });

    const allDisabled = () => true;
    expect(findFirstEnabledCell(2, 2, allDisabled)).toEqual({ row: 0, col: 0 });
    expect(findLastEnabledCell(2, 2, allDisabled)).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 2, 2, "Home", true, allDisabled)).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 2, 2, "Home", false, allDisabled)).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 2, 2, "End", false, allDisabled)).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 0, 0, "ArrowRight")).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 2, 2, "Tab")).toBeNull();
  });
});

describe("AccessibleDataGrid", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { filename: "AccessibleDataGrid.svelte" });
    const a11yWarnings = warnings.filter((w) => w.code.startsWith("a11y"));
    expect(a11yWarnings).toEqual([]);
  });

  it("enforces grid -> row -> gridcell hierarchy with single Tab-stop roving tabindex and aria-label", () => {
    const rows = [
      [null, { label: "Day 1", count: 3 }],
      [{ label: "Day 2", count: 0 }, { label: "Day 3", count: 5 }],
    ];
    const rowHeader = createRawSnippet<[number]>((getIdx) => ({
      render: () => `Row ${getIdx() + 1}`,
    }));
    const cell = createRawSnippet<[{ label: string; count: number } | null, number, number, boolean]>(
      (getItem) => ({
        render: () => {
          const item = getItem();
          return item ? `<span>${item.count}</span>` : "";
        },
      }),
    );

    const { body } = render(AccessibleDataGrid<{ label: string; count: number } | null>, {
      props: {
        rows,
        ariaLabel: "Activity grid",
        cellLabel: (item) => (item ? `${item.label}: ${item.count} commits` : "No date"),
        isCellDisabled: (item) => item === null,
        rowHeader,
        cell,
      },
    });

    expect(body).toContain('role="grid"');
    expect(body).toContain('aria-label="Activity grid"');
    expect(body).toContain('aria-rowcount="2"');
    expect(body).toContain('aria-colcount="2"');
    expect(body.match(/role="row"/g)).toHaveLength(2);
    expect(body.match(/role="rowheader"/g)).toHaveLength(2);
    expect(body.match(/role="gridcell"/g)).toHaveLength(4);
    expect(body).toContain('aria-label="Day 1: 3 commits"');
    expect(body).toContain('aria-disabled="true"');

    // Single Tab-stop entry: only the first enabled cell (row 0, col 1) has tabindex="0".
    const cells = [...body.matchAll(/<div\b[^>]*role="gridcell"[^>]*>/g)].map((m) => m[0]);
    const tabStops = cells.filter((tag) => tag.includes('tabindex="0"'));
    expect(tabStops).toHaveLength(1);
    expect(tabStops[0]).toContain('data-grid-row="0"');
    expect(tabStops[0]).toContain('data-grid-col="1"');
  });
});
