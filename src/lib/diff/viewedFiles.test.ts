// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import { shownContentIds, stepUnviewedFile, viewedFilesStore } from "./viewedFiles";
import { buildFileRail } from "./fileRail";
import { buildOutline } from "./outline";
import { parseUnifiedDiff } from "./wordDiff";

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

  const scope = "/repo/a\u0000\u0000\u00000";
  const shows = (path: string, id: string) => new Map([[path, id]]);

  it("unviews a file once its content changes, and says so after a reload", () => {
    viewedFilesStore.setViewed(scope, "src/a.ts", true, "1111111");
    viewedFilesStore.setViewed(scope, "src/b.ts", true, "2222222");
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "1111111"));
    // Git may print the same id with more digits.
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "11111119ab"));
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/a.ts", "src/b.ts"]);

    viewedFilesStore.reconcile(scope, shows("src/a.ts", "3333333"));
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/b.ts"]);
    viewedFilesStore.reloadForTest();
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/b.ts"]);

    // Back to what was viewed: nothing new to read.
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "1111111"));
    expect(viewedFilesStore.getSet(scope).has("src/a.ts")).toBe(true);

    viewedFilesStore.reconcile(scope, shows("src/a.ts", "3333333"));
    viewedFilesStore.setViewed(scope, "src/a.ts", true, "3333333");
    expect(viewedFilesStore.getSet(scope).has("src/a.ts")).toBe(true);
  });

  it("keeps marks stored before they had an id, and holds them to the content next shown", () => {
    localStorage.setItem("waylode.diff.viewed-files.v1", JSON.stringify({ [scope]: ["src/a.ts", "", 7, [], ["src/b.ts", 3]] }));
    viewedFilesStore.reloadForTest();
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/a.ts", "src/b.ts"]);
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "1111111"));
    expect(viewedFilesStore.getSet(scope).has("src/a.ts")).toBe(true);
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "3333333"));
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/b.ts"]);
  });

  it("moves marks from an older key to a scope that has none, and only then", () => {
    const old = `${scope}:abc`;
    localStorage.setItem("waylode.diff.viewed-files.v1", JSON.stringify({ [old]: ["src/a.ts", "src/b.ts"], other: ["src/c.ts"] }));
    viewedFilesStore.reloadForTest();
    viewedFilesStore.adoptScope(scope, `${scope}:another head`);
    expect(viewedFilesStore.getSet(scope).size).toBe(0);

    viewedFilesStore.adoptScope(scope, old);
    viewedFilesStore.reloadForTest();
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/a.ts", "src/b.ts"]);
    expect(viewedFilesStore.getSet(old).size).toBe(0);
    expect([...viewedFilesStore.getSet("other")]).toEqual(["src/c.ts"]);
    // The marks had no content id, and take the one on screen.
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "1111111"));
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "3333333"));
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/b.ts"]);

    viewedFilesStore.setViewed(old, "src/d.ts", true);
    viewedFilesStore.adoptScope(scope, old);
    expect([...viewedFilesStore.getSet(scope)]).toEqual(["src/b.ts"]);
    expect([...viewedFilesStore.getSet(old)]).toEqual(["src/d.ts"]);
  });

  it("publishes nothing when no mark moved", () => {
    viewedFilesStore.setViewed(scope, "src/a.ts", true, "1111111");
    let published = 0;
    const stop = viewedFilesStore.subscribe(() => (published += 1));
    viewedFilesStore.reconcile(scope, shows("src/a.ts", "1111111"));
    viewedFilesStore.reconcile(scope, new Map());
    viewedFilesStore.reconcile("other", shows("src/a.ts", "9999999"));
    stop();
    expect(published).toBe(1);
  });
});

describe("shownContentIds", () => {
  const ids = (text: string) => {
    const lines = parseUnifiedDiff(text);
    return shownContentIds(lines, buildOutline(lines));
  };

  it("reads each file's new side, and never a line of the body", () => {
    const found = ids(
      [
        "diff --git a/a.ts b/a.ts",
        "index 1111111..2222222 100644",
        "--- a/a.ts",
        "+++ b/a.ts",
        "@@ -1 +1 @@",
        "-old",
        "+new",
        "diff --git a/run.sh b/run.sh",
        "old mode 100644",
        "new mode 100755",
        "diff --git a/logo.png b/logo.png",
        "index 3333333..4444444 100644",
        "Binary files a/logo.png and b/logo.png differ",
      ].join("\n"),
    );
    expect([...found]).toEqual([["a.ts", "2222222"], ["logo.png", "4444444"]]);
  });

  it("tells one untracked file's content from another's", () => {
    const untracked = (body: string) =>
      ids(["diff --git a/n.ts b/n.ts", "new file mode 100644", "--- /dev/null", "+++ b/n.ts", "@@ -0,0 +1 @@", `+${body}`].join("\n")).get("n.ts");
    expect(untracked("one")).toMatch(/^text:/);
    expect(untracked("one")).toBe(untracked("one"));
    expect(untracked("one")).not.toBe(untracked("two"));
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
