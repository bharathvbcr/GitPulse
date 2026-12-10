import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

describe("PulseHeatmap", () => {
  it("renders a semantic HTML table with scoped headers and zero role=gridcell attributes", () => {
    expect(source).toContain("<table");
    expect(source).toContain('<caption class="sr-only">');
    expect(source).toContain("<thead>");
    expect(source).toContain("<tbody>");
    expect(source).toContain('scope="col"');
    expect(source).toContain('scope="row"');
    expect(source).toContain("colspan={month.colSpan}");
    expect(source).not.toContain('role="gridcell"');
  });

  it("uses native buttons with aria-label and focus/blur handlers for active days", () => {
    expect(source).toContain("<button");
    expect(source).toContain('type="button"');
    expect(source).toContain("onclick={() => handleDayClick(day)}");
    expect(source).toContain("onfocus={() => (hoveredDay = day)}");
    expect(source).toContain("onblur={() =>");
    expect(source).toContain("aria-label={formatHeatmapDayLabel(day, true)}");
  });

  it("switches between commits and lines changed through the shared segmented control", () => {
    expect(source).toContain('import SettingSegment from "../SettingSegment.svelte"');
    expect(source).toContain('{ value: "count", label: "Commits" }');
    expect(source).toContain('{ value: "churn", label: "Lines changed" }');
  });

  it("keeps empty days visible on the opaque card by stepping up a tone", () => {
    expect(source).toContain('"bg-surfaceHover hover:bg-border/60"');
  });
});
