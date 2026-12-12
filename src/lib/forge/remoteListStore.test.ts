import { describe, expect, it, vi } from "vitest";
import type {
  ForgeIssue,
  ForgeListPage,
  ForgePageQuery,
  ForgePipelineRun,
  ForgePullRequest,
  ForgeRepoRef,
} from "./client";
import {
  createForgeRemoteListStore,
  formatLoadMoreLabel,
  formatRemoteSectionStatus,
  formatRemoteTabCount,
} from "./remoteListStore.svelte";

const GITLAB_REPO: ForgeRepoRef = {
  kind: "git_lab",
  host: "gitlab.com",
  owner: "acme/platform",
  name: "core",
  full_path: "acme/platform/core",
};

const BITBUCKET_REPO: ForgeRepoRef = {
  kind: "bitbucket",
  host: "bitbucket.org",
  owner: "acme",
  name: "web",
  full_path: "acme/web",
};

function makePr(number: number): ForgePullRequest {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    head_ref: `feat/${number}`,
    base_ref: "main",
    url: `https://gitlab.com/acme/platform/core/-/merge_requests/${number}`,
    is_draft: false,
    ci_status: "passed",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-02T00:00:00Z",
    author: "ada",
  };
}

function makeIssue(number: number): ForgeIssue {
  return {
    number,
    title: `Issue #${number}`,
    state: "OPEN",
    url: `https://gitlab.com/acme/platform/core/-/issues/${number}`,
    labels: ["bug"],
    updated_at: "2026-01-02T00:00:00Z",
    author: "grace",
  };
}

