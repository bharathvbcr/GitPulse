import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PullRequestDiffWorkspace from "./PullRequestDiffWorkspace.svelte";
import { reviewCommentsStore } from "../../diff/reviewComments";
import { viewedFilesStore } from "../../diff/viewedFiles";

const SAMPLE_PATCH = [
  "diff --git a/src/lib/components/github/PullRequestDetail.svelte b/src/lib/components/github/PullRequestDetail.svelte",
  "index 1111111..2222222 100644",
  "--- a/src/lib/components/github/PullRequestDetail.svelte",
  "+++ b/src/lib/components/github/PullRequestDetail.svelte",
  "@@ -14,4 +14,5 @@ export let pullRequest;",
  "   import { onMount } from 'svelte';",
  "-  let selectedFile: string | null = null;",
  "+  import { prReviewStore } from '$lib/stores/prReviewStore';",
  "+  $: unviewedCount = 1;",
  "   const ready = true;",
  "diff --git a/src/lib/stores/types.ts b/src/lib/stores/types.ts",
  "index 3333333..4444444 100644",
  "--- a/src/lib/stores/types.ts",
  "+++ b/src/lib/stores/types.ts",
  "@@ -1,2 +1,3 @@",
  " export interface Foo {",
  "+  id: string;",
  " }",
].join("\n");

const BINARY_PATCH = [
  "diff --git a/assets/archive.zip b/assets/archive.zip",
  "Binary files a/assets/archive.zip and b/assets/archive.zip differ",
].join("\n");

describe("PullRequestDiffWorkspace", () => {
  const scopeKey = "pr:/repo:412:abcdef1234567";

  beforeEach(() => {
    reviewCommentsStore.clearScope(scopeKey);
    viewedFilesStore.clearScope(scopeKey);
  });

  it("renders DiffFileRail, Commits tab, split diff toolbar, and inline review comments on both sides", () => {
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/lib/components/github/PullRequestDetail.svelte",
      startLine: 15,
      endLine: 15,
      side: "old",
      snippet: "- let selectedFile: string | null = null;",
      note: "Old-side note",
    });
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/lib/components/github/PullRequestDetail.svelte",
      startLine: 16,
      endLine: 16,
      side: "new",
      snippet: "+ $: unviewedCount = 1;",
      note: "Persist viewed state per PR SHA",
    });

    const { body } = render(PullRequestDiffWorkspace, {
      props: {
        repoPath: "/repo",
        number: 412,
        headOid: "abcdef1234567",
        baseOid: "0000000111111",
        commits: [
          {
            oid: "1111111222222",
            message_headline: "feat: compose PR diff workspace",
            author: "bharathvbcr",
            authored_date: "2026-12-10T10:00:00Z",
          },
          {
            oid: "abcdef1234567",
            message_headline: "test: add split view coverage",
            author: "bharathvbcr",
            authored_date: "2026-12-10T11:00:00Z",
          },
        ],
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope(scopeKey),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-diff-workspace"');
    expect(body).toContain('data-testid="pr-split-diff"');
    expect(body).toContain('data-testid="pr-mode-unified"');
    expect(body).toContain('data-testid="pr-mode-split"');
    expect(body).toContain('data-testid="pr-viewed-toggle"');
    expect(body).toContain('data-testid="pr-prev-unviewed"');
    expect(body).toContain('data-testid="pr-next-unviewed"');
    expect(body).toContain("Commits");
    expect(body).toContain("Old-side note");
    expect(body).toContain("Persist viewed state per PR SHA");
    expect(body).toContain('data-testid="pr-split-left-comment-btn"');
    expect(body).toContain('data-testid="pr-split-right-comment-btn"');
    expect(body).toContain('data-testid="rail-file-comments"');
  });

  it("renders structured binary metadata container for non-image binaries", () => {
    const { body } = render(PullRequestDiffWorkspace, {
      props: {
        repoPath: "/repo",
        number: 412,
        headOid: "abcdef1234567",
        baseOid: "0000000111111",
        commits: [],
        patch: BINARY_PATCH,
      },
    });

    expect(body).toContain('data-testid="pr-binary-metadata"');
    expect(body).toContain("assets/archive.zip");
  });

  it("lazy-loads ImageDiffViewer and uses no background polling timers", () => {
    const source = readFileSync(new URL("./PullRequestDiffWorkspace.svelte", import.meta.url), "utf8");
    expect(source).toContain('import("../ImageDiffViewer.svelte")');
    expect(source).toContain("LazyMount");
    expect(source).toContain("cmd_github_pr_commit_diff");
    expect(source).toContain("cmd_github_pr_file_blobs");
    expect(source).not.toContain("setInterval");
    expect(source).not.toContain("createAdaptiveTimer");
  });
});
