// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
  understatedChurnTitle,
  understatedTotalTitle,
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
    expect(classifyFileChange(status({ path: "u.ts", status_code: " M" }))).toBe("unstaged");
    expect(classifyFileChange(null)).toBe("clean");
  });

  it("tells a partly staged file from a fully staged one", () => {
    for (const code of ["MM", "AM", "MD", "RM"]) {
      expect(classifyFileChange(status({ path: "p.ts", is_staged: true, status_code: code }))).toBe("partial");
    }
    for (const code of ["M ", "A ", "D ", "R "]) {
      expect(classifyFileChange(status({ path: "s.ts", is_staged: true, status_code: code }))).toBe("staged");
    }
    expect(classifyFileChange(status({ path: "c.ts", is_staged: true, is_conflicted: true, status_code: "AU" }))).toBe("conflict");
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
      understated: 0,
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
    expect(statusBadgeLabel("partial", true)).toBe("Staged, more edits");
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

describe("understated churn", () => {
  it("counts every flagged row, including an uncounted one at 0/0", () => {
    const summary = summarizeStatuses([
      status({ path: "big.bin", status_code: "??", warnings: ["untracked file not line-counted: larger than 64 MiB"] }),
      status({ path: "ok.ts", additions: 4 }),
      status({ path: "empty-list.ts", additions: 1, warnings: [] }),
    ]);
    expect(summary.understated).toBe(1);
    expect(summary.additions).toBe(5);
  });

  it("titles a flagged row with its reasons and leaves a verified one bare", () => {
    expect(understatedChurnTitle({ warnings: ["a", "b"] })).toBe("Line counts may understate this file — a; b");
    expect(understatedChurnTitle({ warnings: [] })).toBeUndefined();
    expect(understatedChurnTitle({})).toBeUndefined();
  });

  it("says how many files a total could not count", () => {
    expect(understatedTotalTitle({ understated: 0 })).toBeUndefined();
    expect(understatedTotalTitle({ understated: 1 })).toMatch(/at least this much: 1 file couldn't be fully counted$/);
    expect(understatedTotalTitle({ understated: 3 })).toMatch(/3 files couldn't/);
  });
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
