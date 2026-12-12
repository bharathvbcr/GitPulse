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
  type StatusLike,
} from "./fileStatus";
import {
  buildFileTree,
  flattenFileTree,
  overlayPathsOnTree,
  type FileRow,
} from "./fileTree";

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
    ).toBe("a.ts\0b.ts");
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
});

describe("dirtyAncestorCounts", () => {
  it("counts every dirty descendant, not just the nearest one", () => {
    const counts = dirtyAncestorCounts([
      "src/lib/a.ts",
      "src/lib/b.ts",
      "src/lib/deep/c.ts",
      "docs/readme.md",
    ]);
    expect(counts.get("src")).toBe(3);
    expect(counts.get("src/lib")).toBe(3);
    expect(counts.get("src/lib/deep")).toBe(1);
    expect(counts.get("docs")).toBe(1);
    expect(dirtyAncestorCounts(["README.md"]).size).toBe(0);
  });
});

describe("statusBadgeClass and statusBadgeLabel", () => {
  it("returns distinct styling and labels for each file change kind", () => {
    expect(statusBadgeClass("conflict")).toBe("bg-danger/15 text-danger");
    expect(statusBadgeClass("staged")).toBe("bg-ok/15 text-ok");
    expect(statusBadgeClass("untracked")).toBe("bg-info/15 text-info");
    expect(statusBadgeClass("unstaged")).toBe("bg-warn/15 text-warn");
    expect(statusBadgeClass("clean")).toBe("");

    expect(statusBadgeLabel("conflict")).toBe("!C");
    expect(statusBadgeLabel("staged")).toBe("S");
    expect(statusBadgeLabel("untracked")).toBe("U");
    expect(statusBadgeLabel("unstaged")).toBe("M");
    expect(statusBadgeLabel("clean")).toBe("");

    expect(statusBadgeLabel("conflict", true)).toBe("Conflict");
    expect(statusBadgeLabel("staged", true)).toBe("Staged");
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
    const empty2 = extraPathsFromMembership("a.ts\0src/b.ts", listed);
    expect(empty1).toEqual([]);
    expect(empty2).toBe(empty1);
  });

  it("extracts deduplicated missing paths from sorted statusMembership", () => {
    const listed = new Set(["a.ts", "src/b.ts"]);
    expect(extraPathsFromMembership("a.ts\0gone.ts\0gone.ts\0new/c.ts", listed)).toEqual([
      "gone.ts",
      "new/c.ts",
    ]);
  });

  it("preserves newline characters in staged-deleted status paths as a single file in All scope", () => {
    const baseFiles = ["a.ts", "src/b.ts"];
    const listed = new Set(baseFiles);
    const newlinePath = "odd\nname.ts";
    const membership = statusPathKey([
      status({ path: "a.ts", is_staged: true, status_code: "M " }),
      status({ path: newlinePath, is_staged: true, status_code: "D " }),
    ]);

    const extra = extraPathsFromMembership(membership, listed);
    expect(extra).toEqual([newlinePath]);

    const overlaid = overlayPathsOnTree(buildFileTree(baseFiles), extra);
    const filePaths = flattenFileTree(overlaid, () => false)
      .filter((row) => row.kind === "file")
      .map((row) => row.path);
    expect(filePaths).toContain(newlinePath);
    expect(filePaths).not.toContain("odd");
    expect(filePaths).not.toContain("name.ts");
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
