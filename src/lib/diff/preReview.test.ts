import { beforeEach, describe, expect, it } from "vitest";
import {
  filterPreReviewFindings,
  findingBasename,
  findingLocationLabel,
  formatPreReviewBytes,
  formatPreReviewFindingAsCommentNote,
  promoteFindingToReviewComment,
  type PreReviewFinding,
} from "./preReview";
import {
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  reviewCommentsStore,
} from "./reviewComments";

const SAMPLE_FINDINGS: PreReviewFinding[] = [
  {
    id: "pre-review-0",
    file_path: "src-tauri/src/commands/assist.rs",
    start_line: 295,
    end_line: 295,
    side: "new",
    severity: "critical",
    category: "error-handling",
    title: "Missing route fallback warning on empty reply",
    body: "When the upstream assistant returns an empty reply, the router silently falls back without logging a warning.",
    suggestion: "Log a warning before returning AssistReply::fallback.",
    anchor_status: "line",
  },
  {
    id: "pre-review-1",
    file_path: "src-tauri/src/commands/assist.rs",
    start_line: null,
    end_line: null,
    side: "new",
    severity: "high",
    category: "bug",
    title: "File-level retry configuration concern",
    body: "Retry budget is not configurable per route.",
    anchor_status: "file",
  },
  {
    id: "pre-review-2",
    file_path: "",
    start_line: null,
    end_line: null,
    side: "new",
    severity: "medium",
    category: "correctness",
    title: "General note",
    body: "Verify telemetry fields match.",
    anchor_status: "unanchored",
  },
];

describe("preReview helpers", () => {
  const scope = "test:pre-review-scope";

  beforeEach(() => {
    reviewCommentsStore.clearScope(scope);
  });

  it("filters findings by severity and dismissed ids", () => {
    const dismissed = new Set<string>(["pre-review-1"]);
    expect(filterPreReviewFindings(SAMPLE_FINDINGS, "all", dismissed).map((f) => f.id)).toEqual([
      "pre-review-0",
      "pre-review-2",
    ]);
    expect(filterPreReviewFindings(SAMPLE_FINDINGS, "critical", dismissed).map((f) => f.id)).toEqual([
      "pre-review-0",
    ]);
    expect(filterPreReviewFindings(SAMPLE_FINDINGS, "high", dismissed)).toEqual([]);
  });

  it("formats locations, basenames, and byte counts", () => {
    expect(findingBasename("src-tauri/src/commands/assist.rs")).toBe("assist.rs");
    expect(findingBasename("")).toBe("General");
    expect(findingLocationLabel(SAMPLE_FINDINGS[0])).toBe("L295");
    expect(findingLocationLabel(SAMPLE_FINDINGS[1])).toBe("File");
    expect(findingLocationLabel(SAMPLE_FINDINGS[2])).toBe("General");
    expect(formatPreReviewBytes(512)).toBe("512 B");
    expect(formatPreReviewBytes(18 * 1024)).toBe("18 KB");
  });

  it("promotes a finding into reviewCommentsStore and dispatches via dispatchReviewCommentsToAgent", async () => {
    const promoted = promoteFindingToReviewComment(
      scope,
      SAMPLE_FINDINGS[0],
      "+ Ok(_) => return Ok(AssistReply::fallback(&payload.intent)),",
    );
    expect(promoted).not.toBeNull();
    expect(promoted?.filePath).toBe("src-tauri/src/commands/assist.rs");
    expect(promoted?.startLine).toBe(295);
    expect(promoted?.endLine).toBe(295);
    expect(promoted?.note).toContain("[Critical] Missing route fallback warning on empty reply");
    expect(promoted?.note).toContain("Suggestion: Log a warning before returning AssistReply::fallback.");

    const stored = reviewCommentsStore.forScope(scope);
    expect(stored).toHaveLength(1);

    const prompt = formatReviewCommentsForAgent(stored, { label: "working tree" });
    expect(prompt).toContain("src-tauri/src/commands/assist.rs:295");
    expect(prompt).toContain("Missing route fallback warning on empty reply");

    let sentText = "";
    const dispatch = await dispatchReviewCommentsToAgent(
      stored,
      { target: "terminal", checkout: "/repo", label: "working tree" },
      {
        sendToTerminal: async (text) => {
          sentText = text;
          return true;
        },
        sendToMavi: () => {},
      },
    );
    expect(dispatch.sent).toBe(true);
    expect(sentText).toContain("Missing route fallback warning on empty reply");
  });

  it("promotes file-level and unanchored findings safely into reviewCommentsStore", () => {
    const fileComment = promoteFindingToReviewComment(scope, SAMPLE_FINDINGS[1]);
    expect(fileComment?.filePath).toBe("src-tauri/src/commands/assist.rs");
    expect(fileComment?.startLine).toBe(1);
    expect(fileComment?.note).toContain("(file-level)");

    const generalComment = promoteFindingToReviewComment(scope, SAMPLE_FINDINGS[2]);
    expect(generalComment?.filePath).toBe("(general)");
    expect(generalComment?.startLine).toBe(1);
    expect(generalComment?.note).toContain("(general)");
    expect(formatPreReviewFindingAsCommentNote(SAMPLE_FINDINGS[2])).toContain("[Medium] (general)");
  });
});
