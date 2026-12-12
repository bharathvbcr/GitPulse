import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createPullRequestDetailCache } from "./prDetailCache";
import {
  createPrPreviewController,
  EMPTY_PR_PREVIEW_STATE,
  excerptPrBody,
  formatCheckCounts,
  formatMergeability,
  PR_PREVIEW_DELAY_MS,
  type PrPreviewState,
} from "./prPreview";
import type { PullRequestDetail, PullRequestInfo } from "./types";

function makePr(number: number, updated_at = "2026-12-01T10:00:00Z"): PullRequestInfo {
  return {
    number,
    title: `Pull request #${number}`,
    state: "OPEN",
    head_ref: `feat/pr-${number}`,
    base_ref: "main",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    ci_status: "success",
    created_at: "2026-12-01T08:00:00Z",
    updated_at,
    review_decision: "APPROVED",
    first_review_at: "2026-12-01T09:00:00Z",
    additions: 45,
    deletions: 12,
    changed_files: 3,
    author: "octocat",
    labels: ["frontend", "ux"],
    comment_count: 2,
    checks_total: 4,
    checks_passed: 4,
    checks_failed: 0,
    checks_pending: 0,
  };
}

function makeDetail(number: number): PullRequestDetail {
  return {
    number,
    title: `Pull request #${number}`,
    state: "OPEN",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    author: "octocat",
    head_ref: `feat/pr-${number}`,
    base_ref: "main",
    head_oid: "b".repeat(40),
    body: `Detailed description for PR #${number}.`,
    body_truncated: false,
    additions: 45,
    deletions: 12,
    changed_files: 3,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "APPROVED",
    ci_status: "success",
  };
}

