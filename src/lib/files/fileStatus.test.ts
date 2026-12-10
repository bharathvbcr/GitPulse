import { describe, expect, it } from "vitest";
import {
  classifyFileChange,
  dirtyAncestorCounts,
  extraPathsFromMembership,
  isUntrackedStatusCode,
  mergeListedAndStatusPaths,
  sortFileRowsByChurn,
  sortFileRowsByStatus,
  statusMatchesScope,
  statusLiveKey,
  statusPathKey,
  statusBadgeClass,
  statusBadgeLabel,
  summarizeStatuses,
  uniqueRowKeys,
  unlistedStatusKey,
  type StatusLike,
} from "./fileStatus";
import { buildFileTree, fileTreeBuildCount, type FileRow } from "./fileTree";

function status(over: Partial<StatusLike> & Pick<StatusLike, "path">): StatusLike {
  return {
    status_code: " M",
    is_staged: false,
    is_conflicted: false,
    additions: 0,
    deletions: 0,
    ...over,
  };
}

describe("classifyFileChange", () => {
  it("prefers conflict over staged/untracked", () => {
    expect(
      classifyFileChange(
        status({ path: "a.ts", is_conflicted: true, is_staged: true, status_code: "UU" }),
      ),
    ).toBe("conflict");
  });

  it("treats ?? and ? as untracked even when spaces pad porcelain", () => {
    expect(isUntrackedStatusCode("??")).toBe(true);
    expect(isUntrackedStatusCode("?")).toBe(true);
    expect(isUntrackedStatusCode(" ?")).toBe(true);
    expect(isUntrackedStatusCode("M ")).toBe(false);
    expect(classifyFileChange(status({ path: "n.ts", status_code: "??" }))).toBe("untracked");
    expect(classifyFileChange(status({ path: "m.ts", is_staged: true, status_code: "M " }))).toBe(
      "staged",
    );
    expect(classifyFileChange(status({ path: "p.ts", is_staged: true, status_code: "MM" }))).toBe(
      "partial",
    );
    expect(classifyFileChange(status({ path: "u.ts", status_code: " M" }))).toBe("unstaged");
    expect(classifyFileChange(null)).toBe("clean");
  });
});

describe("statusMatchesScope", () => {
  it("keeps all rows on the all scope and filters otherwise", () => {
    const staged = status({ path: "a.ts", is_staged: true, status_code: "M " });
    expect(statusMatchesScope(staged, "all")).toBe(true);
    expect(statusMatchesScope(staged, "staged")).toBe(true);
    expect(statusMatchesScope(staged, "modified")).toBe(false);
    expect(statusMatchesScope(undefined, "staged")).toBe(false);
    expect(statusMatchesScope(undefined, "all")).toBe(true);
  });
});

describe("summarizeStatuses", () => {
  it("counts each class and sums churn without laundering missing numbers", () => {
    const summary = summarizeStatuses([
      status({ path: "a.ts", is_staged: true, status_code: "M ", additions: 2, deletions: 1 }),
      status({ path: "b.ts", status_code: " M", additions: 3, deletions: 0 }),
      status({ path: "c.ts", status_code: "??" }),
      status({ path: "d.ts", is_conflicted: true, status_code: "UU" }),
    ]);
    expect(summary).toEqual({
      staged: 1,
      unstaged: 1,
      untracked: 1,
      conflicted: 1,
      additions: 5,
      deletions: 1,
      dirty: 4,
    });
  });
});

