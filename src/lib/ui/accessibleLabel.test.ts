// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { badgedIconLabel } from "./accessibleLabel";

describe("badgedIconLabel", () => {
  it("reads the count after the name, and nothing when there is no badge", () => {
    expect(badgedIconLabel("Inbox", 0, "unread notification")).toBe("Inbox");
    expect(badgedIconLabel("Inbox", 1, "unread notification")).toBe("Inbox, 1 unread notification");
    expect(badgedIconLabel("Archive", 120, "archived task")).toBe("Archive, 120 archived tasks");
  });

  it("names every icon button that draws a count", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const board = readFileSync(new URL("../components/TaskBoard.svelte", import.meta.url), "utf8");
    expect(app).toContain('aria-label={badgedIconLabel("Open Diagnostics", diagnosticErrorCount, "error")}');
    // A count that could not be read is not drawn, so it is not read out either.
    expect(board).toContain('aria-label={badgedIconLabel("Inbox", unreadError ? 0 : unread, "unread notification")}');
    expect(board).toContain('aria-label={badgedIconLabel("Archive", archivedCount, "archived task")}');
  });
});
