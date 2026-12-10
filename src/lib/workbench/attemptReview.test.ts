import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { formatReviewCommentsForAgent } from "../diff/reviewComments";
import {
  acknowledgeAttemptPreReview,
  preReviewFindingsToComments,
  readAttemptReview,
  recordAttemptReview,
  retryAttemptPreReview,
  reviewSummary,
  setPreReviewGate,
  setReviewGate,
  severityCounts,
  unacknowledgedCriticalCount,
  type AttemptPreReview,
  type AttemptReview,
} from "./attemptReview";
vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);
const view: AttemptReview = {
  run_id: "run",
  branch: "gitpulse/fix-1234abcd",
  base_oid: "a".repeat(40),
  head_oid: "b".repeat(40),
  files_changed: 2,
  ended: true,
  review: { status: "unreviewed" },
  gate_on: true,
  gate_error: null,
  pre_review_on: true,
  pre_review: null,
};
beforeEach(() => native.mockReset());
describe("attempt review", () => {
  it("names only the run and the decision, and never sends an empty note", async () => {
    native.mockResolvedValue(view);
    await readAttemptReview("run");
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_review", { runId: "run" });
    await recordAttemptReview("run", "approve", "  ");
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_review_record", { runId: "run", decision: "approve", note: null });
    await recordAttemptReview("run", "merge_unreviewed", " hotfix ");
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_review_record", { runId: "run", decision: "merge_unreviewed", note: "hotfix" });
    await setReviewGate("/repo", true);
    expect(native).toHaveBeenLastCalledWith("cmd_review_gate_save", { repoPath: "/repo", enabled: true });
  });
  it("says which range a review covers and when it went stale", () => {
    expect(reviewSummary(view)).toBe(`Not reviewed: gitpulse/fix-1234abcd @ ${"b".repeat(12)} (2 files since ${"a".repeat(12)}).`);
    expect(reviewSummary({ ...view, ended: false })).toMatch(/^Reviewable once the run ends/);
    expect(reviewSummary({ ...view, review: { status: "stale", reviewed_head: "c".repeat(40) } })).toMatch(/Approved at c{12}, but the branch has moved/);
    expect(reviewSummary({ ...view, review: { status: "changes_requested", note: "add a test" } })).toMatch(/Note: add a test$/);
  });
  it("wires pre-review toggle, retry, and acknowledge commands", async () => {
    native.mockResolvedValue(view);
    await setPreReviewGate("/repo", true);
    expect(native).toHaveBeenLastCalledWith("cmd_pre_review_gate_save", { repoPath: "/repo", enabled: true });
    await retryAttemptPreReview("run");
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_pre_review_retry", { runId: "run" });
    await acknowledgeAttemptPreReview("run", "finding-1", true);
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_pre_review_acknowledge", { runId: "run", findingId: "finding-1", acknowledged: true });
  });
  it("counts unacknowledged critical findings and formats findings for agent dispatch", () => {
    const preReview: AttemptPreReview = {
      run_id: "run",
      base_oid: "a".repeat(40),
      head_oid: "b".repeat(40),
      status: "completed",
      summary: "Found 2 issues.",
      findings: [
        { id: "finding-1", file_path: "src/auth.rs", line: 42, end_line: 45, severity: "critical", title: "Missing expiry check", detail: "Reject expired tokens.", acknowledged: false },
        { id: "finding-2", file_path: "src/main.rs", line: 88, severity: "medium", title: "Redundant clone", detail: "Borrow &str.", acknowledged: false },
      ],
      model: "qwen",
      warnings: [],
      error: null,
      updated_at_ms: 1000,
    };
    expect(unacknowledgedCriticalCount(preReview)).toBe(1);
    expect(unacknowledgedCriticalCount({ ...preReview, status: "stale" })).toBe(0);
    expect(unacknowledgedCriticalCount({
      ...preReview,
      findings: preReview.findings.map((f) => ({ ...f, acknowledged: true })),
    })).toBe(0);
    expect(severityCounts(preReview.findings)).toEqual([
      { severity: "critical", label: "Critical", count: 1 },
      { severity: "medium", label: "Medium", count: 1 },
    ]);

    const prompt = formatReviewCommentsForAgent(
      preReviewFindingsToComments(preReview.findings, "attempt:run:bbbb"),
      { label: "pre-review" },
    );
    expect(prompt).toContain("src/auth.rs:42-45");
    expect(prompt).toContain("[CRITICAL] Missing expiry check: Reject expired tokens.");
    expect(prompt).toContain("src/main.rs:88");
  });
});
