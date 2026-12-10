import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ReviewInspectorPanel from "./ReviewInspectorPanel.svelte";
import type { ReviewComment } from "../diff/reviewComments";

const SAMPLE_COMMENTS: ReviewComment[] = [
  {
    id: "c1",
    scopeKey: "diff:/repo\u0000\u0000",
    filePath: "src/lib/diff/reviewComments.ts",
    startLine: 127,
    endLine: 158,
    side: "new",
    snippet: "+ const activeNotes = [];",
    note: "Ensure CRLF line endings are normalized before hashing.",
    createdAt: 1000,
  },
  {
    id: "c2",
    scopeKey: "diff:/repo\u0000\u0000",
    filePath: "src/lib/components/DiffViewer.svelte",
    startLine: 42,
    endLine: 51,
    side: "new",
    snippet: "+ scrollToLine(idx);",
    note: "Preserve scroll offset when toggling Unified/Split modes.",
    createdAt: 2000,
  },
];

describe("ReviewInspectorPanel", () => {
  it("renders file-grouped comments, range jump buttons, edit/delete actions, and handoff footer", () => {
    const { body } = render(ReviewInspectorPanel, {
      props: {
        comments: SAMPLE_COMMENTS,
        label: "worktree diff",
        activeCommentId: "c1",
        onJump: () => {},
        onUpdate: () => {},
        onRemove: () => {},
        onClear: () => {},
        onSend: () => {},
      },
    });

    expect(body).toContain('data-testid="review-inspector-panel"');
    expect(body).toContain("Review Inspector");
    expect(body).toContain("Saved to local session · 2 notes");
    expect(body).toContain("src/lib/diff/reviewComments.ts (1)");
    expect(body).toContain("src/lib/components/DiffViewer.svelte (1)");
    expect(body).toContain("L127-158");
    expect(body).toContain("L42-51");
    expect(body).toContain('data-testid="review-inspector-edit"');
    expect(body).toContain('data-testid="review-inspector-delete"');
    expect(body).toContain("Send all 2 comments to agent");
    expect(body).toContain("Send to Mavi");
    expect(body).toContain("Inline prompt:");
  });

  it("displays single-turn file handoff footer when bundle exceeds 8,192 bytes", () => {
    const oversized: ReviewComment[] = Array.from({ length: 18 }, (_, i) => ({
      id: `big-${i}`,
      scopeKey: "diff:/repo\u0000\u0000",
      filePath: `src/mod-${i % 3}.ts`,
      startLine: 10 + i,
      endLine: 14 + i,
      side: "new",
      snippet: `+ const item${i} = buildPayload();`,
      note: `Detailed feedback ${i}: ${"a".repeat(600)}`,
      createdAt: 1000 + i,
    }));

    const { body } = render(ReviewInspectorPanel, {
      props: {
        comments: oversized,
        label: "worktree diff",
        onSend: () => {},
      },
    });

    expect(body).toContain("Full bundle:");
    expect(body).toContain("Single-turn file handoff");
    expect(body).toContain("Send all 18 comments to agent");
  });
});
