import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  approveForgePr,
  buildWorkbenchTaskFromImport,
  checkoutForgePr,
  deleteForgeToken,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  forgePrPrefix,
  getForgePrDetail,
  getForgePrDiff,
  getForgeTokenStatus,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  isForgeAuthError,
  loadForgeContext,
  mergeForgePr,
  openForgePrWorktree,
  postForgeNote,
  saveForgeToken,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — multi-forge & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels, nouns, prefixes, and auth errors accurately", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("bitbucket")).toBe("#");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(isForgeAuthError("GitLab HTTP 401: Unauthorized")).toBe(true);
    expect(isForgeAuthError("HTTP 403 Forbidden")).toBe(true);
    expect(isForgeAuthError("Authentication required for gitlab.com")).toBe(true);
    expect(isForgeAuthError("connection reset by peer")).toBe(false);
    expect(isForgeAuthError(null)).toBe(false);
  });

  it("invokes keychain token, PR detail/diff, approve/merge, and checkout/worktree IPCs with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "git_lab",
      host: "gitlab.com",
      owner: "acme/core",
      name: "app",
      full_path: "acme/core/app",
    };

    invokeMock.mockResolvedValueOnce({
      present: true,
      keychain_supported: true,
      env_var_hint: "GITLAB_TOKEN",
    });
    await getForgeTokenStatus("git_lab", "gitlab.com");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_token_status", {
      kind: "git_lab",
      host: "gitlab.com",
    });

    invokeMock.mockResolvedValueOnce({
      present: true,
      keychain_supported: true,
      env_var_hint: "GITLAB_TOKEN",
    });
    await saveForgeToken("git_lab", "gitlab.com", "glpat-secret");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_save_token", {
      kind: "git_lab",
      host: "gitlab.com",
      token: "glpat-secret",
    });

    invokeMock.mockResolvedValueOnce({
      present: false,
      keychain_supported: true,
      env_var_hint: "GITLAB_TOKEN",
    });
    await deleteForgeToken("git_lab", "gitlab.com");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_delete_token", {
      kind: "git_lab",
      host: "gitlab.com",
    });

    invokeMock.mockResolvedValueOnce({ number: 12 });
    await getForgePrDetail(repo, 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_detail", { repo, prNumber: 12 });

    invokeMock.mockResolvedValueOnce({ files: [] });
    await getForgePrDiff(repo, 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_diff", { repo, prNumber: 12 });

    invokeMock.mockResolvedValueOnce("Approved");
    await approveForgePr(repo, 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_approve_pr", { repo, prNumber: 12 });

    invokeMock.mockResolvedValueOnce("Merged");
    await mergeForgePr(repo, 12, "squash", true, "abc1234");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_merge_pr", {
      repo,
      prNumber: 12,
      method: "squash",
      deleteBranch: true,
      headOid: "abc1234",
    });

    invokeMock.mockResolvedValueOnce("Checked out");
    await checkoutForgePr("/repo", "feat/x", 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_checkout_pr", {
      repoPath: "/repo",
      headRef: "feat/x",
      prNumber: 12,
    });

    invokeMock.mockResolvedValueOnce({ path: "/wt" });
    await openForgePrWorktree("/repo", "feat/x", 12);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_open_pr_worktree", {
      repoPath: "/repo",
      headRef: "feat/x",
      prNumber: 12,
      cowCaches: true,
      runHooks: false,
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