describe("createPrPreviewController", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("fires zero fetches when sweeping across 30 rows faster than 250 ms", () => {
    const cache = createPullRequestDetailCache();
    const fetchDetail = vi.fn();
    let latest: PrPreviewState = EMPTY_PR_PREVIEW_STATE;

    const controller = createPrPreviewController({
      cache,
      fetchDetail,
      onChange: (state) => {
        latest = state;
      },
    });

    for (let i = 1; i <= 30; i += 1) {
      controller.schedule("/repo", makePr(i));
      vi.advanceTimersByTime(50);
    }
    controller.dismiss();
    vi.advanceTimersByTime(500);

    expect(fetchDetail).not.toHaveBeenCalled();
    expect(latest.pr).toBeNull();
  });

  it("opens with local stats at 250 ms and hydrates detail from one fetch, then serves cache hits with zero fetches", async () => {
    const cache = createPullRequestDetailCache();
    const detail = makeDetail(15);
    let resolveFetch!: (value: PullRequestDetail) => void;
    const fetchDetail = vi.fn(
      (repoPath: string, number: number, updatedAt: string) =>
        cache.getOrFetch(
          repoPath,
          number,
          updatedAt,
          () =>
            new Promise<PullRequestDetail>((resolve) => {
              resolveFetch = resolve;
            }),
        ),
    );

    let latest: PrPreviewState = EMPTY_PR_PREVIEW_STATE;
    const controller = createPrPreviewController({
      cache,
      fetchDetail,
      onChange: (state) => {
        latest = state;
      },
    });

    const pr = makePr(15);
    controller.schedule("/repo", pr);
    vi.advanceTimersByTime(PR_PREVIEW_DELAY_MS - 1);
    expect(latest.pr).toBeNull();
    expect(fetchDetail).not.toHaveBeenCalled();

    vi.advanceTimersByTime(1);
    expect(latest.pr?.number).toBe(15);
    expect(latest.loading).toBe(true);
    expect(latest.detail).toBeNull();
    expect(fetchDetail).toHaveBeenCalledTimes(1);

    resolveFetch(detail);
    await vi.waitFor(() => {
      expect(latest.loading).toBe(false);
    });
    expect(latest.detail).toEqual(detail);
    expect(latest.error).toBeNull();

    // Dismiss and hover again: cache hit renders immediately at 250 ms with 0 IPC calls.
    controller.dismiss();
    expect(latest.pr).toBeNull();

    controller.schedule("/repo", pr);
    vi.advanceTimersByTime(PR_PREVIEW_DELAY_MS);
    expect(latest.pr?.number).toBe(15);
    expect(latest.loading).toBe(false);
    expect(latest.detail).toEqual(detail);
    expect(fetchDetail).toHaveBeenCalledTimes(1);
  });

  it("cancels stale in-flight requests on row change or dismiss", async () => {
    const cache = createPullRequestDetailCache();
    const resolvers = new Map<number, (detail: PullRequestDetail) => void>();
    const fetchDetail = vi.fn((_repo: string, number: number) => {
      return new Promise<PullRequestDetail>((resolve) => {
        resolvers.set(number, resolve);
      });
    });

    let latest: PrPreviewState = EMPTY_PR_PREVIEW_STATE;
    const controller = createPrPreviewController({
      cache,
      fetchDetail,
      onChange: (state) => {
        latest = state;
      },
    });

    controller.schedule("/repo", makePr(1));
    vi.advanceTimersByTime(PR_PREVIEW_DELAY_MS);
    expect(latest.pr?.number).toBe(1);
    expect(fetchDetail).toHaveBeenCalledTimes(1);

    // Move to PR #2 before PR #1 finishes.
    controller.schedule("/repo", makePr(2));
    vi.advanceTimersByTime(PR_PREVIEW_DELAY_MS);
    expect(latest.pr?.number).toBe(2);
    expect(fetchDetail).toHaveBeenCalledTimes(2);

    // PR #1 resolves late — must be ignored.
    resolvers.get(1)?.(makeDetail(1));
    await Promise.resolve();
    expect(latest.pr?.number).toBe(2);
    expect(latest.detail).toBeNull();

    // PR #2 resolves — populates state.
    resolvers.get(2)?.(makeDetail(2));
    await vi.waitFor(() => {
      expect(latest.detail?.number).toBe(2);
    });
  });

  it("keeps local PullRequestInfo stats visible when preview fetch fails", async () => {
    const cache = createPullRequestDetailCache();
    const fetchDetail = vi.fn().mockRejectedValue(new Error("network offline"));
    let latest: PrPreviewState = EMPTY_PR_PREVIEW_STATE;

    const controller = createPrPreviewController({
      cache,
      fetchDetail,
      onChange: (state) => {
        latest = state;
      },
    });

    const pr = makePr(99);
    controller.schedule("/repo", pr);
    vi.advanceTimersByTime(PR_PREVIEW_DELAY_MS);

    await vi.waitFor(() => {
      expect(latest.loading).toBe(false);
    });
    expect(latest.pr).toEqual(pr);
    expect(latest.detail).toBeNull();
    expect(latest.error).toBeTruthy();
  });
});

describe("preview formatting helpers", () => {
  it("excerpts markdown bodies cleanly", () => {
    const body = "## Summary\n\nAdds [inline stats](https://example.com) and ```ts\ncode()\n``` for PR rows.";
    expect(excerptPrBody(body, 220)).toBe("Summary Adds inline stats and [code] for PR rows.");
    expect(excerptPrBody("   ")).toBe("");
    expect(excerptPrBody("word ".repeat(60), 40).endsWith("…")).toBe(true);
  });

  it("formats mergeability states into semantic tones", () => {
    expect(formatMergeability("CONFLICTING", "DIRTY")).toEqual({ label: "Conflicts", tone: "danger" });
    expect(formatMergeability("MERGEABLE", "CLEAN")).toEqual({ label: "Mergeable · clean", tone: "ok" });
    expect(formatMergeability("MERGEABLE", "BLOCKED")).toEqual({ label: "Mergeable · blocked", tone: "warn" });
    expect(formatMergeability("UNKNOWN", "")).toEqual({ label: "Mergeability checking", tone: "neutral" });
  });

  it("formats check rollup counts when present", () => {
    expect(formatCheckCounts(makePr(1))).toBe("4/4 passed");
    expect(
      formatCheckCounts({ ...makePr(1), checks_total: 5, checks_passed: 3, checks_failed: 1, checks_pending: 1 }),
    ).toBe("3/5 passed · 1 failed · 1 pending");
    expect(formatCheckCounts({ ...makePr(1), checks_total: 0 })).toBeNull();
  });
});