describe("statusPathKey and mergeListedAndStatusPaths", () => {
  it("keys listing membership on sorted paths, ignoring churn", () => {
    expect(
      statusPathKey([
        status({ path: "b.ts", additions: 9 }),
        status({ path: "a.ts", additions: 1 }),
      ]),
    ).toBe("a.ts\nb.ts");
    expect(statusPathKey([])).toBe("");
  });

  it("changes the live key when staged flags or churn change, not only paths", () => {
    const first = [status({ path: "a.ts", additions: 1 })];
    const staged = [status({ path: "a.ts", is_staged: true, status_code: "M ", additions: 1 })];
    const moreChurn = [status({ path: "a.ts", additions: 4 })];
    expect(statusLiveKey(first)).not.toBe(statusLiveKey(staged));
    expect(statusLiveKey(first)).not.toBe(statusLiveKey(moreChurn));
    expect(statusLiveKey([])).toBe("");
  });

  it("unions status-only paths (deleted/renamed) onto the listing", () => {
    expect(mergeListedAndStatusPaths(["a.ts", "b.ts"], ["b.ts", "gone.ts"])).toEqual([
      "a.ts",
      "b.ts",
      "gone.ts",
    ]);
    expect(mergeListedAndStatusPaths(["a.ts"], [])).toEqual(["a.ts"]);
  });

  it("reuses a prebuilt listedSet without mutating it and deduplicates extra status paths", () => {
    const listed = ["a.ts", "b.ts"];
    const listedSet = new Set(listed);

    expect(mergeListedAndStatusPaths(listed, ["a.ts", "b.ts"], listedSet)).toBe(listed);
    expect(
      mergeListedAndStatusPaths(listed, ["b.ts", "gone.ts", "gone.ts", "other.ts", "other.ts"], listedSet),
    ).toEqual(["a.ts", "b.ts", "gone.ts", "other.ts"]);
    expect([...listedSet]).toEqual(["a.ts", "b.ts"]);
  });

  it("computes a stable unlistedStatusKey across churn, duplicates, and path reordering", () => {
    const listedSet = new Set(["a.ts", "src/b.ts"]);
    expect(unlistedStatusKey(listedSet, [])).toBe("");
    expect(unlistedStatusKey(listedSet, [status({ path: "a.ts" }), status({ path: "src/b.ts" })])).toBe("");

    const single = unlistedStatusKey(listedSet, [
      status({ path: "a.ts", additions: 1 }),
      status({ path: "gone.ts", status_code: " D" }),
      status({ path: "gone.ts", status_code: " D", deletions: 5 }),
    ]);
    expect(single).toBe("gone.ts");

    const first = unlistedStatusKey(listedSet, [
      status({ path: "z/gone.ts", additions: 1 }),
      status({ path: "a.ts", additions: 99 }),
      status({ path: "m/new.ts", status_code: "??" }),
      status({ path: "z/gone.ts", additions: 2 }),
    ]);
    const reorderedWithChurn = unlistedStatusKey(listedSet, [
      status({ path: "m/new.ts", status_code: "M ", is_staged: true, additions: 12 }),
      status({ path: "z/gone.ts", deletions: 42 }),
      status({ path: "src/b.ts", additions: 3 }),
    ]);
    expect(first).toBe("m/new.ts\0z/gone.ts");
    expect(reorderedWithChurn).toBe(first);
  });

  it("preserves merged identity and avoids tree rebuilds when unchanged status paths include an absent path", () => {
    const listed = ["a.ts", "src/b.ts", "src/c.ts"];
    const firstStatuses = [
      status({ path: "src/b.ts", additions: 1, deletions: 0 }),
      status({ path: "deleted/gone.ts", status_code: "D ", is_staged: true }),
    ];
    const secondStatuses = [
      status({ path: "src/b.ts", additions: 12, deletions: 4 }),
      status({ path: "deleted/gone.ts", status_code: "D ", is_staged: true }),
    ];

    const key1 = statusPathKey(firstStatuses);
    const key2 = statusPathKey(secondStatuses);
    expect(key2).toBe(key1);

    let lastListedPaths: readonly string[] | null = null;
    const buildsBefore = fileTreeBuildCount();
    const firstMerged = mergeListedAndStatusPaths(listed, key1.split("\n"));
    if (firstMerged !== lastListedPaths) {
      lastListedPaths = firstMerged;
      buildFileTree(firstMerged);
    }
    const buildsAfterFirst = fileTreeBuildCount() - buildsBefore;
    expect(buildsAfterFirst).toBe(1);

    // Repeated status polls with unchanged path membership (and one path absent from `listed`)
    // keep the exact same merged array reference and trigger zero additional tree rebuilds.
    for (let tick = 0; tick < 5; tick += 1) {
      const nextMerged = mergeListedAndStatusPaths(listed, key2.split("\n"));
      expect(nextMerged).toBe(firstMerged);
      if (nextMerged !== lastListedPaths) {
        lastListedPaths = nextMerged;
        buildFileTree(nextMerged);
      }
    }
    expect(fileTreeBuildCount() - buildsBefore).toBe(1);

    // Adding another tracked path while keeping the same absent path still preserves identity.
    const withAnotherTracked = mergeListedAndStatusPaths(listed, ["a.ts", "deleted/gone.ts", "src/b.ts"]);
    expect(withAnotherTracked).toBe(firstMerged);

    // Deduplicating repeated absent paths does not pollute the cached listing set.
    const dupes = mergeListedAndStatusPaths(listed, ["deleted/gone.ts", "deleted/gone.ts"]);
    expect(dupes).toBe(firstMerged);
    expect(dupes).toEqual(["a.ts", "src/b.ts", "src/c.ts", "deleted/gone.ts"]);

    // Changing the absent path produces a new merged array reference.
    const differentExtra = mergeListedAndStatusPaths(listed, ["deleted/other.ts"]);
    expect(differentExtra).not.toBe(firstMerged);
    expect(differentExtra).toEqual(["a.ts", "src/b.ts", "src/c.ts", "deleted/other.ts"]);
  });
});

