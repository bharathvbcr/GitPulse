import { beforeEach, describe, expect, it } from "vitest";
import {
  applyPreReviewEvent,
  createInitialPreReviewState,
  filterPreReviewFindings,
  formatElapsedSeconds,
  formatTokenCount,
  promoteFindingToReviewComment,
  type PreReviewFinding,
  type PreReviewProgressEvent,
} from "../preReviewAgent";
import {
  formatReviewCommentsForAgent,
  reviewCommentsStore,
} from "../../diff/reviewComments";

const sampleFinding: PreReviewFinding = {
  id: "prf-1-84",
  filePath: "src/lib/diff/unifiedPatch.ts",
  startLine: 84,
  endLine: 92,
  severity: "critical",
  confidence: "verified",
  category: "correctness",
  title: "Context lines drift line anchors",
  description:
    "Context lines increment cursor without advancing oldLineNumber or newLineNumber.",
  snippet: "+ } else {\n+   cursor += 1; continue;",
  evidenceSummary: "Called by PullRequestDetail.svelte:226",
  verificationTrace: [
    {
      tool: "read_file_range",
      summary: "Read src/lib/diff/unifiedPatch.ts:79-97",
      filePath: "src/lib/diff/unifiedPatch.ts",
      lineRange: "79-97",
      snippet: "84 | if (prefix === '+') {",
    },
    {
      tool: "search_symbol",
      summary: "Found 1 cross-file reference for 'parseUnifiedHunk'",
      filePath: "src/lib/components/github/PullRequestDetail.svelte",
      lineRange: "226",
      snippet: "PullRequestDetail.svelte:226 | renderInlineCommentAnchor(hunk.entries)",
    },
  ],
};

describe("preReviewAgent", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("test:scope");
  });

  it("reduces streaming progress, partial findings, and completion cleanly", () => {
    let state = createInitialPreReviewState();
    state = { ...state, runId: "run-42", running: true, stage: "partitioning" };

    const scanEv: PreReviewProgressEvent = {
      runId: "run-42",
      stage: "scanning",
      message: "Scanning 12 files (chunk 1/2)",
      filesScanned: 6,
      filesTotal: 12,
      candidatesFound: 4,
      candidatesVerified: 0,
      toolCallsUsed: 0,
      toolCallsLimit: 16,
      promptTokens: 800,
      completionTokens: 200,
      elapsedMs: 1200,
      falsePositivesFiltered: 0,
    };
    state = applyPreReviewEvent(state, scanEv);
    expect(state.stage).toBe("scanning");
    expect(state.filesScanned).toBe(6);
    expect(state.running).toBe(true);

    const partialEv: PreReviewProgressEvent = {
      ...scanEv,
      stage: "verifying",
      message: "Verified finding in src/lib/diff/unifiedPatch.ts:84",
      candidatesVerified: 1,
      toolCallsUsed: 3,
      finding: sampleFinding,
    };
    state = applyPreReviewEvent(state, partialEv);
    expect(state.findings).toHaveLength(1);
    expect(state.findings[0].id).toBe("prf-1-84");

    // Ignores events from unrelated runs.
    state = applyPreReviewEvent(state, { ...partialEv, runId: "other-run", stage: "failed" });
    expect(state.stage).toBe("verifying");

    // Cancellation preserves partial findings and stops running.
    state = applyPreReviewEvent(state, {
      ...partialEv,
      stage: "cancelled",
      finding: null,
      report: {
        runId: "run-42",
        findings: [sampleFinding],
        filesScanned: 12,
        candidatesFound: 4,
        falsePositivesFiltered: 2,
        toolCallsUsed: 11,
        promptTokens: 2400,
        completionTokens: 600,
        elapsedMs: 14200,
        cancelled: true,
        warnings: [],
      },
    });
    expect(state.running).toBe(false);
    expect(state.stage).toBe("cancelled");
    expect(state.findings).toHaveLength(1);
    expect(state.falsePositivesFiltered).toBe(2);
  });

  it("filters findings by severity, confidence, and dismissed ids", () => {
    const second: PreReviewFinding = {
      ...sampleFinding,
      id: "prf-2-74",
      severity: "high",
      confidence: "likely",
      startLine: 74,
      endLine: 75,
    };
    const all = [sampleFinding, second];
    expect(filterPreReviewFindings(all, { severity: "critical" })).toEqual([sampleFinding]);
    expect(filterPreReviewFindings(all, { confidence: "likely" })).toEqual([second]);
    expect(
      filterPreReviewFindings(all, { dismissedIds: new Set(["prf-1-84"]) }),
    ).toEqual([second]);
  });

  it("promotes verified findings into reviewCommentsStore and formats for agent dispatch", () => {
    const added = promoteFindingToReviewComment("test:scope", sampleFinding);
    expect(added).not.toBeNull();
    const list = reviewCommentsStore.forScope("test:scope");
    expect(list).toHaveLength(1);
    expect(list[0].filePath).toBe("src/lib/diff/unifiedPatch.ts");
    expect(list[0].startLine).toBe(84);
    expect(list[0].endLine).toBe(92);
    expect(list[0].note).toContain("[CRITICAL · Verified]");
    expect(list[0].note).toContain("Evidence: Called by PullRequestDetail.svelte:226");

    const prompt = formatReviewCommentsForAgent(list, { prNumber: 142 });
    expect(prompt).toContain("PR #142");
    expect(prompt).toContain("src/lib/diff/unifiedPatch.ts:84-92");
    expect(prompt).toContain("Context lines drift line anchors");
  });

  it("formats elapsed time and token counts cleanly", () => {
    expect(formatElapsedSeconds(450)).toBe("450ms");
    expect(formatElapsedSeconds(14200)).toBe("14.2s");
    expect(formatTokenCount(0, 0)).toBe("0 tok");
    expect(formatTokenCount(400, 150)).toBe("550 tok");
    expect(formatTokenCount(2400, 600)).toBe("3.0k tok");
  });
});
