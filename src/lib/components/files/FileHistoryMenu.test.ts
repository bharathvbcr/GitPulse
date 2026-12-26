// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import FileHistoryMenu from "./FileHistoryMenu.svelte";

const draw = (props: { repoPath: string | null; path: string; open?: boolean }) => render(FileHistoryMenu, { props }).body;

// What the menu did for each commit is the panel's now: see FileHistoryPanel.test.ts.
describe("FileHistoryMenu", () => {
  it("renders the history toggle button for a file", () => {
    const body = draw({ repoPath: "/r/a", path: "src/app.ts" });
    expect(body).toContain("data-file-history-toggle");
    expect(body).toContain("History");
    expect(body).toContain('aria-pressed="false"');
    expect(body).toMatch(/title="Show the commits that changed app\.ts \([^)]+\)"/);
  });

  it("says when the panel is open, and is off without a repository", () => {
    expect(draw({ repoPath: "/r/a", path: "app.ts", open: true })).toContain('aria-pressed="true"');
    expect(draw({ repoPath: "/r/a", path: "app.ts", open: true })).toContain("Hide the commits");
    expect(draw({ repoPath: null, path: "app.ts" })).toMatch(/<button[^>]*disabled/);
  });
});
