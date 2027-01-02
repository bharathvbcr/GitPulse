// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const railSource = readFileSync(new URL("./CommitGraphRail.svelte", import.meta.url), "utf8");
const historyGraphSource = readFileSync(new URL("./DiffHistoryGraph.svelte", import.meta.url), "utf8");

describe("CommitGraphRail & DiffHistoryGraph viewport windowing", () => {
  it("wires CommitGraphRail to requestViewportRange and passes rowWindow + slice metadata", () => {
    expect(railSource).toContain("graphStore.requestViewportRange(");
    expect(railSource).toContain("const rowWindow = $derived($graphStore.rowWindow);");
    expect(railSource).toContain("const sliceStart = $derived($graphStore.sliceStart);");
    expect(railSource).toContain("const totalRows = $derived($graphStore.totalRows || rows.length);");
    expect(railSource).toContain("{totalRows}");
    expect(railSource).toContain("{sliceStart}");
    expect(railSource).toContain("{rowWindow}");
    expect(railSource).toContain("onViewportRange={handleViewportRange}");
  });

  it("resolves rows via resolveGraphRowAt and renders loading placeholders in DiffHistoryGraph", () => {
    expect(historyGraphSource).toContain("resolveGraphRowAt");
    expect(historyGraphSource).toContain("onViewportRange(win.start, Math.max(1, win.end - win.start))");
    expect(historyGraphSource).toContain("data-loading-row={index}");
    expect(historyGraphSource).toContain("rowOffset: sliceStart");
    expect(historyGraphSource).toContain("totalRows: effectiveTotal");
  });
});