describe("partitioned file row sorts", () => {
  function fileRow(path: string): FileRow {
    const name = path.slice(path.lastIndexOf("/") + 1);
    return { kind: "file", key: `f:${path}`, path, name, depth: 0 };
  }

  function baselineStatusSort(
    rows: readonly FileRow[],
    statusMap: ReadonlyMap<string, StatusLike>,
  ): FileRow[] {
    return [...rows].sort((a, b) => {
      const sA = statusMap.get(a.path)?.status_code || "zz";
      const sB = statusMap.get(b.path)?.status_code || "zz";
      return sA.localeCompare(sB);
    });
  }

  function baselineChurnSort(
    rows: readonly FileRow[],
    statusMap: ReadonlyMap<string, StatusLike>,
  ): FileRow[] {
    return [...rows].sort((a, b) => {
      const chA = (statusMap.get(a.path)?.additions || 0) + (statusMap.get(a.path)?.deletions || 0);
      const chB = (statusMap.get(b.path)?.additions || 0) + (statusMap.get(b.path)?.deletions || 0);
      return chB - chA;
    });
  }

  it("sortFileRowsByStatus matches baseline localeCompare sort across before/equal/after zz and clean rows", () => {
    const rows = [
      fileRow("clean-1.ts"),
      fileRow("after-upper.ts"),
      fileRow("unstaged-a.ts"),
      fileRow("clean-2.ts"),
      fileRow("untracked.ts"),
      fileRow("equal-zz.ts"),
      fileRow("empty-code.ts"),
      fileRow("conflict.ts"),
      fileRow("after-long.ts"),
      fileRow("staged.ts"),
      fileRow("unstaged-b.ts"),
      fileRow("after-unicode.ts"),
      fileRow("clean-3.ts"),
    ];
    const statusMap = new Map<string, StatusLike>([
      ["after-upper.ts", status({ path: "after-upper.ts", status_code: "ZZ" })],
      ["unstaged-a.ts", status({ path: "unstaged-a.ts", status_code: " M" })],
      ["untracked.ts", status({ path: "untracked.ts", status_code: "??" })],
      ["equal-zz.ts", status({ path: "equal-zz.ts", status_code: "zz" })],
      ["empty-code.ts", status({ path: "empty-code.ts", status_code: "" })],
      ["conflict.ts", status({ path: "conflict.ts", status_code: "UU", is_conflicted: true })],
      ["after-long.ts", status({ path: "after-long.ts", status_code: "zzz" })],
      ["staged.ts", status({ path: "staged.ts", status_code: "A ", is_staged: true })],
      ["unstaged-b.ts", status({ path: "unstaged-b.ts", status_code: " M" })],
      ["after-unicode.ts", status({ path: "after-unicode.ts", status_code: "α" })],
    ]);

    const partitioned = sortFileRowsByStatus(rows, statusMap);
    const baseline = baselineStatusSort(rows, statusMap);
    expect(partitioned).toEqual(baseline);

    // Clean rows (and equal-to-"zz" rows) stay in their exact original relative order,
    // after before-"zz" dirty rows and before after-"zz" rows.
    const paths = partitioned.map((r) => r.path);
    expect(paths.indexOf("staged.ts")).toBeLessThan(paths.indexOf("clean-1.ts"));
    expect(paths.indexOf("clean-1.ts")).toBeLessThan(paths.indexOf("clean-2.ts"));
    expect(paths.indexOf("clean-2.ts")).toBeLessThan(paths.indexOf("equal-zz.ts"));
    expect(paths.indexOf("equal-zz.ts")).toBeLessThan(paths.indexOf("empty-code.ts"));
    expect(paths.indexOf("empty-code.ts")).toBeLessThan(paths.indexOf("clean-3.ts"));
    expect(paths.indexOf("clean-3.ts")).toBeLessThan(paths.indexOf("after-long.ts"));
    expect(paths.indexOf("clean-3.ts")).toBeLessThan(paths.indexOf("after-unicode.ts"));

    // Empty statusMap returns the input array unchanged.
    expect(sortFileRowsByStatus(rows, new Map())).toBe(rows);
  });

  it("sortFileRowsByChurn matches baseline descending churn sort across positive, zero-churn, and clean rows", () => {
    const rows = [
      fileRow("clean-1.ts"),
      fileRow("zero-dirty-1.ts"),
      fileRow("churn-10-a.ts"),
      fileRow("clean-2.ts"),
      fileRow("churn-25.ts"),
      fileRow("zero-dirty-2.ts"),
      fileRow("churn-10-b.ts"),
      fileRow("churn-3.ts"),
      fileRow("clean-3.ts"),
    ];
    const statusMap = new Map<string, StatusLike>([
      ["zero-dirty-1.ts", status({ path: "zero-dirty-1.ts", status_code: "??", additions: 0, deletions: 0 })],
      ["churn-10-a.ts", status({ path: "churn-10-a.ts", additions: 6, deletions: 4 })],
      ["churn-25.ts", status({ path: "churn-25.ts", additions: 20, deletions: 5 })],
      ["zero-dirty-2.ts", status({ path: "zero-dirty-2.ts", status_code: "A ", additions: 0, deletions: 0 })],
      ["churn-10-b.ts", status({ path: "churn-10-b.ts", additions: 10, deletions: 0 })],
      ["churn-3.ts", status({ path: "churn-3.ts", additions: 0, deletions: 3 })],
    ]);

    const partitioned = sortFileRowsByChurn(rows, statusMap);
    const baseline = baselineChurnSort(rows, statusMap);
    expect(partitioned).toEqual(baseline);
    expect(partitioned.map((r) => r.path)).toEqual([
      "churn-25.ts",
      "churn-10-a.ts",
      "churn-10-b.ts",
      "churn-3.ts",
      "clean-1.ts",
      "zero-dirty-1.ts",
      "clean-2.ts",
      "zero-dirty-2.ts",
      "clean-3.ts",
    ]);

    // Empty statusMap returns the input array unchanged.
    expect(sortFileRowsByChurn(rows, new Map())).toBe(rows);
  });
});

