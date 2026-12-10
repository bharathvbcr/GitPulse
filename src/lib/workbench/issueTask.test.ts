import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  batchCreateTasksFromIssues,
  createTaskFromIssue,
  findTaskForIssue,
  formatAcceptanceCriteria,
  formatAgentDescription,
  inferTaskKind,
  inferTaskPriority,
  inferTaskSeverity,
  isIssueInTask,
  isIssueInTasks,
  issueToTaskDraft,
  listAllRepositoryTasks,
  MAX_ISSUE_HYDRATION_CONCURRENCY,
  MAX_ISSUE_TASK_DESCRIPTION_BYTES,
  MAX_ISSUE_TASK_LABELS,
  MAX_ISSUE_TASK_TITLE,
  sanitizeIssueLabels,
  sanitizeIssueTitle,
} from "./issueTask";
import type { IssueInfo } from "../ops/model";
import type { TaskCard } from "./client";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";

function sampleIssue(overrides: Partial<IssueInfo> = {}): IssueInfo {
  return {
    number: 42,
    title: "Race condition in watcher sync loop",
    state: "open",
    url: "https://github.com/bharathvbcr/GitPulse/issues/42",
    labels: ["bug", "priority:high"],
    updated_at: "2026-09-21T07:00:00Z",
    author: "octocat",
    ...overrides,
  };
}

describe("sanitizeIssueTitle", () => {
  it("formats standard issue titles with issue number prefix", () => {
    expect(sanitizeIssueTitle("Broken scroll", 10)).toBe("[#10] Broken scroll");
  });

  it("handles empty or whitespace-only titles by defaulting to issue number", () => {
    expect(sanitizeIssueTitle("", 10)).toBe("[#10] Issue #10");
    expect(sanitizeIssueTitle("   ", 15)).toBe("[#15] Issue #15");
    expect(sanitizeIssueTitle(null, 12)).toBe("[#12] Issue #12");
  });

  it("strips ASCII control characters and newline escapes", () => {
    const dirty = "Title with \x00 null \x1F and \r\n newlines \x7F DEL";
    expect(sanitizeIssueTitle(dirty, 5)).toBe("[#5] Title with   null   and   newlines   DEL");
  });

  it("truncates excessively long titles to MAX_ISSUE_TASK_TITLE", () => {
    const huge = "a".repeat(500);
    const sanitized = sanitizeIssueTitle(huge, 100);
    expect(sanitized.length).toBe(MAX_ISSUE_TASK_TITLE);
    expect(sanitized.endsWith("…")).toBe(true);
  });
});

describe("inferTaskKind", () => {
  it("infers 'bug' for bug-related labels", () => {
    expect(inferTaskKind(["bug"])).toBe("bug");
    expect(inferTaskKind(["defect"])).toBe("bug");
    expect(inferTaskKind(["fix"])).toBe("bug");
    expect(inferTaskKind(["crash"])).toBe("bug");
    expect(inferTaskKind([])).toBe("bug");
  });

  it("infers 'feature' for enhancement or proposal labels", () => {
    expect(inferTaskKind(["enhancement"])).toBe("feature");
    expect(inferTaskKind(["feature"])).toBe("feature");
    expect(inferTaskKind(["feat: UI", "design"])).toBe("feature");
    expect(inferTaskKind(["proposal"])).toBe("feature");
  });

  it("infers 'task' for documentation, chore, or maintenance", () => {
    expect(inferTaskKind(["documentation"])).toBe("task");
    expect(inferTaskKind(["docs"])).toBe("task");
    expect(inferTaskKind(["chore"])).toBe("task");
    expect(inferTaskKind(["refactor"])).toBe("task");
  });
});

