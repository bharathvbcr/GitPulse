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
  lookupExistingTaskRevisions,
  postForgeNote,
  saveTrackerToken,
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
