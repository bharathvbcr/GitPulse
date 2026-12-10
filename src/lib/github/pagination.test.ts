import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  dedupeByKey,
  formatRemoteCount,
  formatRemoteSummary,
  loadGitHubListPage,
  mergeFreshFirstPage,
} from "./pagination";

describe("github/pagination", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("deduplicates appended pages by primary key without reordering existing items", () => {
    const page1 = [
      { id: 1, title: "first" },
      { id: 2, title: "second" },
    ];
    const page2 = [
      { id: 2, title: "second-updated" },
      { id: 3, title: "third" },
    ];
    const merged = dedupeByKey(page1, page2, (item) => item.id);
    expect(merged).toEqual([
      { id: 1, title: "first" },
      { id: 2, title: "second-updated" },
      { id: 3, title: "third" },
    ]);
  });

  it("merges fresh first page on top of loaded pages so fresh/live rows win on duplicates", () => {
    const fresh = [
      { id: 4, status: "in_progress" },
      { id: 2, status: "completed" },
    ];
    const existing = [
      { id: 2, status: "in_progress" },
      { id: 1, status: "completed" },
    ];
    expect(mergeFreshFirstPage(fresh, existing, (item) => item.id)).toEqual([
      { id: 4, status: "in_progress" },
      { id: 2, status: "completed" },
      { id: 1, status: "completed" },
    ]);
  });

  it("formats exact remote totals and falls back to floor formatting when total is omitted", () => {
    expect(formatRemoteCount(50, 128, true)).toBe("128");
    expect(formatRemoteCount(50, null, true)).toBe("50+");
    expect(formatRemoteCount(12, null, false)).toBe("12");
    // Clamps up to loaded if remote total lags behind locally loaded rows.
    expect(formatRemoteCount(55, 50, false)).toBe("55");
  });

  it("formats bounded section summaries via formatSectionCount", () => {
    expect(formatRemoteSummary(50, 128, true)).toBe("128; showing 50");
    expect(formatRemoteSummary(50, null, true)).toBe("at least 50");
    expect(formatRemoteSummary(12, 12, false)).toBe("12");
  });

  it("invokes cmd_github_list_page with exact Rust argument names", async () => {
    invokeMock.mockResolvedValueOnce({
      section: "prs",
      pull_requests: [],
      issues: [],
      workflows: [],
      workflow_runs: [],
      releases: [],
      total_count: 120,
      has_more: true,
      next_cursor: "cursor-2",
    });

    await loadGitHubListPage({
      repoPath: "/repo",
      section: "prs",
      cursor: "cursor-1",
      pageSize: 50,
    });

    expect(invokeMock).toHaveBeenCalledWith("cmd_github_list_page", {
      repoPath: "/repo",
      section: "prs",
      cursor: "cursor-1",
      pageSize: 50,
    });
  });
});
