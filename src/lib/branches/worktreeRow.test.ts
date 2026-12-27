// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { existingBranches, worktreeRowTitle } from "./worktreeRow";

describe("the branches a new worktree can check out", () => {
  it("offers local branches only, and names the worktree that holds one", () => {
    expect(
      existingBranches(
        [
          { name: "main", is_remote: false },
          { name: "feature", is_remote: false },
          { name: "origin/feature", is_remote: true },
        ],
        [{ name: "repo", branch: "main" }, { name: "scratch", branch: null }],
      ),
    ).toEqual([
      { name: "feature", heldBy: null },
      { name: "main", heldBy: "repo" },
    ]);
  });
});

describe("a worktree row's title", () => {
  const row = { path: "/work/a", branch: "a", dirty_files: 2, is_locked: false, is_prunable: false };

  it("reads as before for a worktree that is neither locked nor prunable", () => {
    expect(worktreeRowTitle(row)).toBe("/work/a\na · 2 change(s)");
    expect(worktreeRowTitle({ ...row, scan_note: "no diff" })).toBe("/work/a\na · 2 change(s)\nno diff");
    expect(worktreeRowTitle({ ...row, branch: null, dirty_files: null })).toBe("/work/a\ndetached · not scanned");
    expect(worktreeRowTitle({ ...row, dirty_files: null, scan_note: "past the limit" })).toBe("/work/a\na · past the limit");
  });

  it("says why it is locked or can be pruned, when there is a reason", () => {
    expect(worktreeRowTitle({ ...row, is_locked: true, lock_reason: "held by an agent" })).toMatch(/\nLocked: held by an agent$/);
    expect(worktreeRowTitle({ ...row, is_locked: true })).toMatch(/\nLocked$/);
    expect(worktreeRowTitle({ ...row, is_prunable: true, prunable_reason: "its folder is gone" })).toMatch(/\nCan be pruned: its folder is gone$/);
  });

  it("breaks its lines instead of printing the escape", () => {
    // Written as static attribute text, "\\n" reached the tooltip as two characters.
    expect(worktreeRowTitle({ ...row, path: "/w", branch: "fix", scan_note: "partial" })).toBe("/w\nfix · 2 change(s)\npartial");
  });

  it("does not call an unscanned worktree unchanged", () => {
    expect(worktreeRowTitle({ ...row, path: "/w", branch: null, dirty_files: null })).toBe("/w\ndetached · not scanned");
  });
});
