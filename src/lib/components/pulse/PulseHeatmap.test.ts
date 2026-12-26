// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import PulseHeatmap from "./PulseHeatmap.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

describe("PulseHeatmap", () => {
  it("keyboard-activates a day the same way a click does", () => {
    expect(source).toContain("handleDayKey");
    expect(source).toContain('event.key === "Enter"');
  });

  it("is a named grid of seven named rows that costs one Tab stop, on today", () => {
    const now = new Date(2026, 5, 17, 12).getTime(); // a Wednesday
    const { body } = render(PulseHeatmap, { props: { commits: [], now } });
    expect(body).toContain('role="grid" aria-label="Contribution calendar"');
    expect(body.match(/role="row"/g)).toHaveLength(7);
    expect(body.match(/role="rowheader"/g)).toHaveLength(7);
    const cells = body.match(/<div\b[^>]*role="gridcell"[^>]*>/g) ?? [];
    expect(cells).toHaveLength(7 * 53);
    for (const cell of cells) expect(cell).toMatch(/aria-label="\d{4}-\d{2}-\d{2}: 0 commits/);
    const tabStops = cells.filter((cell) => cell.includes('tabindex="0"'));
    expect(tabStops).toHaveLength(1);
    expect(tabStops[0]).toContain('aria-label="2026-06-17:');
  });

  it("compiles without accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "PulseHeatmap.svelte" });
    expect(warnings).toEqual([]);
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
