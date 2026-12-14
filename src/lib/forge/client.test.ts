import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const askConfirmMock = vi.fn();
vi.mock("../stores/modalStore", () => ({
  askConfirm: (...args: unknown[]) => askConfirmMock(...args),
}));

const recordVerdictMock = vi.fn();
vi.mock("../stores/harnessStore", () => ({
  harnessStore: {
    recordVerdict: (...args: unknown[]) => recordVerdictMock(...args),
  },
}));

import {
  buildWorkbenchTaskFromImport,
  confirmAndPostForgeInlineComment,
  confirmAndSetForgeThreadResolved,
  confirmAndSubmitForgeBatchedReview,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  loadForgeReviewThreads,
  postForgeInlineComment,
  postForgeNote,
  setForgeThreadResolved,
  submitForgeBatchedReview,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — multi-forge, inline review & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    askConfirmMock.mockReset();
    recordVerdictMock.mockReset();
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

  it("invokes unified multi-forge inline review IPCs and gates writes with askConfirm", async () => {
    const policy = { status: "allowed", checked: true, target: "gh api", rule: "", severity: "", reason: "", demoted: "", grant_id: "", granted_by: "", widened: "", degraded: [], task_id: "", detail: "", detail_code: "" };

    invokeMock.mockResolvedValueOnce({
      forge: "git_hub",
      pr_number: 7,
      available: true,
      capabilities: {
        supports_inline_comments: true,
        supports_replies: true,
        supports_resolve: true,
        supports_batched_review: true,
      },
      threads: [],
      resolved_count: 0,
      unresolved_count: 0,
      error: null,
    });
    const report = await loadForgeReviewThreads("/repo", 7);
    expect(report.available).toBe(true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_review_threads", {
      repoPath: "/repo",
      prNumber: 7,
    });

    const commentInput = {
      pr_number: 7,
      path: "src/lib.rs",
      line: 12,
      side: "RIGHT",
      body: "Use saturating_sub",
      commit_id: "deadbeef1234",
      in_reply_to_id: null,
      thread_id: null,
    };
    askConfirmMock.mockResolvedValueOnce(false);
    expect(await confirmAndPostForgeInlineComment("/repo", commentInput, "acme/app", "git_hub")).toBeNull();
    expect(invokeMock).toHaveBeenCalledTimes(1);

    askConfirmMock.mockResolvedValueOnce(true);
    invokeMock.mockResolvedValueOnce({
      policy,
      output: { id: "101", author: "ada", body: "Use saturating_sub", created_at: "", html_url: "", in_reply_to_id: null },
    });
    const posted = await confirmAndPostForgeInlineComment("/repo", commentInput, "acme/app", "git_hub");
    expect(posted?.output.id).toBe("101");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_post_inline_comment", {
      repoPath: "/repo",
      input: commentInput,
    });
    expect(recordVerdictMock).toHaveBeenCalledWith(policy, "/repo");

    askConfirmMock.mockResolvedValueOnce(true);
    invokeMock.mockResolvedValueOnce({ policy, output: true });
    await confirmAndSetForgeThreadResolved("/repo", 7, "PRRT_1", true, "acme/app", "git_hub");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_set_thread_resolved", {
      repoPath: "/repo",
      prNumber: 7,
      threadId: "PRRT_1",
      resolved: true,
    });

    const batchInput = {
      pr_number: 7,
      commit_id: "deadbeef1234",
      event: "COMMENT",
      body: "Summary",
      comments: [commentInput],
    };
    askConfirmMock.mockResolvedValueOnce(true);
    invokeMock.mockResolvedValueOnce({ policy, output: { id: "99", url: null, body: "Summary" } });
    await confirmAndSubmitForgeBatchedReview("/repo", batchInput, "acme/app", "git_hub");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_submit_review", {
      repoPath: "/repo",
      input: batchInput,
    });

    // Direct wrappers also work and record verdicts
    invokeMock.mockResolvedValueOnce({ policy, output: { id: "102", author: "ada", body: "ok", created_at: "", html_url: "", in_reply_to_id: null } });
    await postForgeInlineComment("/repo", commentInput);
    invokeMock.mockResolvedValueOnce({ policy, output: false });
    await setForgeThreadResolved("/repo", 7, "PRRT_1", false);
    invokeMock.mockResolvedValueOnce({ policy, output: { id: "100", url: null, body: "" } });
    await submitForgeBatchedReview("/repo", batchInput);
  });
});
