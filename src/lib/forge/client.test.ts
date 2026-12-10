import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  discoverForgeRemote,
  forgeExternalCiLabel,
  forgeExternalCiUrl,
  forgeKindLabel,
  forgePrNoun,
  forgePrPlural,
  forgePrPrefix,
  forgeRunsHeading,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  isGitLabAuthError,
  isUnrecognizedRemoteError,
  loadForgeContext,
  loadGitLabSettings,
  postForgeNote,
  removeGitLabToken,
  saveGitLabHosts,
  saveGitLabToken,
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
    expect(forgePrPlural("git_lab")).toBe("merge requests");
    expect(forgePrPlural("git_hub")).toBe("pull requests");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(forgeRunsHeading("git_lab")).toBe("Pipelines");
    expect(forgeRunsHeading("git_hub")).toBe("Workflow runs");
    expect(forgeExternalCiLabel("git_lab")).toBe("Pipelines");
    expect(forgeExternalCiLabel("git_hub")).toBe("Actions");
    expect(forgeExternalCiUrl("https://gitlab.com/acme/core/app/", "git_lab")).toBe(
      "https://gitlab.com/acme/core/app/-/pipelines",
    );
    expect(forgeExternalCiUrl("https://github.com/acme/app", "git_hub")).toBe(
      "https://github.com/acme/app/actions",
    );
    expect(isGitLabAuthError("GitLab API returned HTTP 401 Unauthorized")).toBe(true);
    expect(isGitLabAuthError("GitLab token missing for gitlab.com")).toBe(true);
    expect(isGitLabAuthError("Network timeout")).toBe(false);
    expect(isUnrecognizedRemoteError("No supported forge remote configured")).toBe(true);
    expect(isUnrecognizedRemoteError("No GitHub remote configured")).toBe(true);
    expect(isUnrecognizedRemoteError("rate limit exceeded")).toBe(false);
  });

  it("invokes write-only GitLab settings IPC commands with exact Rust arg names", async () => {
    const view = {
      default_host_token_configured: true,
      hosts: [{ host: "git.corp.example", token_configured: true, from_env: false }],
    };

    invokeMock.mockResolvedValueOnce(view);
    expect(await loadGitLabSettings()).toEqual(view);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_settings");

    invokeMock.mockResolvedValueOnce(view);
    await saveGitLabHosts(["git.corp.example"]);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_hosts_save", {
      hosts: ["git.corp.example"],
    });

    invokeMock.mockResolvedValueOnce(view);
    await saveGitLabToken("git.corp.example", "glpat-secret");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_token_save", {
      host: "git.corp.example",
      token: "glpat-secret",
    });

    invokeMock.mockResolvedValueOnce(view);
    await removeGitLabToken("git.corp.example");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_gitlab_token_remove", {
      host: "git.corp.example",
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
