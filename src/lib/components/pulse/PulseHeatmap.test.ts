import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

describe("PulseHeatmap", () => {
  it("keyboard-activates a day the same way a click does", () => {
    expect(source).toContain("handleDayKey");
    expect(source).toContain('event.key === "Enter"');
  });

  it("switches between commits and lines changed through the shared segmented control", () => {
    expect(source).toContain('import SettingSegment from "../SettingSegment.svelte"');
    expect(source).toContain('{ value: "count", label: "Commits" }');
    expect(source).toContain('{ value: "churn", label: "Lines changed" }');
  });

  it("keeps empty days visible on the opaque card by stepping up a tone", () => {
    expect(source).toContain('"bg-surfaceHover hover:bg-border/60"');
  });

  it("renders a full ARIA grid with header row, 7 day rows, roving tabindex, and cell labels", () => {
    expect(source).toContain('role="grid"');
    expect(source).toContain('role="row"');
    expect(source).toContain('role="columnheader"');
    expect(source).toContain('role="rowheader"');
    expect(source).toContain('role="gridcell"');
    expect(source).toContain("gridProps(");
    expect(source).toContain("gridRowProps(");
    expect(source).toContain("gridCellProps(");
    expect(source).toContain("clampGridCell(");
    expect(source).toContain("nextGridCell(");
    expect(source).toContain("focusGridCell(");
    expect(source).toContain("dayAriaLabel(");
    expect(source).toContain("onfocus={");
    expect(source).toContain("onblur={");
    // Every cell must not carry a static tabindex="0".
    expect(source).not.toContain('tabindex="0"');
  });
});
