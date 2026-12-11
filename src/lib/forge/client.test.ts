import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  loadForgeListPage,
  postForgeNote,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — multi-forge & tracker IPCs", () => {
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

  it("invokes discover, load_context, list_page, post_note, linear, and jira with exact Rust arg names", async () => {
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

    invokeMock.mockResolvedValueOnce({
      section: "prs",
      pull_requests: [],
      issues: [],
      workflow_runs: [],
      total_count: 80,
      has_more: true,
      next_cursor: "2",
    });
    await loadForgeListPage({ repo, section: "prs", cursor: "2", pageSize: 50 });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_list_page", {
      repo,
      section: "prs",
      cursor: "2",
      pageSize: 50,
    });

    invokeMock.mockResolvedValueOnce({ id: "note-1", url: null, body: "LGTM" });
    await postForgeNote(repo, 42, "LGTM");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_post_note", {
      repo,
      prNumber: 42,
      body: "LGTM",
    });

    invokeMock.mockResolvedValueOnce({ items: [], has_more: true, next_cursor: "lin-2", total_count: null });
    await importLinearIssues(" ENG ", 15, "lin-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_linear", {
      teamKey: "ENG",
      limit: 15,
      cursor: "lin-1",
    });

    invokeMock.mockResolvedValueOnce({ items: [], has_more: false, next_cursor: null, total_count: 10 });
    await importJiraIssues({
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
      cursor: "jira-tok-2",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_jira", {
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
      cursor: "jira-tok-2",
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
