// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const recordVerdict = vi.hoisted(() => vi.fn());
vi.mock("../stores/harnessStore", () => ({ harnessStore: { recordVerdict } }));

import {
  BITBUCKET_CAPABILITIES,
  buildWorkbenchTaskFromImport,
  defaultForgeCapabilities,
  deleteIntegrationToken,
  discoverForgeRemote,
  forgeCount,
  forgeKindLabel,
  forgePrNoun,
  GITHUB_CAPABILITIES,
  GITLAB_CAPABILITIES,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  integrationTokenStatus,
  loadForgeContext,
  postForgeNote,
  saveIntegrationToken,
  trackerImportSummary,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";
import { WorkbenchError } from "../workbench/client";

describe("forge/client — all 5 Wave-2 multi-forge & tracker IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("formats forge labels and nouns accurately", () => {
    expect(forgeKindLabel("git_lab")).toBe("GitLab");
    expect(forgeCount(30, true)).toBe("30+");
    expect(forgeCount(30, false)).toBe("30");
    expect(forgeCount(0, undefined)).toBe("0");
    expect(forgeKindLabel("bitbucket")).toBe("Bitbucket");
    expect(forgeKindLabel("git_hub")).toBe("GitHub");
    expect(forgePrNoun("git_lab")).toBe("Merge Request");
    expect(forgePrNoun("bitbucket")).toBe("Pull Request");
    expect(forgePrNoun("git_hub")).toBe("Pull Request");
  });

  it("declares accurate default capabilities per forge kind", () => {
    expect(defaultForgeCapabilities("git_hub")).toEqual(GITHUB_CAPABILITIES);
    expect(defaultForgeCapabilities("git_lab")).toEqual(GITLAB_CAPABILITIES);
    expect(defaultForgeCapabilities("bitbucket")).toEqual(BITBUCKET_CAPABILITIES);
    expect(GITLAB_CAPABILITIES).toEqual({
      view_detail: true,
      view_diff: true,
      create: true,
      approve: true,
      merge: true,
      inline_threads: false,
      check_logs: false,
      update_branch: false,
    });
    expect(BITBUCKET_CAPABILITIES).toEqual({
      view_detail: false,
      view_diff: false,
      create: false,
      approve: false,
      merge: false,
      inline_threads: false,
      check_logs: false,
      update_branch: false,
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

    const policy = { status: "allow", checked: true };
    const receipt = { id: "note-1", url: null, body: "LGTM" };
    invokeMock.mockResolvedValueOnce({ policy, output: receipt });
    expect(await postForgeNote("/repo", repo, 42, "LGTM")).toEqual(receipt);
    expect(recordVerdict).toHaveBeenCalledExactlyOnceWith(policy, "/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_post_note", {
      repoPath: "/repo",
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

  it("sends the token commands the arguments Rust names", async () => {
    invokeMock.mockResolvedValue({ source: "store", store_error: null });
    const token = "not-a-real-token";
    expect(await saveIntegrationToken("gitlab", "gitlab.com", token)).toEqual({ source: "store", store_error: null });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_integration_token_save", {
      provider: "gitlab",
      site: "gitlab.com",
      token,
    });
    await integrationTokenStatus("linear", null);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_integration_token_status", { provider: "linear", site: null });
    await deleteIntegrationToken("jira", "https://acme.atlassian.net");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_integration_token_delete", {
      provider: "jira",
      site: "https://acme.atlassian.net",
    });
  });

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
  const notFound = () => Promise.reject(new WorkbenchError("E_NOT_FOUND", "Not found."));

  it("maps imported tracker issues onto workbench putTask payloads", async () => {
    const payload = buildWorkbenchTaskFromImport(imported, "repo-1", "req-1");
    expect(payload.id).toBe("ext-linear-eng-1");
    expect(payload.status).toBe("in_progress");
    expect(payload.priority).toBe(0);
    expect(payload.primary_repository_id).toBe("repo-1");
    expect(payload.description).toContain("https://linear.app/acme/issue/ENG-1");

    const putTaskFn = vi.fn().mockResolvedValue({ id: imported.id });
    const res = await importTasksToWorkbench([imported], "repo-1", putTaskFn, () => "req-1", notFound);
    expect(res.imported).toHaveLength(1);
    expect(res.skipped).toEqual([]);
    expect(res.failed).toEqual([]);
  });

  it("leaves a task imported before as it is and still imports the new ones", async () => {
    const fresh = { ...imported, id: "ext-linear-eng-2" };
    const putTaskFn = vi.fn(async (input: Record<string, unknown>) => ({ id: input.id }) as never);
    const getTaskFn = vi.fn((id: string) => (id === imported.id ? Promise.resolve({ id, revision: 7 }) : notFound()));
    const res = await importTasksToWorkbench([imported, fresh], "repo-1", putTaskFn, () => "req-1", getTaskFn);

    expect(putTaskFn).toHaveBeenCalledOnce();
    expect(putTaskFn.mock.calls[0]?.[0]).toMatchObject({ id: fresh.id, expected_revision: 0 });
    expect(res.skipped).toEqual([imported.id]);
    expect(res.failed).toEqual([]);
    expect(trackerImportSummary(res)).toBe(
      "Imported 1 issue(s) onto the Task Board. 1 imported before and left unchanged.",
    );
  });

  it("does not write when it couldn't tell whether the task exists", async () => {
    const putTaskFn = vi.fn();
    const busy = () => Promise.reject(new WorkbenchError("busy", "Task storage is busy."));
    const res = await importTasksToWorkbench([imported], "repo-1", putTaskFn, () => "req-1", busy);
    expect(putTaskFn).not.toHaveBeenCalled();
    expect(res.failed).toEqual([{ id: imported.id, error: "Task storage is busy." }]);
    expect(trackerImportSummary(res)).toBe("Imported 0 issue(s); 1 failed (Task storage is busy.).");
  });
});
