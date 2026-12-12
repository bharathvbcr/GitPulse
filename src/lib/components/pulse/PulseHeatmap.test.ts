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
  it("keyboard-activates a day natively via button click without redundant keydown handlers", () => {
    expect(source).toContain('type="button"');
    expect(source).toContain("onclick={() => handleDayClick(day)}");
    expect(source).not.toContain("handleDayKey");
    expect(source).not.toContain("onkeydown=");
  });

  it("switches between commits and lines changed through the shared segmented control", () => {
    expect(source).toContain('import SettingSegment from "../SettingSegment.svelte"');
    expect(source).toContain('{ value: "count", label: "Commits" }');
    expect(source).toContain('{ value: "churn", label: "Lines changed" }');
  });

  it("keeps empty days visible on the opaque card by stepping up a tone", () => {
    expect(source).toContain('"bg-surfaceHover hover:bg-border/60"');
  });

  it("renders native 24x24px buttons for day cells with aligned 28px week pitch and no gridcell divs", () => {
    const { body } = render(PulseHeatmap, {
      props: {
        commits: [
          {
            id: "a".repeat(40),
            timestamp: Math.floor(Date.UTC(2026, 5, 10, 12, 0, 0) / 1000),
            author_name: "Ada",
            author_email: "ada@example.com",
            summary: "feat: add heatmap",
            additions: 12,
            deletions: 3,
            files_changed: 2,
            is_merge: false,
          },
        ],
        now: Date.UTC(2026, 5, 13, 12, 0, 0),
      },
    });
    expect(body).not.toContain('role="gridcell"');
    expect(body).not.toContain('role="button"');
    expect(body).not.toContain("w-[10.5px]");

    const dayButtons = body.match(/<button\b[^>]*aria-label="\d{4}-\d{2}-\d{2}:[^>]*>/g) ?? [];
    expect(dayButtons.length).toBeGreaterThanOrEqual(365);
    for (const buttonTag of dayButtons) {
      expect(buttonTag).toContain('type="button"');
      expect(buttonTag).toMatch(/class="[^"]*\bw-\[24px\](?=\s|")[^"]*\bh-\[24px\](?=\s|")/);
    }

    expect(source).toContain("const PITCH_PX = CELL_PX + GAP_PX;");
    expect(source).toContain("left: {month.weekIndex * PITCH_PX}px;");
    expect(source).toContain('class="flex gap-[4px] text-micro text-textMuted h-4 relative"');
    expect(source).toContain('{ value: "53w", label: "53 weeks" }');
    expect(source).toContain('{ value: "13w", label: "13 weeks" }');
    expect(body).toContain("Scroll horizontally to view all 53 weeks.");
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
