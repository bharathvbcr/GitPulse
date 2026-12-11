import { describe, expect, it } from "vitest";
import { describeHistorySearchReport, describeSearchReport, groupByFile } from "./contentSearch";
import type { ContentMatch, ContentSearchReport, HistorySearchMatch, HistorySearchReport } from "./types";

const m = (path: string, line: number): ContentMatch => ({ path, line, column: 1, text: "x", text_clipped: false });
const report = (over: Partial<ContentSearchReport>): ContentSearchReport => ({
  matches: [m("a.ts", 1), m("a.ts", 4), m("b.ts", 2)],
  files: 2,
  truncated: false,
  truncated_reason: null,
  revision: null,
  ...over,
});

describe("groupByFile", () => {
  it("keeps git's file order and each file's line order", () => {
    const groups = groupByFile([m("b.ts", 1), m("a.ts", 3), m("b.ts", 9)]);
    expect(groups.map((g) => g.path)).toEqual(["b.ts", "a.ts"]);
    expect(groups[0].matches.map((x) => x.line)).toEqual([1, 9]);
  });
});

describe("describeSearchReport", () => {
  it("states a complete answer without hedging", () => {
    expect(describeSearchReport(report({}))).toBe("3 matches in 2 files in the working tree");
  });

  it("never lets a partial answer read as complete", () => {
    for (const reason of ["match_limit", "output_cap", "deadline", "cancelled"] as const) {
      const text = describeSearchReport(report({ truncated: true, truncated_reason: reason }));
      expect(text).toContain("partial");
      expect(text).toContain("more matches may exist");
    }
    expect(describeSearchReport(report({ truncated: true, truncated_reason: "cancelled" }))).toContain("canceled");
    // A reason this build does not know is still a partial answer.
    expect(describeSearchReport(report({ truncated: true, truncated_reason: "new_reason" }))).toContain(
      "partial: the search stopped early",
    );
  });

  it("names the revision searched", () => {
    expect(describeSearchReport(report({ revision: "d".repeat(40) }))).toContain("at ddddddd");
  });
});

const hm = (commit_id: string, path: string): HistorySearchMatch => ({
  commit_id,
  author_name: "Alice",
  timestamp: 1700000000,
  summary: "commit summary",
  path,
  snippet: "+matched line",
  snippet_clipped: false,
});

const historyReport = (over: Partial<HistorySearchReport>): HistorySearchReport => ({
  matches: [hm("a".repeat(40), "src/a.ts"), hm("b".repeat(40), "src/b.ts")],
  commits: 2,
  truncated: false,
  truncated_reason: null,
  revision: null,
  ...over,
});

describe("describeHistorySearchReport", () => {
  it("states a complete answer without hedging", () => {
    expect(describeHistorySearchReport(historyReport({}))).toBe("2 matches across 2 commits in commit history");
  });

  it("never lets a partial answer read as complete", () => {
    for (const reason of ["match_limit", "output_cap", "deadline", "cancelled"] as const) {
      const text = describeHistorySearchReport(historyReport({ truncated: true, truncated_reason: reason }));
      expect(text).toContain("partial");
      expect(text).toContain("more matches may exist");
    }
    expect(describeHistorySearchReport(historyReport({ truncated: true, truncated_reason: "cancelled" }))).toContain(
      "canceled",
    );
    expect(describeHistorySearchReport(historyReport({ truncated: true, truncated_reason: "new_reason" }))).toContain(
      "partial: the search stopped early",
    );
  });

  it("names the revision searched", () => {
    expect(describeHistorySearchReport(historyReport({ revision: "c".repeat(40) }))).toContain("from ccccccc");
  });
});
