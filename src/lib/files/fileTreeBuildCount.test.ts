import { describe, expect, it } from "vitest";
import { extraPathsFromMembership, statusPathKey } from "./fileStatus";
import { buildFileTree, fileTreeBuildCount, flattenFileTree, overlayPathsOnTree } from "./fileTree";

describe("fileTreeBuildCount", () => {
  it("counts every build, valid input or not, and nothing else", () => {
    const before = fileTreeBuildCount();
    buildFileTree(["a/b.ts"]);
    buildFileTree([]);
    buildFileTree(["../escape"]);
    expect(fileTreeBuildCount() - before).toBe(3);
  });

  it("does not increment during repeated status polls with unchanged or changing extra paths", () => {
    const baseFiles = ["src/a.ts", "src/b.ts", "README.md"];
    const listedSet = new Set(baseFiles);

    const beforeBase = fileTreeBuildCount();
    const baseTree = buildFileTree(baseFiles);
    expect(fileTreeBuildCount() - beforeBase).toBe(1);

    const afterBase = fileTreeBuildCount();
    // Simulate repeated status polls: unchanged paths, adding untracked/deleted
    // status-only paths, and removing them again.
    const pollFixtures = [
      [{ path: "src/a.ts" }],
      [{ path: "src/a.ts" }], // unchanged membership
      [{ path: "src/a.ts" }, { path: "agent/new-1.ts" }],
      [{ path: "src/a.ts" }, { path: "agent/new-1.ts" }, { path: "deleted/gone.ts" }],
      [{ path: "src/a.ts" }], // extra paths removed
    ];

    let lastMembership = "";
    let lastExtra: readonly string[] = [];
    let currentTree = baseTree;

    for (const statuses of pollFixtures) {
      const membership = statusPathKey(statuses);
      if (membership !== lastMembership) {
        lastMembership = membership;
        lastExtra = extraPathsFromMembership(membership, listedSet);
        currentTree = overlayPathsOnTree(baseTree, lastExtra);
      }
      const rows = flattenFileTree(currentTree, () => false);
      expect(rows.length).toBeGreaterThanOrEqual(baseFiles.length);
    }

    expect(fileTreeBuildCount()).toBe(afterBase);
    expect(currentTree).toBe(baseTree);
  });
});
