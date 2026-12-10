import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  cancelForgePipeline,
  checkoutForgePullRequest,
  createForgeIssue,
  defaultForgeCapabilities,
  discoverForgeRemote,
  fetchForgePullRequestDiff,
  forgeKindLabel,
  forgePipelineNoun,
  forgePrNoun,
  forgePrNounPlural,
  forgePrPrefix,
  getForgeCapabilities,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  loadForgeRuns,
  openForgePullRequestWorktree,
  postForgeNote,
  rerunForgePipeline,
  runForgePrAction,
  triggerForgePipeline,
  viewForgePullRequest,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — unified multi-forge & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels, nouns, prefixes, and capability defaults accurately", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
    expect(forgePrNounPlural("git_lab")).toBe("merge requests");
    expect(forgePrNounPlural("git_hub")).toBe("pull requests");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("bitbucket")).toBe("#");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(forgePipelineNoun("git_hub")).toBe("Workflow runs");
    expect(forgePipelineNoun("git_lab")).toBe("Pipelines");
    expect(forgePipelineNoun("bitbucket")).toBe("Pipelines");

    const glCaps = defaultForgeCapabilities("git_lab");
    expect(glCaps.supports_draft_pr).toBe(true);
    expect(glCaps.supports_rebase_merge).toBe(false);
    expect(glCaps.supports_releases).toBe(false);
    expect(glCaps.supports_security_alerts).toBe(false);
    expect(glCaps.can_rerun_pipeline).toBe(true);

    const bbCaps = defaultForgeCapabilities("bitbucket");
    expect(bbCaps.supports_draft_pr).toBe(false);
    expect(bbCaps.can_rerun_pipeline).toBe(false);
    expect(bbCaps.can_cancel_pipeline).toBe(true);
    expect(bbCaps.supports_security_alerts).toBe(false);

    const ghCaps = defaultForgeCapabilities("git_hub");
    expect(ghCaps.supports_releases).toBe(true);
    expect(ghCaps.supports_security_alerts).toBe(true);
    expect(ghCaps.supports_workflows_list).toBe(true);
  });

  it("invokes all unified cmd_forge_* commands with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "git_lab",
      host: "gitlab.com",
      owner: "acme/core",
      name: "app",
      full_path: "acme/core/app",
    };

    invokeMock.mockResolvedValueOnce(defaultForgeCapabilities("git_lab"));
    await getForgeCapabilities("git_lab");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_capabilities", { kind: "git_lab" });

    invokeMock.mockResolvedValueOnce({ runs: [] });
    await loadForgeRuns("/repo", repo);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_runs", { repoPath: "/repo", repo });

    invokeMock.mockResolvedValueOnce({ number: 7 });
    await viewForgePullRequest("/repo", repo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_view", {
      repoPath: "/repo",
      repo,
      number: 7,
    });

    invokeMock.mockResolvedValueOnce({ patch: "" });
    await fetchForgePullRequestDiff("/repo", repo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_diff", {
      repoPath: "/repo",
      repo,
      number: 7,
    });

    const action = { kind: "review" as const, number: 7, verdict: "approve" as const, body: "LGTM" };
    invokeMock.mockResolvedValueOnce({ policy: null, output: "ok" });
    await runForgePrAction("/repo", repo, action);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_action", {
      repoPath: "/repo",
      repo,
      action,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "checked out" });
    await checkoutForgePullRequest("/repo", repo, 7);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_checkout_pr", {
      repoPath: "/repo",
      repo,
      number: 7,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: { path: "/wt" } });
    await openForgePullRequestWorktree("/repo", repo, 7, true, false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_open_pr_worktree", {
      repoPath: "/repo",
      repo,
      number: 7,
      cowCaches: true,
      runHooks: false,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "https://gitlab.com/acme/core/app/-/issues/9" });
    await createForgeIssue("/repo", repo, "Bug", "Details", ["bug"]);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_create_issue", {
      repoPath: "/repo",
      repo,
      title: "Bug",
      body: "Details",
      labels: ["bug"],
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "triggered" });
    await triggerForgePipeline("/repo", repo, "main", null);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_trigger_pipeline", {
      repoPath: "/repo",
      repo,
      gitRef: "main",
      workflow: null,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "retried" });
    await rerunForgePipeline("/repo", repo, 99);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_rerun_pipeline", {
      repoPath: "/repo",
      repo,
      runId: 99,
    });

    invokeMock.mockResolvedValueOnce({ policy: null, output: "canceled" });
    await cancelForgePipeline("/repo", repo, 99);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_cancel_pipeline", {
      repoPath: "/repo",
      repo,
      runId: 99,
    });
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
});
