import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ReviewCommentsDrawer from "./ReviewCommentsDrawer.svelte";
import type { ReviewComment } from "../diff/reviewComments";

function makeComment(idx: number, noteBody?: string): ReviewComment {
  return {
    id: `c-${idx}`,
    scopeKey: "scope:test",
    filePath: `src/file-${idx}.ts`,
    startLine: 10 + idx,
    endLine: 14 + idx,
    side: "new",
    snippet: `+ const val${idx} = true;`,
    note: noteBody ?? `Review note ${idx}`,
    createdAt: idx,
  };
}

describe("ReviewCommentsDrawer", () => {
  it("renders single-batch byte meter, jump anchors, edit, and delete controls", () => {
    const comments = [makeComment(1), makeComment(2)];
    const { body } = render(ReviewCommentsDrawer, {
      props: {
        comments,
        label: "worktree diff",
        onSend: () => {},
        onUpdate: () => {},
        onRemove: () => {},
        onClear: () => {},
        onJump: () => {},
      },
    });

    expect(body).toContain("Anchored review comments (2)");
    expect(body).toContain('data-testid="review-drawer-byte-meter"');
    expect(body).toContain("/ 8 KB");
    expect(body).toContain("Send 2 review comments to agent");
    expect(body).toContain("src/file-1.ts:11-15");
    expect(body).toContain("src/file-2.ts:12-16");
    expect(body).toContain('data-testid="review-drawer-jump"');
    expect(body).toContain('data-testid="review-drawer-edit"');
    expect(body).toContain('data-testid="review-drawer-batch-badge"');
  });

  it("renders multi-batch meter, batch selector tabs, and numbered batch send CTA above 8 KB", () => {
    const comments = Array.from({ length: 12 }, (_, idx) =>
      makeComment(idx + 1, `Detailed review comment ${idx + 1}: ${"long explanation ".repeat(60)}`),
    );

    const { body } = render(ReviewCommentsDrawer, {
      props: {
        comments,
        prNumber: 42,
        activeBatchIndex: 0,
        onSelectBatch: () => {},
        onSend: () => {},
        onUpdate: () => {},
        onRemove: () => {},
        onClear: () => {},
        onJump: () => {},
        sendTestId: "pr-send-review-comments",
        maviTestId: "pr-send-review-comments-mavi",
      },
    });

    expect(body).toContain("Anchored review comments (12)");
    expect(body).toContain("batches (8 KB cap)");
    expect(body).toContain('data-testid="review-drawer-batch-tab-1"');
    expect(body).toContain('data-testid="review-drawer-batch-tab-2"');
    expect(body).toContain("Send batch 1 of");
    expect(body).toContain('data-testid="pr-send-review-comments"');
    expect(body).toContain('data-testid="pr-send-review-comments-mavi"');
  });
});
