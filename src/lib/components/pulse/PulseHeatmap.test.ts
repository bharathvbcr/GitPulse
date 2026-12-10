import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import PulseHeatmap from "./PulseHeatmap.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

describe("PulseHeatmap", () => {
  it("keyboard-activates a day the same way a click does", () => {
    expect(source).toContain('import AccessibleDataGrid from "../a11y/AccessibleDataGrid.svelte"');
    expect(source).toContain("onActivate={(day) => {");
    expect(source).toContain("handleDayClick(day)");
  });

  it("switches between commits and lines changed through the shared segmented control", () => {
    expect(source).toContain('import SettingSegment from "../SettingSegment.svelte"');
    expect(source).toContain('{ value: "count", label: "Commits" }');
    expect(source).toContain('{ value: "churn", label: "Lines changed" }');
  });

  it("keeps empty days visible on the opaque card by stepping up a tone", () => {
    expect(source).toContain('"bg-surfaceHover hover:bg-border/60"');
  });

  it("renders 24x24px day cells with 28px week pitch, owned by the shared grid", () => {
    const { body } = render(PulseHeatmap, {
      props: {
        commits: [
          {
            sha: "a".repeat(40),
            parents: [],
            timestamp: Math.floor(Date.UTC(2026, 5, 10, 12, 0, 0) / 1000),
            author_name: "Ada",
            author_email: "ada@example.com",
            summary: "feat: add heatmap",
            signature: "none",
            additions: 12,
            deletions: 3,
            files_changed: 2,
            is_merge: false,
            is_revert: false,
            co_authors: [],
            binary_files: 0,
          },
        ],
        now: Date.UTC(2026, 5, 13, 12, 0, 0),
      },
    });
    // Day cells are role="gridcell" only inside AccessibleDataGrid's
    // role="grid" -> role="row" structure, never as orphans.
    expect(body).toContain('role="grid"');
    expect(body).toContain('role="row"');
    expect(source).not.toContain('role="gridcell"');
    expect(body).not.toContain("w-[10.5px]");
    expect(body).toContain("w-6 h-6");
    expect(source).toContain("left: {month.weekIndex * 28}px;");
    expect(source).toContain('{ value: "53w", label: "53 weeks" }');
    expect(source).toContain('{ value: "13w", label: "13 weeks" }');
    expect(body).toContain("Scroll horizontally to view all 53 weeks.");
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
