import { describe, expect, it } from "vitest";
import {
  appendUniqueByKey,
  formatLoadedCount,
  formatLoadMoreLabel,
  formatTotalChip,
  hasMoreRemoteItems,
  mergePolledRuns,
} from "./pagination";
import type { PageMeta, WorkflowRunInfo } from "./types";

function makeRun(id: number, status = "completed"): WorkflowRunInfo {
  return {
    outcome: status === "in_progress" ? "in_flight" : "passed",
    id,
    name: "CI",
    title: `Run #${id}`,
    status,
    conclusion: status === "in_progress" ? "" : "success",
    head_branch: "main",
    url: `https://github.com/acme/repo/actions/runs/${id}`,
    created_at: "2026-03-01T00:00:00Z",
    started_at: "2026-03-01T00:00:05Z",
    updated_at: "2026-03-01T00:01:00Z",
    head_sha: "abcdef",
    event: "push",
  };
}

describe("appendUniqueByKey", () => {
  it("appends new items while deduplicating shifted cursor overlaps", () => {
    const page1 = [
      { number: 10, title: "PR 10" },
      { number: 9, title: "PR 9" },
      { number: 8, title: "PR 8" },
    ];
    const page2 = [
      { number: 8, title: "PR 8 duplicate" },
      { number: 7, title: "PR 7" },
      { number: 6, title: "PR 6" },
    ];
    const merged = appendUniqueByKey(page1, page2, (pr) => pr.number);
    expect(merged.map((pr) => pr.number)).toEqual([10, 9, 8, 7, 6]);
    expect(merged[2].title).toBe("PR 8");
  });

  it("deduplicates releases by tag name and workflows by id", () => {
    const releases = appendUniqueByKey(
      [{ tag_name: "v2.0.0" }, { tag_name: "v1.9.0" }],
      [{ tag_name: "v1.9.0" }, { tag_name: "v1.8.0" }],
      (r) => r.tag_name,
    );
    expect(releases.map((r) => r.tag_name)).toEqual(["v2.0.0", "v1.9.0", "v1.8.0"]);
  });
});

describe("mergePolledRuns", () => {
  it("updates page-1 runs while preserving older loaded pages", () => {
    const existing = [makeRun(101, "in_progress"), makeRun(100), makeRun(99), makeRun(98)];
    const polled = [makeRun(102, "in_progress"), makeRun(101, "completed")];
    const merged = mergePolledRuns(polled, existing);
    expect(merged.map((r) => r.id)).toEqual([102, 101, 100, 99, 98]);
    expect(merged[1].status).toBe("completed");
  });
});

describe("pagination count formatting", () => {
  it("formats loaded of total when total_count is known and more remain", () => {
    const page: PageMeta = { total_count: 142, has_next_page: true, next_cursor: "c1" };
    expect(hasMoreRemoteItems(page, false)).toBe(true);
    expect(formatTotalChip(50, page, true)).toBe("50 of 142");
    expect(formatLoadedCount(50, page, true, "pull requests")).toBe("50 of 142 pull requests");
    expect(formatLoadMoreLabel(50, page, 50, "pull requests")).toBe(
      "Load 50 more pull requests (50 of 142)",
    );
    expect(formatLoadMoreLabel(120, page, 50, "pull requests")).toBe(
      "Load 22 more pull requests (120 of 142)",
    );
  });

  it("formats omitted total_count cleanly as N+ loaded (e.g. GitLab >10,000 items)", () => {
    const page: PageMeta = { total_count: null, has_next_page: true, next_cursor: "2" };
    expect(hasMoreRemoteItems(page, true)).toBe(true);
    expect(formatTotalChip(50, page, true)).toBe("50+");
    expect(formatLoadedCount(50, page, true, "merge requests")).toBe("50+ merge requests loaded");
    expect(formatLoadMoreLabel(50, page, 50, "merge requests")).toBe(
      "Load more merge requests (50+ loaded)",
    );
  });

  it("formats complete lists without a partial suffix", () => {
    const page: PageMeta = { total_count: 12, has_next_page: false, next_cursor: null };
    expect(hasMoreRemoteItems(page, false)).toBe(false);
    expect(formatTotalChip(12, page, false)).toBe("12");
    expect(formatLoadedCount(12, page, false, "issues")).toBe("12 issues");
  });
});