describe("inferTaskPriority and severity", () => {
  it("maps critical/urgent labels to priority 0 (Urgent) and critical severity", () => {
    expect(inferTaskPriority(["p0"])).toBe(0);
    expect(inferTaskPriority(["critical"])).toBe(0);
    expect(inferTaskPriority(["blocker"])).toBe(0);
    expect(inferTaskPriority(["urgent"])).toBe(0);
    expect(inferTaskPriority(["priority:urgent"])).toBe(0);
    expect(inferTaskSeverity(["critical"])).toBe("critical");
    expect(inferTaskSeverity(["sev1"])).toBe("critical");
  });

  it("maps high priority labels to priority 1 and high severity", () => {
    expect(inferTaskPriority(["p1"])).toBe(1);
    expect(inferTaskPriority(["high"])).toBe(1);
    expect(inferTaskPriority(["priority:high"])).toBe(1);
    expect(inferTaskPriority(["important"])).toBe(1);
    expect(inferTaskSeverity(["sev2"])).toBe("high");
  });

  it("maps medium labels to priority 2 and low labels to priority 3 (Low)", () => {
    expect(inferTaskPriority(["p2"])).toBe(2);
    expect(inferTaskPriority(["medium"])).toBe(2);
    expect(inferTaskPriority(["p3"])).toBe(3);
    expect(inferTaskPriority(["low"])).toBe(3);
    expect(inferTaskPriority(["minor"])).toBe(3);
    expect(inferTaskPriority(["trivial"])).toBe(3);
  });

  it("reads tracker spellings: case, spaces, and priority namespaces", () => {
    expect(inferTaskPriority(["P1"])).toBe(1);
    expect(inferTaskPriority(["Priority: High"])).toBe(1);
    expect(inferTaskPriority(["prio/critical"])).toBe(0);
    expect(inferTaskPriority(["severity:critical"])).toBe(0);
    expect(inferTaskPriority(["p0: outage"])).toBe(0);
    expect(inferTaskPriority(["priority/low"])).toBe(3);
  });

  it("does not read a word out of an unrelated label", () => {
    expect(inferTaskPriority(["area:low"])).toBe(2);
    expect(inferTaskPriority(["highlight", "below", "p10", "priority:"])).toBe(2);
  });

  it("lets the most urgent of several labels win, in any order", () => {
    expect(inferTaskPriority(["low", "high"])).toBe(1);
    expect(inferTaskPriority(["high", "low"])).toBe(1);
    expect(inferTaskPriority(["p3", "bug", "critical", "p1"])).toBe(0);
    expect(inferTaskPriority(["minor", "medium"])).toBe(2);
  });

  it("defaults to priority 2 (Normal) and null severity", () => {
    expect(inferTaskPriority([])).toBe(2);
    expect(inferTaskPriority(["random"])).toBe(2);
    expect(inferTaskPriority([42, null, {}])).toBe(2);
    expect(inferTaskPriority(undefined as unknown as string[])).toBe(2);
    expect(inferTaskSeverity([])).toBeNull();
  });
});

describe("sanitizeIssueLabels", () => {
  it("always includes 'github-issue' and 'issue-<num>'", () => {
    const labels = sanitizeIssueLabels(["frontend"], 42);
    expect(labels).toContain("github-issue");
    expect(labels).toContain("issue-42");
    expect(labels).toContain("frontend");
  });

  it("deduplicates labels case-insensitively", () => {
    const labels = sanitizeIssueLabels(["Bug", "BUG", "bug"], 1);
    const bugCount = labels.filter((l) => l === "bug").length;
    expect(bugCount).toBe(1);
  });

  it("caps total labels at MAX_ISSUE_TASK_LABELS", () => {
    const manyLabels = Array.from({ length: 50 }, (_, i) => `label-${i}`);
    const sanitized = sanitizeIssueLabels(manyLabels, 10);
    expect(sanitized.length).toBeLessThanOrEqual(MAX_ISSUE_TASK_LABELS);
  });
});

describe("formatAgentDescription", () => {
  it("includes issue metadata and the person's own instructions, but no generic agent workflow", () => {
    const issue = sampleIssue();
    const desc = formatAgentDescription(issue, "Keep the public API stable.");
    expect(desc).toContain("GitHub Issue #42: Race condition in watcher sync loop");
    expect(desc).toContain("https://github.com/bharathvbcr/GitPulse/issues/42");
    expect(desc).toContain("@octocat");
    expect(desc).toContain("### Additional Instructions\nKeep the public API stable.");
    // The brief every lane delivers opens with the store's agent guidance; a
    // narrower copy stored in the task would age apart from it.
    expect(desc).not.toContain("Coding Agent Workflow");
    expect(desc).not.toContain("DevMap");
  });

  it("bounds output strictly within 64 KB", () => {
    const hugeGuidance = "x".repeat(100_000);
    const issue = sampleIssue();
    const desc = formatAgentDescription(issue, hugeGuidance);
    const bytes = new TextEncoder().encode(desc).length;
    expect(bytes).toBeLessThanOrEqual(MAX_ISSUE_TASK_DESCRIPTION_BYTES);
    expect(desc).toContain("Description truncated");
  });
});

