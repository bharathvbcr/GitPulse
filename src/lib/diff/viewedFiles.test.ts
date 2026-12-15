import { beforeEach, describe, expect, it } from "vitest";
import { hashDiffContent, stepUnviewedFile, viewedFilesStore } from "./viewedFiles";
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

  it("invalidates viewed status automatically when a file's diff content hash changes", () => {
    const scope = "/repo/a\u0000\u0000\u00000";
    const hashA1 = hashDiffContent("+ const a = 1;");
    const hashA2 = hashDiffContent("+ const a = 2;");
    const hashB1 = hashDiffContent("+ const b = 1;");
    expect(hashA1).not.toBe(hashA2);

    viewedFilesStore.setViewed(scope, "src/a.ts", true, hashA1);
    viewedFilesStore.setViewed(scope, "src/b.ts", true, hashB1);
    expect(viewedFilesStore.isViewed(scope, "src/a.ts", hashA1)).toBe(true);
    expect(viewedFilesStore.isViewed(scope, "src/a.ts", hashA2)).toBe(false);

    viewedFilesStore.reconcileHashes(
      scope,
      new Map([
        ["src/a.ts", hashA2],
        ["src/b.ts", hashB1],
      ]),
    );
    expect(viewedFilesStore.getSet(scope).has("src/a.ts")).toBe(false);
    expect(viewedFilesStore.getSet(scope).has("src/b.ts")).toBe(true);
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
