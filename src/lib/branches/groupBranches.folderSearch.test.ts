// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { filterBranchSections, groupBranches } from "./groupBranches";
import type { BranchFolder, BranchInfo } from "./types";

const DAY = 24 * 60 * 60;
const NOW = 1_000 * DAY;

function branch(name: string, daysAgo: number): BranchInfo {
  return {
    name,
    is_current: false,
    is_remote: false,
    tip_commit_id: `tip-${name}`,
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: NOW - daysAgo * DAY,
    last_author: "Ada",
    last_summary: "work",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
  };
}

const names = (folder: BranchFolder): string[] => [
  ...folder.branches.map((entry) => entry.name),
  ...folder.folders.flatMap(names),
];

describe("a search that names a folder, on a tab that narrows by age", () => {
  const sections = groupBranches([
    branch("team/fresh", 1),
    branch("team/old", 200),
    branch("team/api/fresh", 2),
    branch("team/api/old", 300),
    branch("team/attic/old", 400),
    branch("other/fresh", 1),
  ]);
  const found = (tab: "all" | "active" | "stale", query = "team") =>
    filterBranchSections(sections, query, tab, NOW).flatMap((section) => [
      ...section.branches.map((entry) => entry.name),
      ...section.folders.flatMap(names),
    ]);

  it("lists the folder's branches of that age, at any depth, and no other folder", () => {
    expect(found("active").sort()).toEqual(["team/api/fresh", "team/fresh"]);
    expect(found("stale").sort()).toEqual(["team/api/old", "team/attic/old", "team/old"]);
    expect(found("all")).toHaveLength(5);
  });

  it("drops a folder in which nothing is left, and counts only what is shown", () => {
    const [local] = filterBranchSections(sections, "team", "active", NOW);
    expect(local.folders).toHaveLength(1);
    expect(local.folders[0].folders.map((folder) => folder.label)).toEqual(["api"]);
    expect(local.branchCount).toBe(2);
    expect(filterBranchSections(sections, "attic", "active", NOW)).toEqual([]);
  });
});
