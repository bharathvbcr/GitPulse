import { describe, expect, it } from "vitest";
import {
  buildDiscussionTimeline,
  checkStatusClass,
  formatByteCount,
  reviewStateLabel,
  reviewStateTone,
  shouldExpandChecksByDefault,
  shouldExpandDiscussionByDefault,
} from "./prOverview";

describe("prOverview helpers", () => {
  it("merges comments and reviews chronologically while preserving relative order on ties", () => {
    const timeline = buildDiscussionTimeline(
      [
        { author: "bob", body: "Second comment", created_at: "2026-12-01T12:00:00Z", url: "https://example.com/c2" },
        { author: "ada", body: "First comment", created_at: "2026-12-01T10:00:00Z", url: "https://example.com/c1" },
      ],
      [
        {
          author: "carol",
          state: "CHANGES_REQUESTED",
          body: "Please add tests",
          submitted_at: "2026-12-01T11:00:00Z",
          url: "https://example.com/r1",
        },
      ],
    );
    expect(timeline.map((e) => `${e.kind}:${e.author}`)).toEqual([
      "comment:ada",
      "review:carol",
      "comment:bob",
    ]);
    expect(timeline[1]?.state).toBe("CHANGES_REQUESTED");
  });

  it("expands Checks by default only when at least one check failed", () => {
    expect(shouldExpandChecksByDefault([])).toBe(false);
    expect(
      shouldExpandChecksByDefault([
        { name: "lint", workflow_name: "CI", status: "success", conclusion: "SUCCESS", url: "", run_id: 1, job_id: null },
      ]),
    ).toBe(false);
    expect(
      shouldExpandChecksByDefault([
        { name: "test", workflow_name: "CI", status: "failure", conclusion: "FAILURE", url: "", run_id: 2, job_id: null },
      ]),
    ).toBe(true);
  });

  it("collapses Recent discussion by default when empty, long, or truncated", () => {
    expect(shouldExpandDiscussionByDefault(0, false)).toBe(false);
    expect(shouldExpandDiscussionByDefault(1, false)).toBe(true);
    expect(shouldExpandDiscussionByDefault(3, false)).toBe(true);
    expect(shouldExpandDiscussionByDefault(4, false)).toBe(false);
    expect(shouldExpandDiscussionByDefault(2, true)).toBe(false);
  });

  it("maps check status classes, review labels/tones, and byte sizes", () => {
    expect(checkStatusClass("failure")).toBe("text-danger");
    expect(checkStatusClass("pending")).toBe("text-warn");
    expect(checkStatusClass("success")).toBe("text-ok");
    expect(checkStatusClass("neutral")).toBe("text-textMuted");

    expect(reviewStateLabel("CHANGES_REQUESTED")).toBe("changes requested");
    expect(reviewStateTone("CHANGES_REQUESTED")).toBe("danger");
    expect(reviewStateTone("APPROVED")).toBe("ok");

    expect(formatByteCount(512)).toBe("512 B");
    expect(formatByteCount(128 * 1024)).toBe("128 KiB");
    expect(formatByteCount(2 * 1024 * 1024)).toBe("2 MiB");
  });
});
