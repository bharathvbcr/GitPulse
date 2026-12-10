import { describe, expect, it } from "vitest";
import {
  classifyFileChange,
  dirtyAncestorCounts,
  isUntrackedStatusCode,
  mergeListedAndStatusPaths,
  statusMatchesScope,
  statusLiveKey,
  statusPathKey,
  statusBadgeClass,
  statusBadgeLabel,
  summarizeStatuses,
  uniqueRowKeys,
  type StatusLike,
} from "./fileStatus";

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
