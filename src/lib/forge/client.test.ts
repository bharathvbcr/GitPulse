import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  deleteForgeReviewDraft,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  listForgePage,
  listForgeReviewDrafts,
  listForgeReviewThreads,
  loadForgeContext,
  postForgeNote,
  saveForgeReviewDraft,
  submitForgeBatchedReview,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — all 5 Wave-2 multi-forge & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels and nouns accurately", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
  });

  it("invokes discover, load_context, post_note, linear, and jira with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "git_lab",
      host: "gitlab.com",
      owner: "acme/core",
      name: "app",
      full_path: "acme/core/app",
    };

    invokeMock.mockResolvedValueOnce(repo);
    expect(await discoverForgeRemote("/repo")).toEqual(repo);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_discover", { repoPath: "/repo" });

    invokeMock.mockResolvedValueOnce({ pull_requests: [] });
    await loadForgeContext(repo);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_load_context", { repo });

    invokeMock.mockResolvedValueOnce({ id: "note-1", url: null, body: "LGTM" });
    await postForgeNote(repo, 42, "LGTM");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_post_note", {
      repo,
      prNumber: 42,
      body: "LGTM",
    });

    invokeMock.mockResolvedValueOnce([]);
    await importLinearIssues(" ENG ", 15);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_linear", {
      teamKey: "ENG",
      limit: 15,
    });

    invokeMock.mockResolvedValueOnce([]);
    await importJiraIssues({
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_jira", {
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
    });
  });

  it("maps imported tracker issues onto workbench putTask payloads", async () => {
    const imported: WorkbenchImportedTask = {
      id: "ext-linear-eng-1",
      title: "[ENG-1] Fix auth",
      description: "Details",
      status: "in_progress",
      priority: "urgent",
      labels: ["auth", "tracker:linear"],
      source_tracker: "linear",
      external_key: "ENG-1",
      external_id: "uuid-1",
      external_url: "https://linear.app/acme/issue/ENG-1",
      updated_at: "2026-11-28T00:00:00Z",
      outbox_seed: {
        op: "update_issue",
        state: "pending",
        idempotency_key: "tracker:linear:ENG-1:abc",
        payload_digest: "a".repeat(64),
        confirmed: false,
        canonical_payload: { state: "open" },
      },
    };

    const payload = buildWorkbenchTaskFromImport(imported, "repo-1", "req-1");
    expect(payload.id).toBe("ext-linear-eng-1");
    expect(payload.status).toBe("in_progress");
    expect(payload.priority).toBe(0);
    expect(payload.primary_repository_id).toBe("repo-1");
    expect(payload.description).toContain("https://linear.app/acme/issue/ENG-1");

    const putTaskFn = vi.fn().mockResolvedValue({ id: imported.id });
    const res = await importTasksToWorkbench([imported], "repo-1", putTaskFn, () => "req-1");
    expect(res.imported).toHaveLength(1);
    expect(res.failed).toEqual([]);
  });

  it("invokes paginated listing, review threads, persistent drafts, and batched review with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "git_hub",
      host: "github.com",
      owner: "bharathvbcr",
      name: "GitPulse",
      full_path: "bharathvbcr/GitPulse",
    };

    invokeMock.mockResolvedValueOnce({
      resource: "branches",
      total_count: 533,
      next_cursor: "cursor-50",
      has_more: true,
      pull_requests: [],
      issues: [],
      pipelines: [],
      branches: [{ name: "main", head_oid: "abc1234", is_default: true, updated_at: "" }],
    });
    const page = await listForgePage(repo, "branches", null, 50);
    expect(page.total_count).toBe(533);
    expect(page.has_more).toBe(true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_list_page", {
      repo,
      resource: "branches",
      cursor: null,
      perPage: 50,
    });

    invokeMock.mockResolvedValueOnce([]);
    await listForgeReviewThreads(repo, 99);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_review_threads", {
      repo,
      prNumber: 99,
    });

    invokeMock.mockResolvedValueOnce({ drafts: [], stale_count: 0, current_head_oid: "deadbeef" });
    await listForgeReviewDrafts("/repo", "git_hub", 99, "deadbeef");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_review_drafts_list", {
      repoPath: "/repo",
      forgeKind: "git_hub",
      prNumber: 99,
      currentHeadOid: "deadbeef",
    });

    const draftInput = {
      id: null,
      repo_path: "/repo",
      forge_kind: "git_hub" as const,
      pr_number: 99,
      head_oid: "deadbeef",
      file_path: "src/lib.rs",
      start_line: null,
      end_line: 12,
      side: "right" as const,
      body: "Use saturating_add here.",
    };
    invokeMock.mockResolvedValueOnce({ ...draftInput, id: 7, created_at: "", updated_at: "", is_stale: false });
    const saved = await saveForgeReviewDraft(draftInput);
    expect(saved.id).toBe(7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_review_draft_save", { input: draftInput });

    invokeMock.mockResolvedValueOnce(true);
    expect(await deleteForgeReviewDraft(7)).toBe(true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_review_draft_delete", { id: 7 });

    const review = {
      pr_number: 99,
      head_oid: "deadbeef",
      verdict: "comment" as const,
      body: "Summary",
      comments: [{ file_path: "src/lib.rs", start_line: null, end_line: 12, side: "right" as const, body: "Nit" }],
    };
    invokeMock.mockResolvedValueOnce({
      output: { review_id: "rev-1", url: null, submitted_comments: 1, state: "COMMENTED" },
      policy: null,
    });
    const receipt = await submitForgeBatchedReview("/repo", repo, review, false);
    expect(receipt.output.submitted_comments).toBe(1);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_submit_review", {
      repoPath: "/repo",
      repo,
      review,
      allowStale: false,
    });
  });
});
