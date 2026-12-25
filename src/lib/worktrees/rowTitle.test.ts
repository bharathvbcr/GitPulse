// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { worktreeRowTitle } from "./rowTitle";

describe("worktreeRowTitle", () => {
  it("breaks its lines instead of printing the escape", () => {
    // Written as static attribute text, "\\n" reached the tooltip as two characters.
    expect(worktreeRowTitle({ path: "/w", branch: "fix", dirty_files: 2, scan_note: "partial" })).toBe(
      "/w\nfix · 2 change(s)\npartial",
    );
  });

  it("does not call an unscanned worktree unchanged", () => {
    expect(worktreeRowTitle({ path: "/w", branch: null, dirty_files: null })).toBe(
      "/w\ndetached · not scanned",
    );
  });
});
