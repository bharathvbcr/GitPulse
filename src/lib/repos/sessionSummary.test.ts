import { describe, expect, it } from "vitest";
import type { BranchInfo } from "../branches/types";
import {
  EMPTY_SESSION_SUMMARY,
  sessionSummariesEqual,
  summarizeBranchSync,
  summarizeStatuses,
} from "./sessionSummary";
import type { FileStatus } from "./storeTypes";

describe("sessionSummary", () => {
  it("summarizes statuses in one pass including unique paths, churn, and partial floors", () => {
    const statuses: FileStatus[] = [
      {
        path: "src/a.ts",
        status_code: "MM",
        is_staged: true,
        is_conflicted: false,
        additions: 10,
        deletions: 2,
      },
      {
        path: "src/a.ts",
        status_code: "M ",
        is_staged: false,
        is_conflicted: false,
        additions: 4,
        deletions: 1,
      },
      {
        path: "src/conflict.ts",
        status_code: "UU",
        is_staged: false,
        is_conflicted: true,
        additions: 0,
        deletions: 0,
        warnings: ["unparseable numstat"],
      },
    ];

    expect(summarizeStatuses(statuses)).toEqual({
      isDirty: true,
      changedCount: 2,
      conflictedCount: 1,
      stagedCount: 1,
      additions: 14,
      deletions: 3,
      churnPartial: true,
    });
  });

  it("treats staged-only clean worktree as not dirty while retaining changedCount and stagedCount", () => {
    const statuses: FileStatus[] = [
      {
        path: "src/staged.ts",
        status_code: "M ",
        is_staged: true,
        is_conflicted: false,
        additions: 3,
        deletions: 1,
      },
    ];

    expect(summarizeStatuses(statuses)).toMatchObject({
      isDirty: false,
      changedCount: 1,
      stagedCount: 1,
      conflictedCount: 0,
    });
  });

  it("extracts ahead/behind counts for the current branch or null when absent", () => {
    const branches = [
      { name: "main", is_current: false, ahead_count: 0, behind_count: 0 },
      { name: "feat", is_current: true, ahead_count: 4, behind_count: 2 },
    ] as BranchInfo[];

    expect(summarizeBranchSync(branches, "feat")).toEqual({ ahead: 4, behind: 2 });
    expect(summarizeBranchSync([], "feat")).toBeNull();
  });

  it("compares SessionSummary values by field including sync", () => {
    const a = { ...EMPTY_SESSION_SUMMARY, isDirty: true, changedCount: 2, sync: { ahead: 1, behind: 0 } };
    const b = { ...EMPTY_SESSION_SUMMARY, isDirty: true, changedCount: 2, sync: { ahead: 1, behind: 0 } };
    const c = { ...EMPTY_SESSION_SUMMARY, isDirty: true, changedCount: 2, sync: { ahead: 2, behind: 0 } };
    const d = { ...EMPTY_SESSION_SUMMARY, isDirty: true, changedCount: 2, sync: null };

    expect(sessionSummariesEqual(a, b)).toBe(true);
    expect(sessionSummariesEqual(a, c)).toBe(false);
    expect(sessionSummariesEqual(a, d)).toBe(false);
  });
});
