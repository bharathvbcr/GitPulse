import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  forgeKindLabel,
  forgePrNoun,
  forgePrPrefix,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  listForgeAccounts,
  removeForgeAccount,
  revokeForgeAccountToken,
  saveForgeAccount,
  testForgeAccount,
  type WorkbenchImportedTask,
} from "./client";

describe("forge/client — multi-forge account store & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels, nouns, and PR prefixes accurately across all 5 forges", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgeKindLabel("gitea")).toBe("Gitea");
    expect(forgeKindLabel("forgejo")).toBe("Forgejo");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
    expect(forgePrNoun("gitea")).toBe("Pull Request");
    expect(forgePrNoun("forgejo")).toBe("Pull Request");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(forgePrPrefix("gitea")).toBe("#");
    expect(forgePrPrefix("forgejo")).toBe("#");
  });

  it("invokes forge account store, linear, and jira commands with exact Rust arg names", async () => {
    invokeMock.mockResolvedValueOnce([]);
    await listForgeAccounts();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_accounts_list");

    invokeMock.mockResolvedValueOnce({
      kind: "git_lab",
      label: "Corp GitLab",
      host: "gitlab.corp.internal",
      host_url: "https://gitlab.corp.internal",
      api_base: "https://gitlab.corp.internal/api/v4",
      has_token: true,
      builtin: false,
      env_fallback_active: false,
    });
    await saveForgeAccount({
      kind: "git_lab",
      label: " Corp GitLab ",
      hostUrl: " https://gitlab.corp.internal ",
      token: " glpat-secret ",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_account_save", {
      kind: "git_lab",
      label: "Corp GitLab",
      hostUrl: "https://gitlab.corp.internal",
      token: "glpat-secret",
    });

    invokeMock.mockResolvedValueOnce({ ok: true, username: "ada", message: "Authenticated as ada" });
    await testForgeAccount("git_lab", "https://gitlab.corp.internal");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_account_test", {
      kind: "git_lab",
      hostUrl: "https://gitlab.corp.internal",
    });

    invokeMock.mockResolvedValueOnce({});
    await revokeForgeAccountToken("git_lab", "gitlab.corp.internal");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_account_revoke", {
      kind: "git_lab",
      host: "gitlab.corp.internal",
    });

    invokeMock.mockResolvedValueOnce(null);
    await removeForgeAccount("gitlab.corp.internal");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_account_remove", {
      host: "gitlab.corp.internal",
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
