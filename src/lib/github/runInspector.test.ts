import { describe, expect, it } from "vitest";
import {
  BoundedCache,
  filterLogLines,
  filterTimelineItems,
  formatCiFailureForAgent,
  formatDuration,
  mergeTimelinePages,
  nonFailedJobNotice,
  timelineFilterCounts,
} from "./runInspector";
import type { PullRequestTimelineItem, PullRequestTimelinePage, WorkflowJobInfo } from "./types";

const FAILED_JOB: WorkflowJobInfo = {
  id: 501,
  name: "Frontend (ubuntu-latest)",
  status: "completed",
  conclusion: "failure",
  outcome: "failed",
  url: "https://github.com/acme/gitpulse/actions/runs/99/job/501",
  started_at: "2026-12-01T10:00:00Z",
  completed_at: "2026-12-01T10:02:15Z",
  steps: [
    {
      number: 1,
      name: "Checkout",
      status: "completed",
      conclusion: "success",
      outcome: "passed",
      started_at: "2026-12-01T10:00:00Z",
      completed_at: "2026-12-01T10:00:10Z",
    },
    {
      number: 2,
      name: "Vitest",
      status: "completed",
      conclusion: "failure",
      outcome: "failed",
      started_at: "2026-12-01T10:00:10Z",
      completed_at: "2026-12-01T10:02:15Z",
    },
  ],
};

describe("runInspector helpers", () => {
  it("filters log lines case-insensitively and counts matches", () => {
    const res = filterLogLines("ok line\nAssertionError: expected 1 to be 2\nDone\n", "assertion");
    expect(res.totalLines).toBe(3);
    expect(res.matchCount).toBe(1);
    expect(res.lines[1]).toEqual({
      lineNumber: 2,
      text: "AssertionError: expected 1 to be 2",
      matched: true,
    });
  });

  it("formats CI failure excerpt for coding agents with failed step and filtered matches", () => {
    const text = formatCiFailureForAgent({
      runId: 99,
      runTitle: "CI",
      job: FAILED_JOB,
      logContent: "setup ok\nFAIL src/auth.test.ts\nAssertionError: bad token\n",
      searchQuery: "AssertionError",
      prNumber: 42,
    });
    expect(text).toContain("PR #42");
    expect(text).toContain("Frontend (ubuntu-latest)");
    expect(text).toContain("2. Vitest");
    expect(text).toContain("L3: AssertionError: bad token");
    expect(text).not.toContain("setup ok");
  });

  it("handles cancelled, skipped, passed, and running jobs without treating them as failures", () => {
    expect(nonFailedJobNotice(FAILED_JOB)).toBeNull();
    expect(nonFailedJobNotice({ ...FAILED_JOB, outcome: "in_flight", status: "in_progress", conclusion: "" })).toContain("still running");
    expect(nonFailedJobNotice({ ...FAILED_JOB, outcome: "cancelled", conclusion: "cancelled" })).toContain("cancelled");
    expect(nonFailedJobNotice({ ...FAILED_JOB, outcome: "unknown", conclusion: "skipped" })).toContain("skipped");
    expect(nonFailedJobNotice({ ...FAILED_JOB, outcome: "passed", conclusion: "success" })).toContain("passed");
  });

  it("filters and merges paginated PR timeline items without duplicating ids", () => {
    const items: PullRequestTimelineItem[] = [
      {
        id: "IC_1",
        kind: "comment",
        author: "ada",
        state: "",
        body: "First comment",
        body_truncated: false,
        created_at: "2026-12-01T10:00:00Z",
        url: "",
        commit_oid: "",
        is_minimized: false,
      },
      {
        id: "PRR_2",
        kind: "review",
        author: "grace",
        state: "APPROVED",
        body: "LGTM",
        body_truncated: false,
        created_at: "2026-12-01T11:00:00Z",
        url: "",
        commit_oid: "abc1234",
        is_minimized: false,
      },
    ];
    expect(timelineFilterCounts(items)).toEqual({ all: 2, reviews: 1, comments: 1 });
    expect(filterTimelineItems(items, "reviews").map((i) => i.id)).toEqual(["PRR_2"]);
    expect(filterTimelineItems(items, "comments").map((i) => i.id)).toEqual(["IC_1"]);

    const page1: PullRequestTimelinePage = {
      number: 42,
      items: [items[0]],
      requested_reviewers: [{ name: "linus", kind: "user" }],
      total_count: 2,
      has_next_page: true,
      end_cursor: "cur-1",
    };
    const page2: PullRequestTimelinePage = {
      number: 42,
      items: [items[0], items[1]],
      requested_reviewers: [],
      total_count: 2,
      has_next_page: false,
      end_cursor: null,
    };
    const merged = mergeTimelinePages(page1, page2);
    expect(merged.items.map((i) => i.id)).toEqual(["IC_1", "PRR_2"]);
    expect(merged.requested_reviewers).toEqual([{ name: "linus", kind: "user" }]);
    expect(merged.has_next_page).toBe(false);
  });

  it("evicts oldest entries in BoundedCache and formats durations", () => {
    const cache = new BoundedCache<number>(2);
    cache.set("a", 1);
    cache.set("b", 2);
    cache.set("c", 3);
    expect(cache.get("a")).toBeUndefined();
    expect(cache.get("b")).toBe(2);
    expect(cache.get("c")).toBe(3);
    expect(formatDuration("2026-12-01T10:00:00Z", "2026-12-01T10:02:15Z")).toBe("2m 15s");
    expect(formatDuration("2026-12-01T10:00:00Z", "")).toBe("");
  });
});
