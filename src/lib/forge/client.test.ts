import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  checkoutForgePullRequestInPlace,
  createForgePullRequest,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  forgePrPrefix,
  forgeTokenEnvHint,
  getForgePullRequestDetail,
  getForgePullRequestDiff,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  mergeForgePullRequest,
  openForgePullRequestWorktree,
  postForgeNote,
  submitForgeReview,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — multi-forge & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels, nouns, prefixes, and token env hints accurately", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("bitbucket")).toBe("#");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(forgeTokenEnvHint("git_lab")).toBe("GITLAB_TOKEN");
    expect(forgeTokenEnvHint("bitbucket")).toBe("BITBUCKET_TOKEN");
    expect(forgeTokenEnvHint("git_hub")).toBe("GITHUB_TOKEN");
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

  it("invokes all 7 forge PR detail, diff, create, review, merge, worktree, and checkout IPCs with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "bitbucket",
      host: "bitbucket.org",
      owner: "acme",
      name: "app",
      full_path: "acme/app",
    };

    invokeMock.mockResolvedValueOnce({ number: 12 });
    await getForgePullRequestDetail(repo, 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_detail", { repo, prNumber: 12 });

    invokeMock.mockResolvedValueOnce({ files: [], truncated: false });
    await getForgePullRequestDiff(repo, 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_diff", { repo, prNumber: 12 });

    invokeMock.mockResolvedValueOnce({ number: 13, title: "Add feature" });
    await createForgePullRequest({
      repoPath: "/repo",
      repo,
      title: "Add feature",
      body: "Summary",
      base: "main",
      draft: true,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_create", {
      repoPath: "/repo",
      repo,
      title: "Add feature",
      body: "Summary",
      base: "main",
      draft: true,
    });

    invokeMock.mockResolvedValueOnce("Approved #12");
    await submitForgeReview(repo, 12, "approve", "Looks good");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_review", {
      repo,
      prNumber: 12,
      verdict: "approve",
      body: "Looks good",
    });

    invokeMock.mockResolvedValueOnce("Merged #12");
    await mergeForgePullRequest(repo, 12, "squash", true, "a".repeat(40));
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_merge", {
      repo,
      prNumber: 12,
      method: "squash",
      deleteBranch: true,
      headOid: "a".repeat(40),
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: { path: "/wt", branch: "pr/12" } });
    await openForgePullRequestWorktree("/repo", repo, 12, "feat/x", "acme", true, false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_open_pr_worktree", {
      repoPath: "/repo",
      repo,
      number: 12,
      headRef: "feat/x",
      headOwner: "acme",
      cowCaches: true,
      runHooks: false,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "Checked out" });
    await checkoutForgePullRequestInPlace("/repo", repo, 12, "feat/x");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_checkout_pr", {
      repoPath: "/repo",
      repo,
      number: 12,
      headRef: "feat/x",
    });
  });
});
