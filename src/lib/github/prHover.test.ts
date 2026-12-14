import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { PR_HOVER_DELAY_MS, createPrHover } from "./prHover";
import type { PullRequestPreview } from "./types";

function makePreview(number: number): PullRequestPreview {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    is_draft: false,
    author: "octocat",
    head_ref: `feat/pr-${number}`,
    base_ref: "main",
    head_oid: "deadbeef1234",
    body_excerpt: "Short summary of the change.",
    body_truncated: false,
    additions: 42,
    deletions: 7,
    changed_files: 3,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "APPROVED",
    ci_status: "success",
    cached: false,
  };
}

describe("createPrHover", () => {
  it("enforces a 350 ms dwell delay before fetching and caches resolved previews", async () => {
    vi.useFakeTimers();
    const fetchPreview = vi.fn(async (_repo: string, num: number) => makePreview(num));
    const ctrl = createPrHover({ fetchPreview });

    ctrl.show("/repo", 101);
    expect(get(ctrl)).toBeNull();

    await vi.advanceTimersByTimeAsync(PR_HOVER_DELAY_MS - 10);
    expect(fetchPreview).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(20);
    expect(fetchPreview).toHaveBeenCalledTimes(1);
    expect(fetchPreview).toHaveBeenCalledWith("/repo", 101);
    const ready = get(ctrl);
    expect(ready?.state).toBe("ready");
    if (ready?.state === "ready") {
      expect(ready.preview.number).toBe(101);
    }

    // Hiding and re-hovering serves from cache without refetching.
    ctrl.hide();
    expect(get(ctrl)).toBeNull();
    ctrl.show("/repo", 101);
    expect(fetchPreview).toHaveBeenCalledTimes(1);
    expect(get(ctrl)?.state).toBe("ready");
    vi.useRealTimers();
  });

  it("drops superseded hovers when sweeping across rows before dwell completes", async () => {
    vi.useFakeTimers();
    const fetchPreview = vi.fn(async (_repo: string, num: number) => makePreview(num));
    const ctrl = createPrHover({ fetchPreview });

    ctrl.show("/repo", 1);
    await vi.advanceTimersByTimeAsync(100);
    ctrl.show("/repo", 2);
    await vi.advanceTimersByTimeAsync(100);
    ctrl.show("/repo", 3);
    await vi.advanceTimersByTimeAsync(PR_HOVER_DELAY_MS + 10);

    expect(fetchPreview).toHaveBeenCalledTimes(1);
    expect(fetchPreview).toHaveBeenCalledWith("/repo", 3);
    const state = get(ctrl);
    expect(state?.state).toBe("ready");
    if (state?.state === "ready") {
      expect(state.preview.number).toBe(3);
    }
    vi.useRealTimers();
  });

  it("surfaces errors without caching failures", async () => {
    vi.useFakeTimers();
    const fetchPreview = vi
      .fn<(_repo: string, num: number) => Promise<PullRequestPreview>>()
      .mockRejectedValueOnce(new Error("gh rate limit"))
      .mockResolvedValueOnce(makePreview(55));
    const ctrl = createPrHover({ fetchPreview });

    ctrl.show("/repo", 55);
    await vi.advanceTimersByTimeAsync(PR_HOVER_DELAY_MS + 10);
    const failed = get(ctrl);
    expect(failed?.state).toBe("error");

    ctrl.hide();
    ctrl.show("/repo", 55);
    await vi.advanceTimersByTimeAsync(PR_HOVER_DELAY_MS + 10);
    expect(fetchPreview).toHaveBeenCalledTimes(2);
    expect(get(ctrl)?.state).toBe("ready");
    vi.useRealTimers();
  });
});
