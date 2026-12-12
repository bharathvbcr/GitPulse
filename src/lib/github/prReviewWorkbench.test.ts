import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { describePrAction } from "./prActions";
import type { PullRequestDetail } from "./types";
import { reviewCommentsStore } from "../diff/reviewComments";

const samplePr: PullRequestDetail = {
  number: 184,
  title: "Add bidirectional PR review workbench",
  state: "OPEN",
  url: "https://github.com/acme/waylode/pull/184",
  is_draft: false,
  author: "alice",
  head_ref: "feat/pr-workbench",
  base_ref: "main",
  head_oid: "deadbeef12345678",
  body: "Implements split-pane PR review workbench with SQLite cache.",
  body_truncated: false,
  additions: 142,
  deletions: 19,
  changed_files: 6,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "REVIEW_REQUIRED",
  ci_status: "success",
};

describe("PR review workbench actions", () => {
  it("describes reply_thread confirmation with repository slug and body", () => {
    const conf = describePrAction(
      {
        kind: "reply_thread",
        number: 184,
        thread_id: "PRRT_1",
        body: "Updated the token check.",
      },
      "acme/waylode",
      { pr: samplePr },
    );
    expect(conf.title).toBe("Reply to Review Thread");
    expect(conf.destructive).toBe(false);
    expect(conf.message).toContain("#184 Add bidirectional PR review workbench");
    expect(conf.message).toContain("Updated the token check.");
    expect(conf.message).toContain("acme/waylode");
  });

  it("describes resolve_thread confirmation for both resolve and reopen", () => {
    const resolveConf = describePrAction(
      { kind: "resolve_thread", number: 184, thread_id: "PRRT_1", resolved: true },
      "acme/waylode",
      { pr: samplePr },
    );
    expect(resolveConf.title).toBe("Resolve Review Thread");
    expect(resolveConf.confirmLabel).toBe("Resolve Thread");

    const reopenConf = describePrAction(
      { kind: "resolve_thread", number: 184, thread_id: "PRRT_1", resolved: false },
      "acme/waylode",
      { pr: samplePr },
    );
    expect(reopenConf.title).toBe("Reopen Review Thread");
    expect(reopenConf.confirmLabel).toBe("Reopen Thread");
  });

  it("describes submit_review confirmation with inline comment count and commit anchor", () => {
    const conf = describePrAction(
      {
        kind: "submit_review",
        number: 184,
        event: "REQUEST_CHANGES",
        body: "Please address the two inline items.",
        comments: [
          { path: "src/auth.ts", line: 42, side: "RIGHT", body: "Check expiry" },
          { path: "src/db.rs", line: 12, side: "RIGHT", body: "Avoid unwrap" },
        ],
        commit_id: "deadbeef12345678",
      },
      "acme/waylode",
      { pr: samplePr },
    );
    expect(conf.title).toBe("Publish Pending Review");
    expect(conf.message).toContain("2 inline comments");
    expect(conf.message).toContain("deadbee");
    expect(conf.message).toContain("Please address the two inline items.");
  });
});

describe("SQLite-backed reviewCommentsStore hydration", () => {
  it("hydrates durable local drafts into a PR scope and clears cleanly", () => {
    const scope = "pr:/tmp/repo:184:deadbeef";
    reviewCommentsStore.hydrateScope(scope, [
      {
        id: "draft-1",
        repo_path: "/tmp/repo",
        pr_number: 184,
        file_path: "src/lib/auth.ts",
        start_line: 42,
        end_line: 42,
        side: "new",
        snippet: "+ const token = read();",
        body: "Ensure expiration is enforced",
        created_at: 1700000000000,
        updated_at: 1700000000000,
      },
    ]);
    const list = reviewCommentsStore.forScope(scope);
    expect(list).toHaveLength(1);
    expect(list[0].filePath).toBe("src/lib/auth.ts");
    expect(list[0].note).toBe("Ensure expiration is enforced");

    reviewCommentsStore.clearScope(scope);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(0);
  });
});

describe("Split-pane PR review workbench wiring", () => {
  it("renders inspector rail sections and wires SQLite cache, BYOK pre-review, and inline threads", () => {
    const detailSrc = readFileSync(
      resolve("src/lib/components/github/PullRequestDetail.svelte"),
      "utf8",
    );
    expect(detailSrc).toContain('data-testid="pr-review-workbench"');
    expect(detailSrc).toContain('data-testid="pr-inspector-rail"');
    expect(detailSrc).toContain('data-testid="pr-inspector-checks"');
    expect(detailSrc).toContain('data-testid="pr-inspector-threads"');
    expect(detailSrc).toContain('data-testid="pr-inspector-pre-review"');
    expect(detailSrc).toContain('data-testid="pr-publish-pending-review"');
    expect(detailSrc).toContain("cmd_pr_review_cache_get");
    expect(detailSrc).toContain("cmd_pre_review_scan");
    expect(detailSrc).toContain("cmd_devcouncil_review_config");

    const patchSrc = readFileSync(
      resolve("src/lib/components/UnifiedPatchView.svelte"),
      "utf8",
    );
    expect(patchSrc).toContain('data-testid="unified-inline-thread"');
    expect(patchSrc).toContain("Pending draft · saved locally");
  });
});
