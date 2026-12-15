import { describe, expect, it } from "vitest";
import {
  formatNanoUsd,
  isBlockingManviComment,
  isBlockingPreReviewFinding,
  isBlockingPrGateFinding,
  isPrGateDegraded,
  isPrGatePassed,
  manviCommentToCommentInput,
  preReviewFindingToCommentInput,
  prGateFindingToCommentInput,
  prGateToPreReviewReport,
  usdToNanoUsd,
  type ManviPrInlineComment,
  type PrGateLocalReport,
} from "./preReview";

function makePrGateReport(overrides: Partial<PrGateLocalReport> = {}): PrGateLocalReport {
  return {
    schema: "devcouncil.pr_gate/v1",
    outcome: "success",
    exit_code: 0,
    should_post: false,
    status_context: "devcouncil/pr-gate",
    status_state: "success",
    status_description: "0 blocking findings",
    mode: "local",
    base_sha: "1111111111111111111111111111111111111111",
    head_sha: "2222222222222222222222222222222222222222",
    merge_base_sha: "1111111111111111111111111111111111111111",
    error_code: "",
    summary: {
      changed_files: 1,
      blocking_findings: 0,
      advisory_findings: 0,
      hard_safety: 0,
      stub_allowed: 0,
      degraded: 0,
      notices: 0,
      sensitive_paths: 0,
      dependency_paths: 0,
      affected_tests: 0,
    },
    gates_run: ["diff_safety", "blast_qualification"],
    coverage: { measured: false, status: "unmeasured" },
    blast: {
      available: true,
      complete: true,
      head_sha: "2222222222222222222222222222222222222222",
      error: false,
      error_code: "",
      changed_files_count: 1,
      seeds_count: 1,
      impacted_count: 1,
      affected_tests: [],
      unattributed_count: 0,
      degraded: [],
      notices: [],
    },
    findings: [],
    stub_allowed: [],
    degraded: [],
    notices: [],
    sensitive_paths: [],
    dependency_paths: [],
    binary_available: true,
    ...overrides,
  };
}

describe("preReview helpers & fail-closed honesty", () => {
  it("never marks a missing binary, exit code 2, or degraded PR gate as passed", () => {
    const clean = makePrGateReport();
    expect(isPrGateDegraded(clean)).toBe(false);
    expect(isPrGatePassed(clean)).toBe(true);

    const missingBinary = makePrGateReport({ binary_available: false });
    expect(isPrGateDegraded(missingBinary)).toBe(true);
    expect(isPrGatePassed(missingBinary)).toBe(false);

    const exitTwo = makePrGateReport({ exit_code: 2, outcome: "error" });
    expect(isPrGateDegraded(exitTwo)).toBe(true);
    expect(isPrGatePassed(exitTwo)).toBe(false);

    const degradedFlag = makePrGateReport({
      degraded: [{ code: "blast_unavailable", path: "", message: "blast index missing" }],
    });
    expect(isPrGateDegraded(degradedFlag)).toBe(true);
    expect(isPrGatePassed(degradedFlag)).toBe(false);
  });

  it("converts USD spend caps to positive nano-USD and formats nano-USD", () => {
    expect(usdToNanoUsd(0.5)).toBe(500_000_000);
    expect(usdToNanoUsd(0)).toBe(0);
    expect(usdToNanoUsd(-1)).toBe(0);
    expect(usdToNanoUsd(Number.NaN)).toBe(0);

    expect(formatNanoUsd(0)).toBe("$0.00");
    expect(formatNanoUsd(500_000_000)).toBe("$0.50");
    expect(formatNanoUsd(1_200_000)).toBe("$0.0012");
  });

  it("maps PR gate and Manvi findings to review comment inputs and blocking predicates", () => {
    const gateFinding = {
      id: "F-1",
      gap_type: "secret_leak",
      severity: "critical",
      blocking: true,
      hard_safety: true,
      path: "src/config.ts",
      line: 42,
      message: "Hardcoded credential detected",
      evidence_redacted: "api_key = [REDACTED]",
    };
    expect(isBlockingPrGateFinding(gateFinding)).toBe(true);
    const gateComment = prGateFindingToCommentInput(gateFinding);
    expect(gateComment.filePath).toBe("src/config.ts");
    expect(gateComment.startLine).toBe(42);
    expect(gateComment.note).toContain("[PR Gate · hard-safety · secret_leak]");
    expect(gateComment.note).toContain("Hardcoded credential detected");

    const manviComment: ManviPrInlineComment = {
      path: "src/auth.ts",
      line: 17,
      side: "RIGHT",
      severity: "blocker",
      persona: "security",
      body: "Missing constant-time comparison for webhook token.",
    };
    expect(isBlockingManviComment(manviComment)).toBe(true);
    const queued = manviCommentToCommentInput(manviComment);
    expect(queued.filePath).toBe("src/auth.ts");
    expect(queued.startLine).toBe(17);
    expect(queued.side).toBe("new");
    expect(queued.note).toBe("Missing constant-time comparison for webhook token.");

    const scanFinding = {
      file: "src/db.ts",
      line: 9,
      severity: "critical" as const,
      category: "security" as const,
      message: "Possible SQL injection",
      suggestion: "Use bound parameters",
      redacted: false,
    };
    expect(isBlockingPreReviewFinding(scanFinding)).toBe(true);
    const scanComment = preReviewFindingToCommentInput(scanFinding);
    expect(scanComment.note).toContain("Suggestion: Use bound parameters");
  });

  it("converts blocking PR gate reports into deny PreReviewReports for local change_review", () => {
    const blocked = makePrGateReport({
      outcome: "fail",
      exit_code: 1,
      findings: [
        {
          id: "HS-1",
          gap_type: "secret_leak",
          severity: "critical",
          blocking: true,
          hard_safety: true,
          path: "src/secret.ts",
          line: 5,
          message: "Leaked token",
          evidence_redacted: "[REDACTED]",
        },
      ],
    });
    const report = prGateToPreReviewReport("feat/auth", blocked);
    expect(report.recommendation).toBe("deny");
    expect(report.read_only).toBe(true);
    expect(report.findings).toHaveLength(1);
    expect(report.findings[0]?.severity).toBe("critical");
    expect(report.findings[0]?.category).toBe("security");
  });
});
