import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import {
  readAttemptReview,
  recordAttemptReview,
  reviewSummary,
  runAttemptByokPreReview,
  runAttemptPreReviewScan,
  setReviewGate,
  type AttemptReview,
} from "./attemptReview";
import type { PreReviewReport } from "../github/types";
vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);
const view: AttemptReview = { run_id: "run", branch: "gitpulse/fix-1234abcd", base_oid: "a".repeat(40), head_oid: "b".repeat(40), files_changed: 2, ended: true, review: { status: "unreviewed" }, gate_on: true, gate_error: null };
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
  it("supports Tier 1 pre-review scan, Tier 2 BYOK run, and attaching preReview to change_review", async () => {
    const report: PreReviewReport = {
      mode: "inspect",
      read_only: true,
      branch: "gitpulse/fix-1234abcd",
      base_oid: "a".repeat(40),
      head_oid: "b".repeat(40),
      recommendation: "request_changes",
      counts: { warning: 1 },
      findings: [
        {
          file: "src/app.ts",
          line: 10,
          severity: "warning",
          category: "correctness",
          message: "Check null case",
          redacted: false,
          source: "byok_inspect",
        },
      ],
      truncated: false,
      redactions_applied: 0,
      degraded: false,
      byok_backend: "manvi",
      byok_degraded: false,
    };
    native.mockResolvedValueOnce(report);
    await runAttemptPreReviewScan({
      branch: "gitpulse/fix-1234abcd",
      baseOid: "a".repeat(40),
      headOid: "b".repeat(40),
      diffText: "diff --git a/x b/x",
      repoPath: "/repo",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_pre_review_scan", {
      branch: "gitpulse/fix-1234abcd",
      baseOid: "a".repeat(40),
      headOid: "b".repeat(40),
      diffText: "diff --git a/x b/x",
      repoPath: "/repo",
    });

    native.mockResolvedValueOnce(report);
    await runAttemptByokPreReview({
      branch: "gitpulse/fix-1234abcd",
      repo_path: "/repo",
      base_oid: "a".repeat(40),
      head_oid: "b".repeat(40),
      diff_text: "diff --git a/x b/x",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_pre_review_byok_run", {
      request: {
        branch: "gitpulse/fix-1234abcd",
        repo_path: "/repo",
        base_oid: "a".repeat(40),
        head_oid: "b".repeat(40),
        diff_text: "diff --git a/x b/x",
      },
    });

    native.mockResolvedValueOnce(view);
    await recordAttemptReview("run", "request_changes", "fix warning", report);
    expect(native).toHaveBeenLastCalledWith("cmd_attempt_review_record", {
      runId: "run",
      decision: "request_changes",
      note: "fix warning",
      preReview: report,
    });
  });
  it("says which range a review covers and when it went stale", () => {
    expect(reviewSummary(view)).toBe(`Not reviewed: gitpulse/fix-1234abcd @ ${"b".repeat(12)} (2 files since ${"a".repeat(12)}).`);
    expect(reviewSummary({ ...view, ended: false })).toMatch(/^Reviewable once the run ends/);
    expect(reviewSummary({ ...view, review: { status: "stale", reviewed_head: "c".repeat(40) } })).toMatch(/Approved at c{12}, but the branch has moved/);
    expect(reviewSummary({ ...view, review: { status: "changes_requested", note: "add a test" } })).toMatch(/Note: add a test$/);
  });
});
