import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PullRequestWorkspace from "./PullRequestWorkspace.svelte";
import type { PullRequestFileDiff, PullRequestWorkspaceData } from "../../github/types";

const SAMPLE_WORKSPACE: PullRequestWorkspaceData = {
  number: 42,
  id: "PR_kwDO42",
  title: "Add full-pane PR review workspace",
  state: "OPEN",
  url: "https://github.com/acme/waylode/pull/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/pr-workspace",
  base_ref: "main",
  head_oid: "a".repeat(40),
  body: "Implements GraphQL thread sync and per-file diff pagination.",
  body_truncated: false,
  additions: 84,
  deletions: 12,
  changed_files: 2,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "REVIEW_REQUIRED",
  ci_status: "failure",
  created_at: "2026-10-01T10:00:00Z",
  updated_at: "2026-10-01T12:00:00Z",
  checks: [
    {
      name: "vitest",
      status: "COMPLETED",
      conclusion: "FAILURE",
      state: "FAILURE",
      details_url: "https://github.com/acme/waylode/actions/runs/1/job/2",
      workflow_name: "CI",
      kind: "check_run",
    },
    {
      name: "cargo-test",
      status: "COMPLETED",
      conclusion: "SUCCESS",
      state: "SUCCESS",
      details_url: "https://github.com/acme/waylode/actions/runs/1/job/3",
      workflow_name: "CI",
      kind: "check_run",
    },
  ],
  checks_truncated: false,
  comments: [
    {
      id: "IC_1",
      author: "grace",
      body: "Great improvement for large diffs!",
      created_at: "2026-10-01T10:30:00Z",
      updated_at: "2026-10-01T10:30:00Z",
      url: "https://github.com/acme/waylode/pull/42#issuecomment-1",
    },
  ],
  reviews: [
    {
      id: "PRR_1",
      author: "linus",
      state: "COMMENTED",
      body: "One small question inline.",
      submitted_at: "2026-10-01T11:00:00Z",
      url: "https://github.com/acme/waylode/pull/42#pullrequestreview-1",
    },
  ],
  threads: [
    {
      id: "PRRT_1",
      path: "src/auth.ts",
      line: 11,
      original_line: 11,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: false,
      is_collapsed: false,
      comments: [
        {
          id: "PRRC_1",
          author: "linus",
          body: "Should this throw a typed DomainError?",
          created_at: "2026-10-01T11:00:00Z",
          updated_at: "2026-10-01T11:00:00Z",
          url: "https://github.com/acme/waylode/pull/42#discussion_r1",
          diff_hunk: "@@ -10,2 +10,3 @@",
          outdated: false,
        },
      ],
    },
  ],
  threads_truncated: false,
  files: [
    {
      path: "src/auth.ts",
      previous_path: null,
      status: "modified",
      additions: 12,
      deletions: 2,
      changes: 14,
      sha: "1111111",
    },
    {
      path: "src/cache.ts",
      previous_path: null,
      status: "added",
      additions: 72,
      deletions: 10,
      changes: 82,
      sha: "2222222",
    },
  ],
  files_truncated: false,
};

const SAMPLE_FILE_DIFF: PullRequestFileDiff = {
  number: 42,
  path: "src/auth.ts",
  previous_path: null,
  status: "modified",
  additions: 1,
  deletions: 0,
  changes: 1,
  patch: [
    "diff --git a/src/auth.ts b/src/auth.ts",
    "--- a/src/auth.ts",
    "+++ b/src/auth.ts",
    "@@ -10,2 +10,3 @@ export function check() {",
    "   const ok = true;",
    "+  if (!ok) throw new Error('bad');",
    "   return ok;",
  ].join("\n"),
  binary: false,
  patch_unavailable: false,
  truncated: false,
  total_bytes: 160,
  page: 1,
};

describe("PullRequestWorkspace", () => {
  it("renders three-region split layout with file rail, CI checks, and review thread drawer", () => {
    const { body } = render(PullRequestWorkspace, {
      props: {
        repoPath: "/repo",
        number: 42,
        slug: "acme/waylode",
        initialData: SAMPLE_WORKSPACE,
        initialFileDiffs: { "src/auth.ts": SAMPLE_FILE_DIFF },
        onClose: () => {},
        onChanged: () => {},
        onCheckedOut: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-review-workspace"');
    expect(body).toContain("Add full-pane PR review workspace");
    // Left rail: files + CI checks
    expect(body).toContain('data-testid="pr-workspace-left-rail"');
    expect(body).toContain("src/auth.ts");
    expect(body).toContain("src/cache.ts");
    expect(body).toContain('data-testid="pr-workspace-checks-rail"');
    expect(body).toContain("vitest");
    expect(body).toContain("cargo-test");
    expect(body).toContain('data-testid="pr-workspace-check-log-btn"');
    // Right drawer: threads + agent/Mavi handoff
    expect(body).toContain('data-testid="pr-workspace-right-drawer"');
    expect(body).toContain("Should this throw a typed DomainError?");
    expect(body).toContain('data-testid="pr-workspace-send-unresolved-agent"');
    expect(body).toContain('data-testid="pr-workspace-send-unresolved-mavi"');
  });

  it("is mounted from GitHubPanel when opening a pull request", () => {
    const panelSource = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");
    expect(panelSource).toContain("PullRequestWorkspace");
    expect(panelSource).toContain('data-testid="pr-open-workspace-btn"');
  });
});
