import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  approveBitbucketPr,
  buildWorkbenchTaskFromImport,
  discoverForgeRemote,
  fetchBitbucketPrDiff,
  fetchBitbucketPrDiffstat,
  fetchGitLabMrDiff,
  forgeKindLabel,
  forgePrNoun,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  loadGitLabContext,
  mergeBitbucketPr,
  postForgeNote,
  runGitLabPipelineAction,
  runGitLabPrAction,
  viewGitLabMr,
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

  it("invokes GitLab CLI and Bitbucket drawer commands with exact Rust arg names", async () => {
    const bbRepo: ForgeRepoRef = {
      kind: "bitbucket",
      host: "bitbucket.org",
      owner: "acme",
      name: "web",
      full_path: "acme/web",
    };

    invokeMock.mockResolvedValueOnce({ available: true, cli_authenticated: true, read_only_fallback: false, setup_notice: null });
    await loadGitLabContext("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_context", { repoPath: "/repo" });

    invokeMock.mockResolvedValueOnce({ number: 12, title: "MR" });
    await viewGitLabMr("/repo", 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_mr_view", { repoPath: "/repo", number: 12 });

    invokeMock.mockResolvedValueOnce({ number: 12, patch: "", truncated: false, total_bytes: 0 });
    await fetchGitLabMrDiff("/repo", 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_mr_diff", { repoPath: "/repo", number: 12 });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "approved" });
    await runGitLabPrAction("/repo", { kind: "approve", number: 12 });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_pr_action", {
      repoPath: "/repo",
      action: { kind: "approve", number: 12 },
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "triggered" });
    await runGitLabPipelineAction("/repo", { kind: "trigger", git_ref: "main" });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_pipeline_action", {
      repoPath: "/repo",
      action: { kind: "trigger", git_ref: "main" },
    });

    invokeMock.mockResolvedValueOnce([]);
    await fetchBitbucketPrDiffstat(bbRepo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_bitbucket_pr_diffstat", {
      repo: bbRepo,
      prNumber: 7,
    });

    invokeMock.mockResolvedValueOnce({ number: 7, patch: "", truncated: false, total_bytes: 0 });
    await fetchBitbucketPrDiff(bbRepo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_bitbucket_pr_diff", {
      repo: bbRepo,
      prNumber: 7,
    });

    invokeMock.mockResolvedValueOnce({ approved: true, user: "ada", role: "PARTICIPANT", state: "approved" });
    await approveBitbucketPr(bbRepo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_bitbucket_pr_approve", {
      repo: bbRepo,
      prNumber: 7,
    });

    invokeMock.mockResolvedValueOnce({ id: 7, state: "MERGED", title: "PR", merge_commit_hash: "abc", url: null });
    await mergeBitbucketPr(bbRepo, 7, { mergeStrategy: "squash", closeSourceBranch: true, message: "Ship" });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_bitbucket_pr_merge", {
      repo: bbRepo,
      prNumber: 7,
      mergeStrategy: "squash",
      closeSourceBranch: true,
      message: "Ship",
    });
  });
});