function makePipeline(id: number): ForgePipelineRun {
  return {
    id,
    name: `Pipeline #${id}`,
    status: "completed",
    conclusion: "success",
    branch: "main",
    sha: "deadbeef1234",
    url: `https://gitlab.com/acme/platform/core/-/pipelines/${id}`,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:05:00Z",
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("remoteListStore.svelte.ts", () => {
  it("loads page 1 lazily per tab, bounds preview to 5 rows, and appends subsequent pages", async () => {
    const listPullRequests = vi
      .fn<(repo: ForgeRepoRef, query?: ForgePageQuery) => Promise<ForgeListPage<ForgePullRequest>>>()
      .mockResolvedValueOnce({
        items: Array.from({ length: 7 }, (_, i) => makePr(42 - i)),
        total_count: 142,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      })
      .mockResolvedValueOnce({
        items: [makePr(36), makePr(35), makePr(34)], // 36 overlaps page 1 -> deduplicated
        total_count: 142,
        has_more: false,
        next_cursor: null,
        truncated: false,
      });

    const listIssues = vi.fn().mockResolvedValueOnce({
      items: [makeIssue(1), makeIssue(2)],
      total_count: 64,
      has_more: true,
      next_cursor: "2",
      truncated: true,
    });

    const listPipelines = vi.fn().mockResolvedValueOnce({
      items: [makePipeline(101)],
      total_count: 210,
      has_more: true,
      next_cursor: "2",
      truncated: true,
    });

    const store = createForgeRemoteListStore({
      listPullRequests,
      listIssues,
      listPipelines,
    });

    await store.selectRepo(GITLAB_REPO, "pull_requests");

    // Only active tab fetched page 1 — issues & pipelines not fetched yet
    expect(listPullRequests).toHaveBeenCalledTimes(1);
    expect(listIssues).not.toHaveBeenCalled();
    expect(listPipelines).not.toHaveBeenCalled();

    expect(store.pullRequests.items).toHaveLength(7);
    expect(store.pullRequests.totalCount).toBe(142);
    expect(store.pullRequests.pagesLoaded).toBe(1);
    expect(store.visibleItems("pull_requests")).toHaveLength(5);
    expect(formatRemoteTabCount(store.pullRequests)).toBe("142");
    expect(formatRemoteSectionStatus(store.pullRequests)).toBe("Showing 5 of 7 loaded (142 total)");
    expect(formatLoadMoreLabel(store.pullRequests, 30)).toBe("Load next 30 (135 more)");

    // Expand reveals all 7 loaded rows
    store.setExpanded("pull_requests", true);
    expect(store.visibleItems("pull_requests")).toHaveLength(7);
    expect(formatRemoteSectionStatus(store.pullRequests)).toBe("Showing 7 loaded (142 total)");

    // Load page 2 appends unique items (36 deduplicated) and updates page count
    await store.loadMore("pull_requests");
    expect(listPullRequests).toHaveBeenLastCalledWith(GITLAB_REPO, { cursor: "2", per_page: 30 });
    expect(store.pullRequests.items).toHaveLength(9);
    expect(store.pullRequests.pagesLoaded).toBe(2);
    expect(store.pullRequests.hasMore).toBe(false);
    expect(store.pullRequests.nextCursor).toBeNull();

    // Switching to issues lazily fetches page 1 of issues
    await store.setActiveTab("issues");
    expect(listIssues).toHaveBeenCalledTimes(1);
    expect(formatRemoteTabCount(store.issues)).toBe("64");

    // Switching to pipelines lazily fetches page 1 of pipelines
    await store.setActiveTab("pipelines");
    expect(listPipelines).toHaveBeenCalledTimes(1);
    expect(formatRemoteTabCount(store.pipelines)).toBe("210");
  });

  it("isolates per-section errors and allows retrying without disturbing healthy tabs", async () => {
    const listPullRequests = vi.fn().mockResolvedValueOnce({
      items: [makePr(10)],
      total_count: 1,
      has_more: false,
      next_cursor: null,
      truncated: false,
    });
    const listIssues = vi
      .fn()
      .mockRejectedValueOnce(new Error("Bitbucket API returned HTTP 404 for acme/web"))
      .mockResolvedValueOnce({
        items: [makeIssue(9)],
        total_count: 1,
        has_more: false,
        next_cursor: null,
        truncated: false,
      });
    const listPipelines = vi.fn().mockResolvedValueOnce({
      items: [makePipeline(5)],
      total_count: 1,
      has_more: false,
      next_cursor: null,
      truncated: false,
    });

    const store = createForgeRemoteListStore({
      listPullRequests,
      listIssues,
      listPipelines,
    });

    await store.selectRepo(BITBUCKET_REPO, "pull_requests");
    await store.setActiveTab("issues");

    expect(store.issues.error).toContain("HTTP 404");
    expect(store.pullRequests.error).toBeNull();
    expect(store.pullRequests.items).toHaveLength(1);

    // Pipelines still loads cleanly despite issues error
    await store.setActiveTab("pipelines");
    expect(store.pipelines.error).toBeNull();
    expect(store.pipelines.items).toHaveLength(1);

    // Retry issues recovers cleanly
    await store.setActiveTab("issues");
    await store.retry("issues");
    expect(store.issues.error).toBeNull();
    expect(store.issues.items).toHaveLength(1);
    expect(store.issues.items[0]?.number).toBe(9);
  });

  it("discards stale in-flight page responses when switching repositories", async () => {
    const page2Deferred = deferred<ForgeListPage<ForgePullRequest>>();
    const repoBDeferred = deferred<ForgeListPage<ForgePullRequest>>();

    const listPullRequests = vi
      .fn<(repo: ForgeRepoRef, query?: ForgePageQuery) => Promise<ForgeListPage<ForgePullRequest>>>()
      .mockResolvedValueOnce({
        items: [makePr(100)],
        total_count: 200,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      })
      .mockReturnValueOnce(page2Deferred.promise)
      .mockReturnValueOnce(repoBDeferred.promise);

    const store = createForgeRemoteListStore({ listPullRequests });

    await store.selectRepo(GITLAB_REPO, "pull_requests");
    expect(store.pullRequests.items[0]?.number).toBe(100);

    // Start loading page 2 for repo A
    const staleLoadMore = store.loadMore("pull_requests");

    // Switch to repo B while repo A's page 2 is still in flight
    const repoBLoad = store.selectRepo(BITBUCKET_REPO, "pull_requests");

    // Repo A's stale page 2 resolves first — must be ignored
    page2Deferred.resolve({
      items: [makePr(99)],
      total_count: 200,
      has_more: false,
      next_cursor: null,
      truncated: false,
    });
    await staleLoadMore;

    expect(store.repo).toEqual(BITBUCKET_REPO);
    expect(store.pullRequests.items).toEqual([]);

    // Repo B resolves cleanly
    repoBDeferred.resolve({
      items: [makePr(7)],
      total_count: 12,
      has_more: true,
      next_cursor: "https://api.bitbucket.org/2.0/repositories/acme/web/pullrequests?page=2",
      truncated: true,
    });
    await repoBLoad;

    expect(store.pullRequests.items.map((p) => p.number)).toEqual([7]);
    expect(store.pullRequests.totalCount).toBe(12);
    expect(store.pullRequests.pagesLoaded).toBe(1);
  });

  it("formats counts gracefully when upstream omits total_count", () => {
    const pageWithoutTotal = {
      items: [makePr(1), makePr(2)],
      totalCount: null,
      hasMore: true,
      nextCursor: "2",
      truncated: true,
      pagesLoaded: 1,
      loading: false,
      loadingMore: false,
      loaded: true,
      error: null,
      expanded: false,
    };
    expect(formatRemoteTabCount(pageWithoutTotal)).toBe("2+");
    expect(formatRemoteSectionStatus(pageWithoutTotal)).toBe("Showing 2 loaded (more available)");
    expect(formatLoadMoreLabel(pageWithoutTotal, 30)).toBe("Load more");
  });
});
