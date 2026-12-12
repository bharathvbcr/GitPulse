import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  buildWorkbenchTaskFromImport,
  collectForgeWarnings,
  discoverForgeRemote,
  forgeKindLabel,
  forgePrNoun,
  formatForgeCount,
  formatForgeTruncationNotice,
  importJiraIssues,
  importLinearIssues,
  importTasksToWorkbench,
  loadForgeContext,
  loadForgePage,
  mergeForgePageIntoContext,
  postForgeNote,
  type ForgeRepoRef,
  type WorkbenchImportedTask,
} from "./client";
import type { GitHubContext } from "../github/types";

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

  it("invokes cmd_forge_load_page with exact Rust arg names", async () => {
    const repo: ForgeRepoRef = {
      kind: "git_lab",
      host: "gitlab.com",
      owner: "acme/core",
      name: "app",
      full_path: "acme/core/app",
    };

    invokeMock.mockResolvedValueOnce({
      section: "pull_requests",
      pull_requests: [],
      total_count: 142,
      next_cursor: "3",
      truncated: true,
    });
    const page = await loadForgePage(repo, "pull_requests", " 2 ", 30);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_forge_load_page", {
      repo,
      section: "pull_requests",
      cursor: "2",
      perPage: 30,
    });
    expect(page.total_count).toBe(142);
    expect(page.next_cursor).toBe("3");
  });

  it("formats loaded vs total counts, truncation notices, warnings, and page merges", () => {
    expect(formatForgeCount(30, 142, true)).toBe("30 of 142");
    expect(formatForgeCount(30, undefined, true)).toBe("30+");
    expect(formatForgeCount(12, 12, false)).toBe("12");
    expect(formatForgeCount(0, undefined, false)).toBe("0");

    const baseCtx: GitHubContext = {
      available: true,
      cli_present: true,
      host: "gitlab.com",
      owner: "acme/platform",
      repo: "core",
      html_url: "https://gitlab.com/acme/platform/core",
      pull_requests: [
        {
          number: 42,
          title: "feat: stacked merge requests",
          state: "OPEN",
          head_ref: "feat/stack",
          base_ref: "main",
          url: "https://gitlab.com/acme/platform/core/-/merge_requests/42",
          is_draft: false,
          ci_status: "passed",
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-02T00:00:00Z",
          review_decision: "",
          first_review_at: "",
        },
      ],
      prs_truncated: true,
      prs_total: 2,
      prs_next_cursor: "2",
      issues: [],
      issues_truncated: true,
      issues_error: "Issues disabled",
      workflow_runs: [],
      runs_truncated: false,
      releases: [],
      warnings: ["GitLab issues: Issues disabled"],
    };

    expect(formatForgeTruncationNotice(baseCtx, "git_lab")).toBe(
      "Showing first 1 of 2 open merge requests and 0+ issues. Load more to inspect older items.",
    );
    expect(collectForgeWarnings(baseCtx)).toEqual(["GitLab issues: Issues disabled"]);

    const merged = mergeForgePageIntoContext(baseCtx, {
      section: "pull_requests",
      pull_requests: [
        { ...baseCtx.pull_requests[0] },
        { ...baseCtx.pull_requests[0], number: 41, title: "fix: paginate gitlab headers" },
      ],
      total_count: 2,
      next_cursor: undefined,
      truncated: false,
    });
    expect(merged.pull_requests.map((pr) => pr.number)).toEqual([42, 41]);
    expect(merged.prs_next_cursor).toBeUndefined();
    expect(merged.prs_truncated).toBe(false);
    expect(merged.prs_total).toBe(2);
  });
});
