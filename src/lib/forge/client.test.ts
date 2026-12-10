import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  checkoutForgePullRequest,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  getForgePullRequestDetail,
  getForgePullRequestDiff,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  mergeForgePullRequest,
  postForgeNote,
  submitForgeReview,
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

    invokeMock.mockResolvedValueOnce({ number: 42, title: "MR", head_oid: "abc1234" });
    await getForgePullRequestDetail(repo, 42);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_detail", {
      repo,
      prNumber: 42,
    });

    invokeMock.mockResolvedValueOnce({ number: 42, patch: "", truncated: false, total_bytes: 0 });
    await getForgePullRequestDiff(repo, 42);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_diff", {
      repo,
      prNumber: 42,
    });

    invokeMock.mockResolvedValueOnce({ pr_number: 42, verdict: "approve", message: "ok", url: null });
    await submitForgeReview(repo, 42, "approve", "Ship it");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_submit_review", {
      repo,
      prNumber: 42,
      verdict: "approve",
      body: "Ship it",
    });

    invokeMock.mockResolvedValueOnce({ pr_number: 42, merged: true, sha: "deadbeef", message: "Merged" });
    await mergeForgePullRequest(repo, 42, "squash", true, "abc1234");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_merge_pr", {
      repo,
      prNumber: 42,
      method: "squash",
      deleteBranch: true,
      headOid: "abc1234",
    });

    invokeMock.mockResolvedValueOnce({ branch: "feat/x", path: "/repo", worktree: false, message: "ok" });
    await checkoutForgePullRequest("/repo", repo, 42, "feat/x", false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_checkout_pr", {
      repoPath: "/repo",
      repo,
      prNumber: 42,
      headRef: "feat/x",
      worktree: false,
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
});