describe("formatAcceptanceCriteria", () => {
  it("generates clear resolution and verification criteria", () => {
    const issue = sampleIssue();
    const criteria = formatAcceptanceCriteria(issue);
    expect(criteria).toHaveLength(2);
    expect(criteria[0]).toContain("Resolve GitHub issue #42");
    expect(criteria[1]).toContain("automated test suite");
  });
});

describe("isIssueInTask and findTaskForIssue", () => {
  const card1: TaskCard = {
    id: "task-1",
    revision: 1,
    updated_at: 100,
    title: "[#42] Fix watcher race",
    kind: "bug",
    status: "backlog",
    priority: 2,
    severity: null,
    owner: null,
    due_at: null,
    labels: ["github-issue", "issue-42"],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 0, archived: false, completed_at: null,
  };

  const card2: TaskCard = {
    id: "task-2",
    revision: 1,
    updated_at: 100,
    title: "Unrelated task without number",
    kind: "feature",
    status: "backlog",
    priority: 1,
    severity: null,
    owner: null,
    due_at: null,
    labels: ["ui"],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 1, archived: false, completed_at: null,
  };

  it("matches by label or title", () => {
    expect(isIssueInTask(card1, 42)).toBe(true);
    expect(isIssueInTask(card2, 42)).toBe(false);
    expect(isIssueInTask(card1, 99)).toBe(false);
  });

  it("finds matching task from list", () => {
    const tasks = [card1, card2];
    expect(findTaskForIssue(tasks, 42)).toBe(card1);
    expect(findTaskForIssue(tasks, 99)).toBeUndefined();
    expect(isIssueInTasks(tasks, 42)).toBe(true);
    expect(isIssueInTasks(tasks, 99)).toBe(false);
  });

  it("does NOT match cross-referenced issue numbers in other task titles (false positive prevention)", () => {
    const cardReferencing42: TaskCard = {
      id: "task-100",
      revision: 1,
      updated_at: 100,
      title: "[#100] Fix regression introduced in #42",
      kind: "bug",
      status: "backlog",
      priority: 2,
      severity: null,
      owner: null,
      due_at: null,
      labels: ["github-issue", "issue-100"],
      repository_ids: ["repo-1"],
      primary_repository_id: "repo-1",
      home_workspace_id: null,
      position: 0, archived: false, completed_at: null,
    };
    expect(isIssueInTask(cardReferencing42, 100)).toBe(true);
    // Crucial check: Issue #42 must NOT match cardReferencing42!
    expect(isIssueInTask(cardReferencing42, 42)).toBe(false);
  });

  it("matches supported title prefix variations for issue numbers", () => {
    const cardColon: TaskCard = { ...card1, title: "#42: Fix watcher race", labels: [] };
    const cardDash: TaskCard = { ...card1, title: "#42 - Fix watcher race", labels: [] };
    const cardTag: TaskCard = { ...card1, title: "[Issue #42] Fix watcher race", labels: [] };
    const cardSpace: TaskCard = { ...card1, title: "#42 Fix watcher race", labels: [] };
    const cardOther: TaskCard = { ...card1, title: "#420 Fix watcher race", labels: [] };

    expect(isIssueInTask(cardColon, 42)).toBe(true);
    expect(isIssueInTask(cardDash, 42)).toBe(true);
    expect(isIssueInTask(cardTag, 42)).toBe(true);
    expect(isIssueInTask(cardSpace, 42)).toBe(true);
    expect(isIssueInTask(cardOther, 42)).toBe(false);
  });

  it("matches tasks regardless of task status (backlog, ready, in_progress, review, done)", () => {
    const statuses = ["backlog", "ready", "in_progress", "review", "done"] as const;
    for (const status of statuses) {
      const card: TaskCard = { ...card1, status };
      expect(isIssueInTask(card, 42)).toBe(true);
    }
  });
});

