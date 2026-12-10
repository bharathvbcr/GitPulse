import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PullRequestReviewDrawer from "./PullRequestReviewDrawer.svelte";
import { buildUnifiedSplitRows, splitUnifiedPatch } from "../../diff/unifiedPatch";
import { reviewCommentsStore } from "../../diff/reviewComments";
import { prViewedScopeKey, viewedFilesStore } from "../../diff/viewedFiles";
import type { PullRequestDetail, PullRequestDiff } from "../../github/types";

const MULTI_FILE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,3 +10,3 @@ export function check() {",
  "   const ok = true;",
  "-  if (!ok) return false;",
  "+  if (!ok) throw new Error('bad');",
  "   return ok;",
  "diff --git a/src/ui.ts b/src/ui.ts",
  "new file mode 100644",
  "--- /dev/null",
  "+++ b/src/ui.ts",
  "@@ -0,0 +1,2 @@",
  "+export const ready = true;",
  "+export const version = 2;",
].join("\n");

const SAMPLE_DETAIL: PullRequestDetail = {
  number: 42,
  title: "Dedicated PR review drawer",
  state: "OPEN",
  url: "https://github.com/acme/gitpulse/pull/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/pr-drawer",
  base_ref: "main",
  head_oid: "a".repeat(40),
  body: "Adds split diff and per-commit review.",
  body_truncated: false,
  additions: 3,
  deletions: 1,
  changed_files: 2,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "success",
  commits: [
    {
      oid: "1111111111111111111111111111111111111111",
      message_headline: "Add rail adapter",
      author: "ada",
      committed_date: "2026-10-01T10:00:00Z",
    },
    {
      oid: "2222222222222222222222222222222222222222",
      message_headline: "Add split diff toggle",
      author: "ada",
      committed_date: "2026-10-01T11:00:00Z",
    },
  ],
};

const SAMPLE_DIFF: PullRequestDiff = {
  number: 42,
  patch: MULTI_FILE_PATCH,
  truncated: false,
  total_bytes: MULTI_FILE_PATCH.length,
};

describe("UnifiedPatchView split mode", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo:42:" + "a".repeat(40));
  });

  it("pairs deletions and additions side by side using buildUnifiedSplitRows", () => {
    const files = splitUnifiedPatch(MULTI_FILE_PATCH);
    const model = buildUnifiedSplitRows(files[0].hunks[0].lines);
    // ctx, paired (del+add), ctx -> 3 split rows instead of 4 unified lines
    expect(model.rows).toHaveLength(3);
    const paired = model.rows[1];
    expect(paired.kind).toBe("code");
    if (paired.kind === "code") {
      expect(paired.left?.type).toBe("del");
      expect(paired.left?.oldNo).toBe(11);
      expect(paired.right?.type).toBe("add");
      expect(paired.right?.newNo).toBe(11);
    }
  });

  it("renders Unified and Split toggle and preserves inline comments on both split columns", () => {
    const scopeKey = "pr:/repo:42:" + "a".repeat(40);
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "old",
      snippet: "-  if (!ok) return false;",
      note: "Old branch silently swallowed error",
    });
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "+  if (!ok) throw new Error('bad');",
      note: "Use typed AuthError",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: MULTI_FILE_PATCH,
        layout: "split",
        comments: reviewCommentsStore.forScope(scopeKey),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-layout-btn"');
    expect(body).toContain('data-testid="split-layout-btn"');
    expect(body).toContain('data-diff-layout="split"');
    expect(body).toContain('data-testid="split-diff-row"');
    expect(body).toContain('data-testid="split-left-comment-btn"');
    expect(body).toContain('data-testid="split-right-comment-btn"');
    expect(body).toContain("Old branch silently swallowed error");
    expect(body).toContain("Use typed AuthError");
  });
});

describe("PullRequestReviewDrawer", () => {
  it("renders DiffFileRail, commit selector, viewed progress, and truncation notice", () => {
    const scopeKey = prViewedScopeKey("/repo", 42, SAMPLE_DETAIL.head_oid, "");
    viewedFilesStore.clearScope(scopeKey);
    viewedFilesStore.setViewed(scopeKey, "src/auth.ts", true);

    const { body } = render(PullRequestReviewDrawer, {
      props: {
        repoPath: "/repo",
        number: 42,
        slug: "acme/gitpulse",
        initialDetail: SAMPLE_DETAIL,
        initialDiff: { ...SAMPLE_DIFF, truncated: true, total_bytes: 700_000 },
        onClose: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-review-drawer"');
    expect(body).toContain('data-testid="pr-commit-selector"');
    expect(body).toContain("All changes (2 commits)");
    expect(body).toContain("1111111 — Add rail adapter");
    expect(body).toContain("2222222 — Add split diff toggle");
    expect(body).toContain("1/2 viewed");
    expect(body).toContain("PR files");
    expect(body).toContain("Diff preview truncated");
    expect(body).toContain('data-testid="rail-file-viewed"');

    viewedFilesStore.clearScope(scopeKey);
  });

  it("uses createAsyncGuard for in-flight commit diff cancellation and wires launchers", () => {
    const drawerSource = readFileSync(
      new URL("./PullRequestReviewDrawer.svelte", import.meta.url),
      "utf8",
    );
    expect(drawerSource).toContain("createAsyncGuard");
    expect(drawerSource).toContain("cmd_github_pr_commit_diff");
    expect(drawerSource).toContain("stepUnviewedFile");
    expect(drawerSource).toContain("prViewedScopeKey");

    const panelSource = readFileSync(
      new URL("../GitHubPanel.svelte", import.meta.url),
      "utf8",
    );
    expect(panelSource).toContain('data-testid="pr-open-review-drawer"');
    expect(panelSource).toContain("PullRequestReviewDrawer");

    const detailSource = readFileSync(
      new URL("./PullRequestDetail.svelte", import.meta.url),
      "utf8",
    );
    expect(detailSource).toContain('data-testid="pr-detail-open-review-drawer"');
  });
});