describe("dirtyAncestorCounts", () => {
  it("counts every dirty descendant, not just the nearest one", () => {
    const counts = dirtyAncestorCounts([
      "src/lib/a.ts",
      "src/lib/b.ts",
      "src/lib/deep/c.ts",
      "docs/readme.md",
    ]);
    expect(counts.get("src")).toEqual({ count: 3, tone: "warn" });
    expect(counts.get("src/lib")).toEqual({ count: 3, tone: "warn" });
    expect(counts.get("src/lib/deep")).toEqual({ count: 1, tone: "warn" });
    expect(counts.get("docs")).toEqual({ count: 1, tone: "warn" });
    expect(dirtyAncestorCounts(["README.md"]).size).toBe(0);
  });

  it("propagates the highest severity tone (danger > warn > ok > info) to collapsed ancestor folders", () => {
    const counts = dirtyAncestorCounts([
      status({ path: "info-only/new.ts", status_code: "??" }),
      status({ path: "staged-and-info/a.ts", is_staged: true, status_code: "M " }),
      status({ path: "staged-and-info/b.ts", status_code: "??" }),
      status({ path: "partial-dir/mm.ts", is_staged: true, status_code: "MM" }),
      status({ path: "partial-dir/s.ts", is_staged: true, status_code: "M " }),
      status({ path: "conflict-dir/sub/uu.ts", is_conflicted: true, status_code: "UU" }),
      status({ path: "conflict-dir/m.ts", status_code: " M" }),
    ]);
    expect(counts.get("info-only")).toEqual({ count: 1, tone: "info" });
    expect(counts.get("staged-and-info")).toEqual({ count: 2, tone: "ok" });
    expect(counts.get("partial-dir")).toEqual({ count: 2, tone: "warn" });
    expect(counts.get("conflict-dir/sub")).toEqual({ count: 1, tone: "danger" });
    expect(counts.get("conflict-dir")).toEqual({ count: 2, tone: "danger" });
  });
});