describe("issueToTaskDraft", () => {
  it("converts IssueInfo to TaskDraft with all constraints satisfied", () => {
    const issue = sampleIssue();
    const draft = issueToTaskDraft(issue, "repo-123");

    expect(draft.title).toBe("[#42] Race condition in watcher sync loop");
    expect(draft.kind).toBe("bug");
    expect(draft.status).toBe("backlog");
    expect(draft.priority).toBe(1);
    expect(draft.primary_repository_id).toBe("repo-123");
    expect(draft.repository_ids).toEqual(["repo-123"]);
    expect(draft.labels).toContain("github-issue");
    expect(draft.labels).toContain("issue-42");
    expect(draft.acceptance_criteria.length).toBeGreaterThanOrEqual(2);
    expect(draft.description).toContain("## GitHub Issue #42");
  });
});

describe("createTaskFromIssue and batchCreateTasksFromIssues", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("registers repository, hydrates issue body lazily, writes task, and links sync record through Tauri IPC", async () => {
    const linkPayloads: Array<Record<string, unknown>> = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "cmd_workbench_register_repository") {
        return JSON.stringify({
          ok: true,
          repository: {
            id: "repo-abc",
            revision: 1,
            updated_at: 100,
            name: "gitpulse",
            identity_key: "local:/path",
            remote_url: "https://github.com/bharathvbcr/GitPulse.git",
          },
        });
      }
      if (cmd === "cmd_workbench_request") {
        const { method, input } = args as { method: string; input: string };
        const parsed = JSON.parse(input);
        if (method === "github_sync.fetch_issue") {
          return JSON.stringify({
            ok: true,
            repo_slug: "bharathvbcr/GitPulse",
            issue: {
              number: parsed.issue_number,
              title: "Race condition in watcher sync loop",
              body: "Steps to reproduce:\n1. Open two worktrees\n2. Observe duplicate events",
              state: "OPEN",
              author: "octocat",
              labels: ["bug", "priority:high"],
              assignees: [],
              comments_count: 1,
              url: `https://github.com/bharathvbcr/GitPulse/issues/${parsed.issue_number}`,
              created_at: "2026-09-20T07:00:00Z",
              updated_at: "2026-09-21T07:00:00Z",
            },
          });
        }
        if (method === "github_sync.link") {
          linkPayloads.push(parsed);
          return JSON.stringify({
            ok: true,
            item: {
              id: parsed.id ?? "sync-42",
              revision: 1,
              ...parsed,
              pending_proposal: null,
              last_dismissed_digest: null,
              created_at: 101,
              updated_at: 101,
            },
          });
        }
        return JSON.stringify({
          ok: true,
          item: {
            id: parsed.id,
            revision: 1,
            updated_at: 101,
            due_at: parsed.due_at ?? null,
            severity: parsed.severity ?? null,
            owner: parsed.owner ?? null,
            home_workspace_id: parsed.home_workspace_id ?? null,
            ...parsed,
          },
        });
      }
      return JSON.stringify({ ok: true });
    });

    const issue = sampleIssue();
    const task = await createTaskFromIssue(issue, "/path/to/repo");

    expect(task.id).toBeDefined();
    expect(task.title).toBe("[#42] Race condition in watcher sync loop");
    expect(task.primary_repository_id).toBe("repo-abc");
    expect(task.description).toContain("### Issue Description");
    expect(task.description).toContain("Observe duplicate events");
    expect(invoke).toHaveBeenCalledWith("cmd_workbench_register_repository", expect.any(Object));
    expect(linkPayloads).toHaveLength(1);
    expect(linkPayloads[0]).toMatchObject({
      task_id: task.id,
      repo_slug: "bharathvbcr/GitPulse",
      issue_number: 42,
      outbound_opt_in: false,
      last_seen: {
        title: "Race condition in watcher sync loop",
        body: "Steps to reproduce:\n1. Open two worktrees\n2. Observe duplicate events",
        state: "open",
        labels: ["bug", "priority:high"],
      },
    });
  });

  it("reports hydration failures without saving a bodyless task", async () => {
    const putCalls: unknown[] = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "cmd_workbench_register_repository") {
        return JSON.stringify({
          ok: true,
          repository: {
            id: "repo-abc",
            revision: 1,
            updated_at: 100,
            name: "gitpulse",
            identity_key: "local:/path",
            remote_url: "https://github.com/bharathvbcr/GitPulse.git",
          },
        });
      }
      if (cmd === "cmd_workbench_request") {
        const { method, input } = args as { method: string; input: string };
        const parsed = JSON.parse(input);
        if (method === "github_sync.fetch_issue") {
          return JSON.stringify({
            ok: false,
            code: "transport_error",
            message: `gh issue view failed for #${parsed.issue_number}`,
          });
        }
        if (method === "items.put") {
          putCalls.push(parsed);
        }
      }
      return JSON.stringify({ ok: true });
    });

    await expect(createTaskFromIssue(sampleIssue({ number: 99 }), "/path/to/repo")).rejects.toThrow(
      /gh issue view failed for #99/,
    );
    expect(putCalls).toHaveLength(0);

    const batch = await batchCreateTasksFromIssues(
      [sampleIssue({ number: 99, title: "Broken hydration" })],
      "/path/to/repo",
      [],
    );
    expect(batch.created).toHaveLength(0);
    expect(batch.errors).toHaveLength(1);
    expect(batch.errors[0]).toMatchObject({ number: 99 });
    expect(batch.errors[0].error).toContain("#99");
    expect(putCalls).toHaveLength(0);
  });

  it("skips issues that already have tasks and caps hydration concurrency to <= 4 during batch creation", async () => {
    let activeFetches = 0;
    let peakFetches = 0;

    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "cmd_workbench_register_repository") {
        return JSON.stringify({
          ok: true,
          repository: {
            id: "repo-abc",
            revision: 1,
            updated_at: 100,
            name: "gitpulse",
            identity_key: "local:/path",
            remote_url: "https://github.com/bharathvbcr/GitPulse.git",
          },
        });
      }
      if (cmd === "cmd_workbench_request") {
        const { method, input } = args as { method: string; input: string };
        const parsed = JSON.parse(input);
        if (method === "github_sync.fetch_issue") {
          activeFetches += 1;
          peakFetches = Math.max(peakFetches, activeFetches);
          await new Promise((r) => setTimeout(r, 15));
          activeFetches -= 1;
          return JSON.stringify({
            ok: true,
            repo_slug: "bharathvbcr/GitPulse",
            issue: {
              number: parsed.issue_number,
              title: `New issue ${parsed.issue_number}`,
              body: `Hydrated body for #${parsed.issue_number}`,
              state: "OPEN",
              author: "octocat",
              labels: ["bug"],
              assignees: [],
              comments_count: 0,
              url: `https://github.com/bharathvbcr/GitPulse/issues/${parsed.issue_number}`,
              created_at: "2026-09-20T07:00:00Z",
              updated_at: "2026-09-21T07:00:00Z",
            },
          });
        }
        if (method === "github_sync.link") {
          return JSON.stringify({
            ok: true,
            item: {
              id: `sync-${parsed.issue_number}`,
              revision: 1,
              ...parsed,
              pending_proposal: null,
              last_dismissed_digest: null,
              created_at: 101,
              updated_at: 101,
            },
          });
        }
        return JSON.stringify({
          ok: true,
          item: {
            id: parsed.id,
            revision: 1,
            updated_at: 101,
            due_at: parsed.due_at ?? null,
            severity: parsed.severity ?? null,
            owner: parsed.owner ?? null,
            home_workspace_id: parsed.home_workspace_id ?? null,
            ...parsed,
          },
        });
      }
      return JSON.stringify({ ok: true });
    });

    const existingCard: TaskCard = {
      id: "task-10",
      revision: 1,
      updated_at: 100,
      title: "[#10] Already imported",
      kind: "bug",
      status: "backlog",
      priority: 1,
      severity: null,
      owner: null,
      due_at: null,
      labels: ["issue-10"],
      repository_ids: ["repo-abc"],
      primary_repository_id: "repo-abc",
      home_workspace_id: null,
      position: 0, archived: false, completed_at: null,
    };

    const issues: IssueInfo[] = [
      sampleIssue({ number: 10, title: "Already imported" }),
      ...Array.from({ length: 8 }, (_, idx) =>
        sampleIssue({ number: 11 + idx, title: `New issue ${11 + idx}` }),
      ),
    ];

    const result = await batchCreateTasksFromIssues(issues, "/path/to/repo", [existingCard]);

    expect(result.skipped).toBe(1);
    expect(result.errors).toHaveLength(0);
    expect(result.created).toHaveLength(8);
    expect(result.created[0].title).toBe("[#11] New issue 11");
    expect(result.created[0].description).toContain("Hydrated body for #11");
    expect(peakFetches).toBeGreaterThan(1);
    expect(peakFetches).toBeLessThanOrEqual(MAX_ISSUE_HYDRATION_CONCURRENCY);
    expect(MAX_ISSUE_HYDRATION_CONCURRENCY).toBeLessThanOrEqual(4);
  });
});

