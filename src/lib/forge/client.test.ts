import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildSyncTaskPreviews,
  buildWorkbenchTaskFromImport,
  dedupLabelForKey,
  deterministicExternalTaskId,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  getTaskSourceStatus,
  importJiraIssues,
  importLinearIssues,
  importNormalizedTasksToWorkbench,
  importTasksToWorkbench,
  loadForgeContext,
  loadTaskSourceConfig,
  postForgeNote,
  saveTaskSourceConfig,
  saveTaskSourceToken,
  syncTaskSource,
  type ExternalSourcesConfigFile,
  type ForgeRepoRef,
  type NormalizedExternalTask,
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

  it("invokes all 5 unified task_source IPC commands with exact Rust arg names", async () => {
    const cfg: ExternalSourcesConfigFile = {
      jira: {
        base_url: "https://team.atlassian.net",
        project_key: "ENG",
        email: "ada@example.com",
        account_id: "eng",
        enabled: true,
        configured: true,
        consent_at: 1700000000,
      },
    };
    invokeMock.mockResolvedValueOnce(cfg);
    expect(await loadTaskSourceConfig()).toEqual(cfg);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_config_load");

    invokeMock.mockResolvedValueOnce(cfg);
    expect(await saveTaskSourceConfig(cfg)).toEqual(cfg);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_config_save", { config: cfg });

    invokeMock.mockResolvedValueOnce(undefined);
    await saveTaskSourceToken("jira", " https://team.atlassian.net ", "tok-123");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_save_token", {
      sourceKind: "jira",
      account: "https://team.atlassian.net",
      token: "tok-123",
    });

    invokeMock.mockResolvedValueOnce([]);
    await getTaskSourceStatus();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_status");

    invokeMock.mockResolvedValueOnce({
      source_kind: "github",
      account_id: "acme/widgets",
      fetched: 0,
      imported: 0,
      skipped_existing: 0,
      tasks: [],
    });
    await syncTaskSource({
      sourceKind: "github",
      repoPath: "/repo",
      filter: { limit: 25 },
      incremental: true,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_sync", {
      sourceKind: "github",
      repoPath: "/repo",
      filter: { limit: 25 },
      incremental: true,
    });
  });

  it("reads existing task revisions by deterministic ID or dedup_key to avoid revision_conflict on re-sync", async () => {
    const existingTask: NormalizedExternalTask = {
      external_id: "ENG-42",
      source_kind: "jira",
      dedup_key: "a".repeat(64),
      title_clean: "Updated title from Jira",
      snippet_clean: "Updated description",
      state: "in progress",
      labels: ["backend"],
      assignee: "Ada",
      external_url: "https://team.atlassian.net/browse/ENG-42",
      updated_at: "2026-11-20T10:00:00Z",
      provenance: { source_kind: "jira" },
    };
    const newTask: NormalizedExternalTask = {
      external_id: "card-99",
      source_kind: "trello",
      dedup_key: "b".repeat(64),
      title_clean: "Brand new Trello card",
      snippet_clean: "Details",
      state: "open",
      labels: [],
      external_url: "https://trello.com/c/card99",
      updated_at: "2026-11-20T11:00:00Z",
      provenance: { source_kind: "trello" },
    };

    const existingByDedup = [
      {
        id: "custom-existing-id",
        revision: 4,
        labels: [dedupLabelForKey(existingTask.dedup_key)],
      },
    ];
    const notFoundGetTask = vi.fn().mockRejectedValue({ code: "not_found", message: "not found" });

    const previews = await buildSyncTaskPreviews(
      [existingTask, newTask],
      existingByDedup,
      notFoundGetTask,
    );
    expect(previews[0]?.action).toBe("update");
    expect(previews[0]?.targetId).toBe("custom-existing-id");
    expect(previews[0]?.existingRevision).toBe(4);
    expect(previews[1]?.action).toBe("new");
    expect(previews[1]?.targetId).toBe(deterministicExternalTaskId("trello", "card-99"));
    expect(previews[1]?.existingRevision).toBe(0);

    const writtenPayloads: Array<Record<string, unknown>> = [];
    const putTaskFn = vi.fn().mockImplementation(async (payload: Record<string, unknown>) => {
      writtenPayloads.push(payload);
      return { id: String(payload.id), revision: Number(payload.expected_revision) + 1 } as never;
    });

    const result = await importNormalizedTasksToWorkbench(
      [existingTask, newTask],
      "repo-1",
      putTaskFn,
      () => "req-sync",
      { existingTasks: existingByDedup, getTaskFn: notFoundGetTask },
    );
    expect(result.failed).toEqual([]);
    expect(result.updated).toBe(1);
    expect(result.created).toBe(1);
    expect(writtenPayloads[0]?.id).toBe("custom-existing-id");
    expect(writtenPayloads[0]?.expected_revision).toBe(4);
    expect(writtenPayloads[1]?.id).toBe("ext-trello-card-99");
    expect(writtenPayloads[1]?.expected_revision).toBe(0);
  });
});
