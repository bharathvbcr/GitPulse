import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  checkoutForgeMr,
  deleteGitLabConnection,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  getGitLabConnectionStatus,
  gitlabMergeRequestCreateUrl,
  gitlabMergeRequestDiffUrl,
  gitlabPipelinesUrl,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  postForgeNote,
  saveGitLabConnection,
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

  it("invokes GitLab connection and MR checkout IPCs with exact Rust arg names", async () => {
    invokeMock.mockResolvedValueOnce({
      configured_hosts: ["git.corp.example"],
      host: "git.corp.example",
      has_keychain_token: true,
      has_env_token: false,
    });
    await getGitLabConnectionStatus(" git.corp.example ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_gitlab_connection_status", {
      host: "git.corp.example",
    });

    invokeMock.mockResolvedValueOnce({
      configured_hosts: ["git.corp.example"],
      host: "git.corp.example",
      has_keychain_token: true,
      has_env_token: false,
    });
    await saveGitLabConnection({
      host: " git.corp.example ",
      token: " glpat-secret ",
      saveHost: true,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_gitlab_save_connection", {
      host: "git.corp.example",
      token: "glpat-secret",
      saveHost: true,
    });

    invokeMock.mockResolvedValueOnce({
      configured_hosts: [],
      host: "git.corp.example",
      has_keychain_token: false,
      has_env_token: false,
    });
    await deleteGitLabConnection("git.corp.example", true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_gitlab_delete_connection", {
      host: "git.corp.example",
      removeHost: true,
    });

    invokeMock.mockResolvedValueOnce("Checked out GitLab merge request !42 on branch mr-42.");
    await checkoutForgeMr("/repo", 42);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_checkout_mr", {
      repoPath: "/repo",
      mrIid: 42,
    });
  });

  it("builds GitLab web handoff URLs for nested subgroups, diffs, and pipelines", () => {
    expect(
      gitlabMergeRequestCreateUrl("https://gitlab.com/acme/platform/core", "main", "feat/stack"),
    ).toBe(
      "https://gitlab.com/acme/platform/core/-/merge_requests/new?merge_request[source_branch]=feat%2Fstack&merge_request[target_branch]=main",
    );
    expect(gitlabMergeRequestCreateUrl("https://gitlab.com/acme/core", "main", "main")).toBe(
      "https://gitlab.com/acme/core/-/merge_requests/new",
    );
    expect(gitlabMergeRequestDiffUrl("https://gitlab.com/acme/core/-/merge_requests/42")).toBe(
      "https://gitlab.com/acme/core/-/merge_requests/42/diffs",
    );
    expect(gitlabPipelinesUrl("https://git.corp.example/eng/service")).toBe(
      "https://git.corp.example/eng/service/-/pipelines",
    );
  });
});