describe("listAllRepositoryTasks", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("returns an empty array when repositoryId is blank", async () => {
    const tasks = await listAllRepositoryTasks("");
    expect(tasks).toEqual([]);
  });

  it("paginates tasks across multiple pages until all are retrieved", async () => {
    const cardA: TaskCard = {
      id: "task-a",
      revision: 1,
      updated_at: 100,
      title: "[#1] First issue",
      kind: "bug",
      status: "in_progress",
      priority: 1,
      severity: null,
      owner: null,
      due_at: null,
      labels: ["issue-1"],
      repository_ids: ["repo-x"],
      primary_repository_id: "repo-x",
      home_workspace_id: null,
      position: 0, archived: false, completed_at: null,
    };
    const cardB: TaskCard = {
      id: "task-b",
      revision: 1,
      updated_at: 101,
      title: "[#2] Second issue",
      kind: "feature",
      status: "done",
      priority: 2,
      severity: null,
      owner: null,
      due_at: null,
      labels: ["issue-2"],
      repository_ids: ["repo-x"],
      primary_repository_id: "repo-x",
      home_workspace_id: null,
      position: 1, archived: false, completed_at: null,
    };

    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "cmd_workbench_request") {
        const payload = args as { method: string; input: string };
        const parsed = JSON.parse(payload.input);
        if (parsed.cursor === "page-2") {
          return JSON.stringify({
            ok: true,
            items: [cardB],
            total: 2,
            shown: 1,
            has_more: false,
            next_cursor: null,
          });
        }
        return JSON.stringify({
          ok: true,
          items: [cardA],
          total: 2,
          shown: 1,
          has_more: true,
          next_cursor: "page-2",
        });
      }
      return JSON.stringify({ ok: true });
    });

    const tasks = await listAllRepositoryTasks("repo-x", 100);
    expect(tasks).toHaveLength(2);
    expect(tasks[0].id).toBe("task-a");
    expect(tasks[0].status).toBe("in_progress");
    expect(tasks[1].id).toBe("task-b");
    expect(tasks[1].status).toBe("done");
  });

  it("respects maxTasks budget and caps results", async () => {
    const card = (i: number): TaskCard => ({
      id: `task-${i}`,
      revision: 1,
      updated_at: 100,
      title: `Task ${i}`,
      kind: "task",
      status: "ready",
      priority: 1,
      severity: null,
      owner: null,
      due_at: null,
      labels: [],
      repository_ids: ["repo-x"],
      primary_repository_id: "repo-x",
      home_workspace_id: null,
      position: i, archived: false, completed_at: null,
    });

    vi.mocked(invoke).mockImplementation(async () => {
      return JSON.stringify({
        ok: true,
        items: [card(1), card(2), card(3), card(4)],
        total: 4,
        shown: 4,
        has_more: false,
        next_cursor: null,
      });
    });

    const tasks = await listAllRepositoryTasks("repo-x", 2);
    expect(tasks).toHaveLength(2);
    expect(tasks[0].id).toBe("task-1");
    expect(tasks[1].id).toBe("task-2");
  });
});
