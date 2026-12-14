import { beforeEach, describe, expect, it } from "vitest";
import { stepUnviewedFile, viewedFilesStore } from "./viewedFiles";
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

  it("isolates range scopes from working-tree scopes and from other ranges", () => {
    const worktreeScope = "/repo/a\u0000file\u0000\u0000\u0000\u0000\u00000";
    const rangeScopeA = "/repo/a\u0000range\u0000\u0000\u0000main\u0000feat/auth\u00000";
    const rangeScopeB = "/repo/a\u0000range\u0000\u0000\u0000main\u0000feat/other\u00000";

    viewedFilesStore.setViewed(rangeScopeA, "src/auth.ts", true);
    expect(viewedFilesStore.getSet(rangeScopeA).has("src/auth.ts")).toBe(true);
    expect(viewedFilesStore.getSet(worktreeScope).has("src/auth.ts")).toBe(false);
    expect(viewedFilesStore.getSet(rangeScopeB).has("src/auth.ts")).toBe(false);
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

  it("steps across unviewed files in a range rail", () => {
    const rangeRail = buildFileRail({
      selectionKind: "range",
      commitFiles: [
        { path: "a.ts", status_code: "M", additions: 1, deletions: 0 },
        { path: "b.ts", status_code: "A", additions: 5, deletions: 0 },
        { path: "c.ts", status_code: "M", additions: 2, deletions: 1 },
      ],
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [],
    });
    const viewed = new Set(["b.ts"]);
    expect(stepUnviewedFile(rangeRail, "a.ts", false, viewed, 1)?.path).toBe("c.ts");
    expect(stepUnviewedFile(rangeRail, "c.ts", false, viewed, -1)?.path).toBe("a.ts");
  });

  it("returns null when all files are viewed or only the current file is unviewed", () => {
    expect(stepUnviewedFile(rail, "a.ts", false, new Set(["a.ts", "b.ts", "c.ts", "d.ts"]), 1)).toBeNull();
    expect(stepUnviewedFile(rail, "a.ts", false, new Set(["b.ts", "c.ts", "d.ts"]), 1)).toBeNull();
  });
});
