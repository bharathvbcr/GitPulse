import { describe, expect, it } from "vitest";
import {
  buildActivityTimeline,
  canFetchCheckLog,
  checkOutcome,
  checkStatusLabel,
  checkStatusTone,
  formatByteSize,
  isCheckFailed,
  reviewStateLabel,
  reviewStateTone,
} from "./prDetailView";
import type { PullRequestCheck, PullRequestComment, PullRequestReview } from "./types";

function makeCheck(overrides: Partial<PullRequestCheck> = {}): PullRequestCheck {
  return {
    name: "CI / test",
    status: "COMPLETED",
    conclusion: "SUCCESS",
    workflow_name: "CI",
    details_url: "https://github.com/acme/gitpulse/actions/runs/42/job/1",
    run_id: 42,
    ...overrides,
  };
}

describe("prDetailView check helpers", () => {
  it("classifies passing, failing, pending, neutral, and unknown checks", () => {
    expect(checkOutcome(makeCheck({ conclusion: "SUCCESS" }))).toBe("success");
    expect(checkOutcome(makeCheck({ conclusion: "FAILURE" }))).toBe("failure");
    expect(checkOutcome(makeCheck({ conclusion: "TIMED_OUT" }))).toBe("failure");
    expect(checkOutcome(makeCheck({ status: "IN_PROGRESS", conclusion: "" }))).toBe("pending");
    expect(checkOutcome(makeCheck({ conclusion: "SKIPPED" }))).toBe("neutral");
    expect(checkOutcome(makeCheck({ status: "", conclusion: "" }))).toBe("unknown");

    expect(checkStatusLabel(makeCheck({ conclusion: "TIMED_OUT" }))).toBe("timed out");
    expect(checkStatusTone(makeCheck({ conclusion: "FAILURE" }))).toBe("danger");
    expect(checkStatusTone(makeCheck({ status: "QUEUED", conclusion: "" }))).toBe("warn");
    expect(checkStatusTone(makeCheck({ conclusion: "SUCCESS" }))).toBe("ok");
  });

  it("allows inline failure log fetching only for failed Actions checks with a positive run ID", () => {
    expect(canFetchCheckLog(makeCheck({ conclusion: "FAILURE", run_id: 123 }))).toBe(true);
    expect(canFetchCheckLog(makeCheck({ conclusion: "SUCCESS", run_id: 123 }))).toBe(false);
    expect(canFetchCheckLog(makeCheck({ conclusion: "FAILURE", run_id: null }))).toBe(false);
    expect(canFetchCheckLog(makeCheck({ conclusion: "FAILURE", run_id: 0 }))).toBe(false);
    expect(isCheckFailed(makeCheck({ conclusion: "FAILURE", run_id: null }))).toBe(true);
  });
});

describe("prDetailView activity timeline", () => {
  it("merges comments and reviews chronologically", () => {
    const comments: PullRequestComment[] = [
      {
        author: "grace",
        body: "First comment",
        created_at: "2026-12-09T10:00:00Z",
        url: "https://github.com/acme/gitpulse/pull/1#issuecomment-1",
      },
      {
        author: "ada",
        body: "Follow-up reply",
        created_at: "2026-12-09T12:00:00Z",
        url: "https://github.com/acme/gitpulse/pull/1#issuecomment-2",
      },
    ];
    const reviews: PullRequestReview[] = [
      {
        author: "linus",
        state: "CHANGES_REQUESTED",
        body: "Add unit test",
        submitted_at: "2026-12-09T11:00:00Z",
        url: "https://github.com/acme/gitpulse/pull/1#pullrequestreview-1",
      },
    ];

    const timeline = buildActivityTimeline(comments, reviews);
    expect(timeline.map((e) => `${e.kind}:${e.author}`)).toEqual([
      "comment:grace",
      "review:linus",
      "comment:ada",
    ]);
    expect(reviewStateLabel("CHANGES_REQUESTED")).toBe("changes requested");
    expect(reviewStateTone("CHANGES_REQUESTED")).toBe("danger");
    expect(reviewStateTone("APPROVED")).toBe("ok");
  });

  it("formats byte sizes cleanly", () => {
    expect(formatByteSize(0)).toBe("0 B");
    expect(formatByteSize(512)).toBe("512 B");
    expect(formatByteSize(256 * 1024)).toBe("256 KiB");
    expect(formatByteSize(1.5 * 1024 * 1024)).toBe("1.5 MiB");
  });
});
