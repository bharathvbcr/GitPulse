import { beforeEach, describe, expect, it } from "vitest";
import { prViewedScopeKey, stepUnviewedFile, viewedFilesStore } from "./viewedFiles";
import { buildFileRail } from "./fileRail";

function createMemoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      map.set(key, value);
    },
    removeItem: (key: string) => {
      map.delete(key);
    },
    clear: () => {
      map.clear();
    },
    key: (i: number) => [...map.keys()][i] ?? null,
    get length() {
      return map.size;
    },
  };
}

describe("viewedFilesStore", () => {
  beforeEach(() => {
    Object.defineProperty(globalThis, "localStorage", {
      value: createMemoryStorage(),
      configurable: true,
    });
    viewedFilesStore.reloadForTest();
  });

  it("persists viewed files per repo/commit/diff-key across reloads", () => {
    const scopeA = "/repo/a\u0000commit1\u0000\u00000";
    const scopeB = "/repo/a\u0000commit2\u0000\u00000";

    viewedFilesStore.setViewed(scopeA, "src/a.ts", true);
    viewedFilesStore.setViewed(scopeA, "src/b.ts", true);
    viewedFilesStore.setViewed(scopeB, "src/c.ts", true);

    expect([...viewedFilesStore.getSet(scopeA)]).toEqual(["src/a.ts", "src/b.ts"]);
    expect([...viewedFilesStore.getSet(scopeB)]).toEqual(["src/c.ts"]);

    // Simulate switching tabs / remounting DiffViewer
    viewedFilesStore.reloadForTest();
    expect(viewedFilesStore.getSet(scopeA).has("src/a.ts")).toBe(true);
    expect(viewedFilesStore.getSet(scopeA).has("src/b.ts")).toBe(true);
    expect(viewedFilesStore.getSet(scopeB).has("src/c.ts")).toBe(true);

    viewedFilesStore.setViewed(scopeA, "src/a.ts", false);
    expect([...viewedFilesStore.getSet(scopeA)]).toEqual(["src/b.ts"]);
  });

  it("scopes PR viewed paths by repoPath, number, head_oid, and selectedCommit", () => {
    const allKey = prViewedScopeKey("/repo", 42, "head111", "");
    const commitKey = prViewedScopeKey("/repo", 42, "head111", "abc1234");
    const newHeadKey = prViewedScopeKey("/repo", 42, "head222", "");

    expect(allKey).toBe("pr:/repo:42:head111:all");
    expect(commitKey).toBe("pr:/repo:42:head111:abc1234");
    expect(newHeadKey).toBe("pr:/repo:42:head222:all");

    viewedFilesStore.setViewed(allKey, "src/a.ts", true);
    viewedFilesStore.setViewed(commitKey, "src/b.ts", true);

    expect(viewedFilesStore.getSet(allKey).has("src/a.ts")).toBe(true);
    expect(viewedFilesStore.getSet(allKey).has("src/b.ts")).toBe(false);
    expect(viewedFilesStore.getSet(commitKey).has("src/b.ts")).toBe(true);
    // A new head_oid starts a fresh viewed scope so updated files are not missed.
    expect(viewedFilesStore.getSet(newHeadKey).size).toBe(0);
  });
});

describe("stepUnviewedFile", () => {
  const rail = buildFileRail({
    selectionKind: "commit",
    commitFiles: [
      { path: "a.ts", status_code: "M", additions: 1, deletions: 0 },
      { path: "b.ts", status_code: "M", additions: 1, deletions: 0 },
      { path: "c.ts", status_code: "M", additions: 1, deletions: 0 },
      { path: "d.ts", status_code: "M", additions: 1, deletions: 0 },
    ],
    commitFilesTruncated: false,
    commitFilesTotal: 0,
    statuses: [],
  });

  it("jumps forward and backward skipping viewed files and wrapping around", () => {
    const viewed = new Set(["b.ts", "d.ts"]);
    expect(stepUnviewedFile(rail, "a.ts", false, viewed, 1)?.path).toBe("c.ts");
    expect(stepUnviewedFile(rail, "c.ts", false, viewed, 1)?.path).toBe("a.ts");
    expect(stepUnviewedFile(rail, "c.ts", false, viewed, -1)?.path).toBe("a.ts");
    expect(stepUnviewedFile(rail, "a.ts", false, viewed, -1)?.path).toBe("c.ts");
  });

  it("returns null when all files are viewed or only the current file is unviewed", () => {
    expect(stepUnviewedFile(rail, "a.ts", false, new Set(["a.ts", "b.ts", "c.ts", "d.ts"]), 1)).toBeNull();
    expect(stepUnviewedFile(rail, "a.ts", false, new Set(["b.ts", "c.ts", "d.ts"]), 1)).toBeNull();
  });
});