describe("statusBadgeClass and statusBadgeLabel", () => {
  it("returns distinct styling and labels for each file change kind", () => {
    expect(statusBadgeClass("conflict")).toBe("bg-danger/15 text-danger");
    expect(statusBadgeClass("staged")).toBe("bg-ok/15 text-ok");
    expect(statusBadgeClass("partial")).toBe("bg-warn/15 text-warn");
    expect(statusBadgeClass("untracked")).toBe("bg-info/15 text-info");
    expect(statusBadgeClass("unstaged")).toBe("bg-warn/15 text-warn");
    expect(statusBadgeClass("clean")).toBe("");

    expect(statusBadgeLabel("conflict")).toBe("!C");
    expect(statusBadgeLabel("staged")).toBe("S");
    expect(statusBadgeLabel("partial")).toBe("S·M");
    expect(statusBadgeLabel("untracked")).toBe("U");
    expect(statusBadgeLabel("unstaged")).toBe("M");
    expect(statusBadgeLabel("clean")).toBe("");

    expect(statusBadgeLabel("conflict", true)).toBe("Conflict");
    expect(statusBadgeLabel("staged", true)).toBe("Staged");
    expect(statusBadgeLabel("partial", true)).toBe("Staged · Modified");
    expect(statusBadgeLabel("untracked", true)).toBe("Untracked");
    expect(statusBadgeLabel("unstaged", true)).toBe("Modified");
  });
});



it("partial staging remains visible in both status scopes and counts the file once", () => {
  const mixed = status({ path: "mixed.txt", status_code: "MM", is_staged: true, additions: 3, deletions: 2 });
  expect(statusMatchesScope(mixed, "staged")).toBe(true);
  expect(statusMatchesScope(mixed, "unstaged")).toBe(true);
  expect(statusMatchesScope(mixed, "modified")).toBe(true);
  expect(summarizeStatuses([mixed])).toMatchObject({ staged: 1, unstaged: 1, dirty: 1, additions: 3, deletions: 2 });
});

