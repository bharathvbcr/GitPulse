import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  discoverForgeRemote,
  forgeEnterpriseLabel,
  forgeKindLabel,
  forgePrNoun,
  formatRemoteAuthority,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  listForgeHostMappings,
  listForgeRemotes,
  loadForgeContext,
  postForgeNote,
  removeForgeHostMapping,
  saveForgeHostMapping,
  selectForgeRemote,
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

  it("formats enterprise forge labels and custom HTTPS port authorities", () => {
    expect(forgeEnterpriseLabel("git_hub")).toBe("GitHub Enterprise Server");
    expect(forgeEnterpriseLabel("git_lab")).toBe("GitLab");
    expect(forgeEnterpriseLabel("bitbucket")).toBe("Bitbucket Server");
    expect(formatRemoteAuthority("git.corp.example", 8443)).toBe("git.corp.example:8443");
    expect(formatRemoteAuthority("git.corp.example", 443)).toBe("git.corp.example");
    expect(formatRemoteAuthority("github.com", undefined)).toBe("github.com");
  });

  it("invokes remote listing, remote switching, and enterprise host mapping IPCs", async () => {
    invokeMock.mockResolvedValueOnce([]);
    await listForgeRemotes("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_list_remotes", { repoPath: "/repo" });

    invokeMock.mockResolvedValueOnce(null);
    await selectForgeRemote("/repo", "upstream");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_select_remote", {
      repoPath: "/repo",
      remoteName: "upstream",
    });

    invokeMock.mockResolvedValueOnce({});
    await listForgeHostMappings();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_list_host_mappings");

    invokeMock.mockResolvedValueOnce({ "git.corp.example": "bitbucket" });
    await saveForgeHostMapping(" git.corp.example ", "bitbucket");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_save_host_mapping", {
      host: "git.corp.example",
      kind: "bitbucket",
    });

    invokeMock.mockResolvedValueOnce({});
    await removeForgeHostMapping(" git.corp.example ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_remove_host_mapping", {
      host: "git.corp.example",
    });
  });
});
