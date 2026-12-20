// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  filterStaleBranches,
  formatBackupTimestamp,
  cleanedToast,
  formatBranchAge,
  preselectMerged,
  severityBadge,
} from "./deadbranch";
import type { StaleBranchInfo } from "./types";

function sampleBranch(overrides: Partial<StaleBranchInfo> = {}): StaleBranchInfo {
  const branch: StaleBranchInfo = {
    name: "feature/auth",
    full_ref: "",
    short_name: "feature/auth",
    remote_name: null,
    age_days: 45,
    severity: "moderate",
    is_merged: false,
    merged_by_tree: false,
    upstream_gone: false,
    is_remote: false,
    is_protected: false,
    is_wip: false,
    is_current_or_worktree: false,
    last_commit_sha: "abcdef1234567890",
    last_commit_timestamp: 1700000000,
    last_author: "Developer",
    last_summary: "Add auth login flow",
    ...overrides,
  };
  if (!overrides.full_ref) {
    branch.full_ref = `${branch.is_remote ? "refs/remotes/" : "refs/heads/"}${branch.name}`;
  }
  return branch;
}

describe("deadbranch pre-selection", () => {
  it("pre-selects merged branches and never one whose only signal is a gone upstream", () => {
    const merged = sampleBranch({ name: "merged", is_merged: true });
    const squashed = sampleBranch({
      name: "gone-squash",
      is_merged: true,
      merged_by_tree: true,
      upstream_gone: true,
    });
    const goneAhead = sampleBranch({ name: "gone-ahead", is_merged: false, upstream_gone: true });
    const protectedBranch = sampleBranch({ name: "main", is_merged: true, is_protected: true });
    const inUse = sampleBranch({ name: "wt", is_merged: true, is_current_or_worktree: true });

    expect(
      [...preselectMerged([merged, squashed, goneAhead, protectedBranch, inUse])].sort(),
    ).toEqual(["refs/heads/gone-squash", "refs/heads/merged"]);
  });

  it("keys a local branch and a same-named remote branch apart, by full ref", () => {
    const local = sampleBranch({ name: "feature", is_merged: true });
    const remote = sampleBranch({
      name: "origin/feature",
      short_name: "feature",
      remote_name: "origin",
      is_remote: true,
      is_merged: true,
    });
    expect([...preselectMerged([local, remote])]).toEqual([
      "refs/heads/feature",
      "refs/remotes/origin/feature",
    ]);
    // Selecting only the local row sends exactly the local ref.
    expect([...preselectMerged([local, { ...remote, is_merged: false }])]).toEqual([
      "refs/heads/feature",
    ]);
  });
});

describe("deadbranch clean toast", () => {
  it("counts what was deleted against what was selected", () => {
    expect(cleanedToast(1, 1)).toBe("Cleaned 1 branch.");
    expect(cleanedToast(3, 3)).toBe("Cleaned 3 branches.");
    expect(cleanedToast(2, 5)).toBe("Cleaned 2 of 5 selected branches.");
  });
});

describe("deadbranch frontend helpers", () => {
  it("formats branch ages properly", () => {
    expect(formatBranchAge(0)).toBe("today");
    expect(formatBranchAge(1)).toBe("1 day ago");
    expect(formatBranchAge(15)).toBe("15 days ago");
    expect(formatBranchAge(35)).toBe("1 month ago");
    expect(formatBranchAge(95)).toBe("3 months ago");
    expect(formatBranchAge(400)).toBe("1 year ago");
    expect(formatBranchAge(800)).toBe("2 years ago");
  });

  it("assigns appropriate severity badges", () => {
    const fresh = severityBadge("fresh");
    expect(fresh.label).toBe("Fresh");
    expect(fresh.textClass).toContain("text-ok");

    const moderate = severityBadge("moderate");
    expect(moderate.label).toBe("Moderate");
    expect(moderate.textClass).toContain("text-warn");

    const stale = severityBadge("stale");
    expect(stale.label).toBe("Stale");
    expect(stale.textClass).toContain("text-danger");
  });

  it("formats backup timestamps into human readable string", () => {
    expect(formatBackupTimestamp(0)).toBe("Unknown");
    const ts = 1700000000;
    const formatted = formatBackupTimestamp(ts);
    expect(formatted.length).toBeGreaterThan(5);
  });

  it("filters branches by query, minimum days, mergedOnly, and localOnly", () => {
    const branches: StaleBranchInfo[] = [
      sampleBranch({ name: "feature/old-1", age_days: 10, is_merged: false }),
      sampleBranch({ name: "feature/old-2", age_days: 40, is_merged: true }),
      sampleBranch({ name: "feature/old-3", age_days: 100, is_merged: false }),
      sampleBranch({ name: "origin/remote-1", is_remote: true, age_days: 50, is_merged: true }),
    ];

    // Filter by query
    const queried = filterStaleBranches(branches, "old-2", 0, false, false);
    expect(queried).toHaveLength(1);
    expect(queried[0].name).toBe("feature/old-2");

    // Filter by minimum age
    const aged = filterStaleBranches(branches, "", 30, false, false);
    expect(aged.map((b) => b.name)).toEqual([
      "feature/old-2",
      "feature/old-3",
      "origin/remote-1",
    ]);

    // Filter by mergedOnly
    const merged = filterStaleBranches(branches, "", 0, true, false);
    expect(merged.map((b) => b.name)).toEqual([
      "feature/old-2",
      "origin/remote-1",
    ]);

    // Filter by localOnly
    const local = filterStaleBranches(branches, "", 0, false, true);
    expect(local.map((b) => b.name)).toEqual([
      "feature/old-1",
      "feature/old-2",
      "feature/old-3",
    ]);
  });
});
