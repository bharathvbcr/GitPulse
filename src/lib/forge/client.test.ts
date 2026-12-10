import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  forgeExternalCiLabel,
  forgeExternalCiUrl,
  forgeKindLabel,
  forgePrNoun,
  forgeRunsHeading,
  forgePrPrefix,
  forgePrShortNoun,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  listForgeAccounts,
  lookupExistingTaskRevisions,
  readForgePrBody,
  removeForgeAccount,
  revokeForgeAccountToken,
  runForgePrAction,
  saveForgeAccount,
  saveTrackerToken,
  testForgeAccount,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";
import { WorkbenchError } from "../workbench/client";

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
    expect(forgePrNoun("gitea")).toBe("Pull Request");
    expect(forgePrNoun("forgejo")).toBe("Pull Request");
    expect(forgePrPrefix("git_lab")).toBe("!");
    expect(forgePrPrefix("git_hub")).toBe("#");
    expect(forgePrPrefix("gitea")).toBe("#");
    expect(forgePrPrefix("forgejo")).toBe("#");
    expect(forgePrShortNoun("git_lab")).toBe("MR");
    expect(forgePrShortNoun("git_hub")).toBe("PR");
    expect(forgePrShortNoun("bitbucket")).toBe("PR");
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

    const repo: ForgeRepoRef = {
      kind: "git_lab",
      host: "gitlab.com",
      owner: "acme/core",
      name: "app",
      full_path: "acme/core/app",
    };

    invokeMock.mockResolvedValueOnce({
      policy: null,
      output: { number: 42, url: "https://gitlab.com/acme/core/app/-/merge_requests/42", output: "ok" },
    });
    await runForgePrAction("/repo", repo, { kind: "edit", number: 42, base: "main", body: null });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_action", {
      repoPath: "/repo",
      repo,
      action: { kind: "edit", number: 42, base: "main", body: null },
      headBranch: null,
    });

    invokeMock.mockResolvedValueOnce("Existing MR body");
    expect(await readForgePrBody("/repo", repo, 42)).toBe("Existing MR body");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_pr_body", {
      repoPath: "/repo",
      repo,
      number: 42,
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

    invokeMock.mockResolvedValueOnce({ items: [], total_count: null, has_more: false, next_cursor: null });
    await importLinearIssues(" ENG ", 15, "cur-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_linear", {
      teamKey: "ENG",
      limit: 15,
      cursor: "cur-1",
    });

    invokeMock.mockResolvedValueOnce({ items: [], total_count: 10, has_more: false, next_cursor: null });
    await importJiraIssues({
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
      cursor: "tok-2",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_import_jira", {
      siteBaseUrl: "https://acme.atlassian.net",
      jql: "project = WAY",
      email: "ada@example.com",
      limit: 10,
      cursor: "tok-2",
    });

    invokeMock.mockResolvedValueOnce(undefined);
    await saveTrackerToken({ tracker: "linear", token: "  lin_api_secret  " });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_save_token", {
      tracker: "linear",
      token: "lin_api_secret",
      siteBaseUrl: null,
    });

    invokeMock.mockResolvedValueOnce(undefined);
    await saveTrackerToken({
      tracker: "jira",
      token: "jira_secret",
      siteBaseUrl: " https://team.atlassian.net ",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_tracker_save_token", {
      tracker: "jira",
      token: "jira_secret",
      siteBaseUrl: "https://team.atlassian.net",
    });
  });

  it("maps imported tracker issues onto workbench putTask payloads with revision lookup", async () => {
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
    expect(payload.expected_revision).toBe(0);
    expect(payload.status).toBe("in_progress");
    expect(payload.priority).toBe(0);
    expect(payload.primary_repository_id).toBe("repo-1");
    expect(payload.description).toContain("https://linear.app/acme/issue/ENG-1");
    expect(payload.source_tracker).toBe("linear");
    expect(payload.external_key).toBe("ENG-1");
    expect(payload.external_id).toBe("uuid-1");
    expect(payload.external_url).toBe("https://linear.app/acme/issue/ENG-1");

    const updatePayload = buildWorkbenchTaskFromImport(imported, "repo-1", "req-2", 4);
    expect(updatePayload.expected_revision).toBe(4);

    // First import: task does not exist yet -> expected_revision 0
    const getNotFound = vi.fn().mockRejectedValue(new WorkbenchError("not_found", "missing"));
    const putTaskFn = vi.fn().mockResolvedValue({ id: imported.id, revision: 1 });
    const first = await importTasksToWorkbench([imported], "repo-1", putTaskFn, () => "req-1", getNotFound);
    expect(first.imported).toHaveLength(1);
    expect(first.failed).toEqual([]);
    expect(putTaskFn).toHaveBeenLastCalledWith(
      expect.objectContaining({ id: imported.id, expected_revision: 0 }),
    );

    // Repeat import: task exists at revision 3 -> expected_revision 3 (no revision_conflict)
    const getExisting = vi.fn().mockResolvedValue({ id: imported.id, revision: 3 });
    const putUpdateFn = vi.fn().mockResolvedValue({ id: imported.id, revision: 4 });
    const second = await importTasksToWorkbench([imported], "repo-1", putUpdateFn, () => "req-2", getExisting);
    expect(second.imported).toHaveLength(1);
    expect(second.failed).toEqual([]);
    expect(putUpdateFn).toHaveBeenLastCalledWith(
      expect.objectContaining({ id: imported.id, expected_revision: 3 }),
    );

    // Non-not_found lookup error is reported in failed instead of blindly writing revision 0
    const getBroken = vi.fn().mockRejectedValue(new WorkbenchError("store_error", "db locked"));
    const putShouldNotRun = vi.fn();
    const broken = await importTasksToWorkbench([imported], "repo-1", putShouldNotRun, () => "req-3", getBroken);
    expect(broken.imported).toHaveLength(0);
    expect(broken.failed).toEqual([{ id: imported.id, error: "db locked" }]);
    expect(putShouldNotRun).not.toHaveBeenCalled();
  });

  it("looks up existing task revisions for preview status chips", async () => {
    const getTaskFn = vi.fn(async (id: string) => {
      if (id === "ext-linear-eng-1") return { revision: 2 };
      throw new WorkbenchError("not_found", "missing");
    });
    const revisions = await lookupExistingTaskRevisions(
      ["ext-linear-eng-1", "ext-linear-eng-2"],
      getTaskFn,
    );
    expect(revisions).toEqual({ "ext-linear-eng-1": 2 });
  });
});