describe("uniqueRowKeys", () => {
  it("keeps distinct paths bare and never repeats a key for a repeated path", () => {
    expect(uniqueRowKeys(["a", "b"])).toEqual(["a", "b"]);
    const keys = uniqueRowKeys(["a", "a", "b", "a"]);
    expect(keys[0]).toBe("a");
    expect(new Set(keys).size).toBe(4);
  });

  it("cannot collide with a real path (none holds a NUL), and is case-sensitive like git", () => {
    const keys = uniqueRowKeys(["a", "a", "a1", "a 1", "A"]);
    expect(new Set(keys).size).toBe(5);
    expect(uniqueRowKeys([])).toEqual([]);
  });
});

describe("extraPathsFromMembership", () => {
  it("returns a stable empty array when membership is empty or fully covered by listedSet", () => {
    const listed = new Set(["a.ts", "src/b.ts"]);
    const empty1 = extraPathsFromMembership("", listed);
    const empty2 = extraPathsFromMembership("a.ts\nsrc/b.ts", listed);
    expect(empty1).toEqual([]);
    expect(empty2).toBe(empty1);
  });

  it("extracts deduplicated missing paths from sorted statusMembership", () => {
    const listed = new Set(["a.ts", "src/b.ts"]);
    expect(extraPathsFromMembership("a.ts\ngone.ts\ngone.ts\nnew/c.ts", listed)).toEqual([
      "gone.ts",
      "new/c.ts",
    ]);
  });
});

describe("sortFileRowsByStatus and sortFileRowsByChurn", () => {
  const makeRows = (paths: string[]): FileRow[] =>
    paths.map((path) => ({
      kind: "file",
      key: `f:${path}`,
      path,
      name: path.slice(path.lastIndexOf("/") + 1),
      depth: 0,
    }));

  it("matches full localeCompare sort identically for status order", () => {
    const rows = makeRows(["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts", "g.ts"]);
    const map = new Map<string, StatusLike>([
      ["b.ts", status({ path: "b.ts", status_code: "??" })],
      ["d.ts", status({ path: "d.ts", status_code: " M" })],
      ["e.ts", status({ path: "e.ts", status_code: "zz" })],
      ["f.ts", status({ path: "f.ts", status_code: "zzz" })],
      ["g.ts", status({ path: "g.ts", status_code: "M " })],
    ]);

    const expected = [...rows].sort((a, b) => {
      const sA = map.get(a.path)?.status_code || "zz";
      const sB = map.get(b.path)?.status_code || "zz";
      return sA.localeCompare(sB);
    });
    expect(sortFileRowsByStatus(rows, map)).toEqual(expected);
    expect(sortFileRowsByStatus(rows, new Map())).toEqual(rows);
  });

  it("matches full descending churn sort identically while preserving clean row order", () => {
    const rows = makeRows(["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"]);
    const map = new Map<string, StatusLike>([
      ["b.ts", status({ path: "b.ts", additions: 1, deletions: 2 })],
      ["c.ts", status({ path: "c.ts", additions: 0, deletions: 0 })],
      ["d.ts", status({ path: "d.ts", additions: 10, deletions: 5 })],
      ["e.ts", status({ path: "e.ts", additions: 3, deletions: 0 })],
    ]);

    const expected = [...rows].sort((a, b) => {
      const chA = (map.get(a.path)?.additions || 0) + (map.get(a.path)?.deletions || 0);
      const chB = (map.get(b.path)?.additions || 0) + (map.get(b.path)?.deletions || 0);
      return chB - chA;
    });
    expect(sortFileRowsByChurn(rows, map)).toEqual(expected);
    expect(sortFileRowsByChurn(rows, new Map())).toEqual(rows);
  });
});
