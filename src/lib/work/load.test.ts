import { describe, expect, it, vi } from "vitest";
import { loadWork, MAX_BINDING_LOOKUPS, MAX_OPERATION_PROBES } from "./load";
import { degradedSummary, UNBOUND_ROW_ID } from "./projection";

/** A fake IPC surface: every command answers from `answers`, or throws. */
function fakeInvoke(answers: Record<string, unknown | (() => unknown)>) {
  return vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    if (!(cmd in answers)) throw new Error(`unexpected command ${cmd}`);
    const answer = answers[cmd];
    const value = typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer;
    if (value instanceof Error) throw value;
    return value;
  });
}

const OK_TASKS = {
  available: true,
  store_path: "/repo/.devcouncil/state.sqlite",
  error: "",
  leases: [
    {
      task_id: "TASK-1",
      owner: "agent",
      agent: "claude",
      branch: "feature/x",
      status: "in_progress",
      created_at: "2026-09-01T12:00:00Z",
      expires_at: null,
    },
  ],
};

const OK_WORKTREES = [
  {
    path: "/repo",
    name: "repo",
    head: "a".repeat(40),
    branch: "main",
    is_bare: false,
    is_detached: false,
    is_main: true,
    is_locked: false,
    is_prunable: false,
    dirty_files: 0,
  },
];

const OK_GITHUB = {
  available: true,
  cli_present: true,
  host: "github.com",
  owner: "o",
  repo: "r",
  html_url: "",
  pull_requests: [],
  prs_truncated: false,
  issues: [],
  issues_truncated: false,
  issues_error: null,
  workflow_runs: [],
  runs_error: null,
  runs_truncated: false,
  releases: [],
  releases_truncated: false,
  releases_error: null,
  error: null,
  warnings: [],
};

const OK_GRANTS = {
  available: true,
  path: "/repo/.devcouncil/harness-grants.json",
  grants: [],
  error: "",
};

function baseAnswers(over: Record<string, unknown> = {}) {
  return {
    cmd_task_view: OK_TASKS,
    cmd_list_worktrees: OK_WORKTREES,
    cmd_github_context: OK_GITHUB,
    cmd_ledger_tail: [],
    cmd_grants_view: OK_GRANTS,
    cmd_worktree_task: null,
    cmd_repo_operation: null,
    cmd_task_scopes: [
      {
        id: "TASK-1",
        title: "Close the gate bypass",
        status: "in_progress",
        planned_files: [],
        agent_appended_files: [],
        forbidden_changes: [],
        allowed_commands: [],
      },
    ],
    ...over,
  };
}

describe("loadWork", () => {
  it("joins every source into rows", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_worktree_task: (args: { worktreePath: string }) =>
          args.worktreePath === "/repo" ? "TASK-1" : null,
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.degraded).toBe(false);
    expect(p.rows.map((r) => r.taskId)).toEqual(["TASK-1"]);
    expect(p.rows[0].title).toBe("Close the gate bypass");
    expect(p.rows[0].worktrees[0].worktree.path).toBe("/repo");
  });

  it("reads every task title in one scope request", async () => {
    // Each scope request authenticates the repository with a `git worktree
    // list`; one request per title was one git process per title per refresh.
    const leases = Array.from({ length: 20 }, (_, i) => ({
      ...OK_TASKS.leases[0],
      task_id: `TASK-${i}`,
    }));
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_task_view: { ...OK_TASKS, leases },
        cmd_task_scopes: (args: { taskIds: string[] }) =>
          args.taskIds.map((id) => ({
            id,
            title: `title of ${id}`,
            status: "in_progress",
            planned_files: [],
            agent_appended_files: [],
            forbidden_changes: [],
            allowed_commands: [],
          })),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    const scopeCalls = invoke.mock.calls.filter(([cmd]) => cmd.startsWith("cmd_task_scope"));
    expect(scopeCalls.map(([cmd]) => cmd)).toEqual(["cmd_task_scopes"]);
    expect(p.rows.find((r) => r.taskId === "TASK-7")?.title).toBe("title of TASK-7");
    expect(p.sources.tasks.ok).toBe(true);
  });

  it("names a failed title read and falls back to task ids", async () => {
    const invoke = fakeInvoke(baseAnswers({ cmd_task_scopes: new Error("store is locked") }));
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.sources.tasks.ok).toBe(false);
    expect(p.sources.tasks.detail).toContain("store is locked");
    const row = p.rows.find((r) => r.taskId === "TASK-1");
    expect(row?.title).toBe(""); // the row still renders, under its task id
  });

  it("degrades rather than blanking when one source fails", async () => {
    // A screen that vanishes on one bad source tells the reader less than one
    // that names the source.
    const invoke = fakeInvoke(baseAnswers({ cmd_github_context: new Error("gh: not found") }));
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.degraded).toBe(true);
    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("gh: not found");
    // The rest still assembled.
    expect(p.sources.tasks.ok).toBe(true);
    expect(p.rows.length).toBeGreaterThan(0);
  });

  it("treats an absent source as absent, not as a failure", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_task_view: { available: false, store_path: "", leases: [], error: "" },
        cmd_grants_view: { available: false, path: "", grants: [], error: "" },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.degraded).toBe(false);
    expect(p.sources.tasks.present).toBe(false);
    expect(p.sources.grants.present).toBe(false);
  });

  it("reports a store that exists and could not be read", async () => {
    // The distinction `available` + `error` exists to draw: no store here, and
    // a store we failed to open, are different facts.
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_task_view: {
          available: true,
          store_path: "/s",
          leases: [],
          error: "database is locked",
        },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.sources.tasks.ok).toBe(false);
    expect(p.sources.tasks.present).toBe(true);
    expect(p.sources.tasks.detail).toBe("database is locked");
    expect(p.degraded).toBe(true);
  });

  it("degrades github when a section inside it failed", async () => {
    // An empty runs list because `gh` choked is not the same fact as there
    // being no runs.
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_github_context: { ...OK_GITHUB, runs_error: "gh run list: HTTP 502" },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("502");
  });

  it("says so when it could not resolve every worktree binding", async () => {
    // Past the cap a worktree lands in the unbound bucket, which is exactly
    // what a genuinely unbound worktree looks like.
    const many = Array.from({ length: MAX_BINDING_LOOKUPS + 3 }, (_, i) => ({
      ...OK_WORKTREES[0],
      path: `/wt/${i}`,
      name: `${i}`,
      is_main: false,
    }));
    const invoke = fakeInvoke(baseAnswers({ cmd_list_worktrees: many }));
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain(`${MAX_BINDING_LOOKUPS}`);
    expect(p.degraded).toBe(true);
  });

  it("keeps rows but degrades the worktree source when a binding lookup throws", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_list_worktrees: [
          OK_WORKTREES[0],
          { ...OK_WORKTREES[0], path: "/wt/failed", name: "failed", is_main: false },
        ],
        cmd_worktree_task: (args: { worktreePath: string }) =>
          args.worktreePath === "/repo" ? "TASK-1" : new Error("ledger is locked"),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    // The row stays visible, but a failed lookup is not evidence that the
    // worktree is genuinely unbound. The warning above the rows must say the
    // binding could not be read and preserve the backend reason.
    expect(p.rows.find((r) => r.taskId === UNBOUND_ROW_ID)!.worktrees).toHaveLength(1);
    expect(p.rows.find((r) => r.taskId === "TASK-1")!.worktrees).toHaveLength(1);
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain("1 worktree");
    expect(p.sources.worktrees.detail).toContain("task binding");
    expect(p.sources.worktrees.detail).toContain("ledger is locked");
    expect(p.degraded).toBe(true);
    expect(degradedSummary(p.sources)).toContain("task binding");
  });

  it("never rejects", async () => {
    const invoke = vi.fn().mockRejectedValue(new Error("everything is on fire"));
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.degraded).toBe(true);
    expect(Object.values(p.sources).every((s) => !s.ok)).toBe(true);
    expect(p.rows).toEqual([]);
  });

  it("attaches a parked operation even when rows are keyed on tasks", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_worktree_task: () => "TASK-1",
        cmd_repo_operation: {
          kind: "Rebase",
          current_step: 2,
          total_steps: 7,
          head_ref: "feature",
          incoming_ref: null,
          conflicted_paths: ["a.ts"],
          conflicted_total: 1,
          available: ["abort"],
          warnings: [],
        },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.rows[0].operation?.kind).toBe("Rebase");
    expect(p.rows[0].worktrees[0].operation?.kind).toBe("Rebase");
  });

  it("degrades when an operation probe throws rather than calling the worktree idle", async () => {
    const invoke = fakeInvoke(baseAnswers({ cmd_repo_operation: new Error("git dir is locked") }));
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.degraded).toBe(true);
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain("git dir is locked");
    expect(p.rows[0]?.operation).toBeNull();
  });

  it("does not let a bare worktree steal an operation-probe slot", async () => {
    const probed: string[] = [];
    const many = [
      { ...OK_WORKTREES[0], path: "/bare", name: "bare", is_bare: true, is_main: false },
      ...Array.from({ length: MAX_OPERATION_PROBES }, (_, i) => ({
        ...OK_WORKTREES[0],
        path: `/wt/${i}`,
        name: `${i}`,
        is_main: false,
      })),
    ];
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_list_worktrees: many,
        cmd_repo_operation: (args: { repoPath: string }) => {
          probed.push(args.repoPath);
          return null;
        },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(probed).toHaveLength(MAX_OPERATION_PROBES);
    expect(probed).not.toContain("/bare");
    expect(probed).toContain(`/wt/${MAX_OPERATION_PROBES - 1}`);
    expect(p.sources.worktrees.ok).toBe(true);
  });

  it("says so when it could not probe every worktree for a parked operation", async () => {
    const many = Array.from({ length: MAX_OPERATION_PROBES + 4 }, (_, i) => ({
      ...OK_WORKTREES[0],
      path: `/wt/${i}`,
      name: `${i}`,
      is_main: false,
    }));
    const invoke = fakeInvoke(baseAnswers({ cmd_list_worktrees: many }));
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain(`${MAX_OPERATION_PROBES}`);
    expect(p.sources.worktrees.detail).toContain("parked operations");
    expect(p.degraded).toBe(true);
  });

  it("reads the ledger and the task store in one round of calls", async () => {
    const invoke = fakeInvoke(baseAnswers());
    await loadWork("/repo", { invoke: invoke as never });

    const commands = invoke.mock.calls.map((c) => c[0]);
    expect(commands).toContain("cmd_task_view");
    expect(commands).toContain("cmd_list_worktrees");
    expect(commands).toContain("cmd_github_context");
    expect(commands).toContain("cmd_ledger_tail");
    expect(commands).toContain("cmd_grants_view");
    expect(commands).toContain("cmd_repo_operation");
  });

  it("asks for dirty counts only, not the panel's full worktree scan", async () => {
    const invoke = fakeInvoke(baseAnswers());
    await loadWork("/repo", { invoke: invoke as never });
    const asked = invoke.mock.calls.filter((c) => c[0] === "cmd_list_worktrees");
    expect(asked).toHaveLength(1);
    expect(asked[0][1]).toEqual({ repoPath: "/repo", depth: "dirty" });
  });
});

describe("Overview source honesty", () => {
  it("surfaces partial GitHub warnings and both relevant truncation flags", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_github_context: {
          ...OK_GITHUB,
          warnings: ["PR response could not be parsed"],
          prs_truncated: true,
          runs_truncated: true,
        },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("PR response could not be parsed");
    expect(p.sources.github.detail).toMatch(/pull request.*truncated/i);
    expect(p.sources.github.detail).toMatch(/run.*truncated/i);
  });

  it.each([
    ["cmd_task_view", "tasks", OK_TASKS],
    ["cmd_github_context", "github", OK_GITHUB],
    ["cmd_grants_view", "grants", OK_GRANTS],
  ] as const)("keeps %s errors when available is false", async (command, source, value) => {
    const invoke = fakeInvoke(
      baseAnswers({ [command]: { ...value, available: false, error: "permission denied" } }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources[source].ok).toBe(false);
    expect(p.sources[source].detail).toContain("permission denied");
  });

  it.each([null, {}, "invalid"])("isolates a malformed worktree response: %j", async (value) => {
    const invoke = fakeInvoke(baseAnswers({ cmd_list_worktrees: value }));
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.tasks.ok).toBe(true);
  });

  it("isolates a synchronous IPC failure", async () => {
    const call = () => {
      throw new Error("bridge unavailable");
    };
    const p = await loadWork("/repo", { invoke: call });
    expect(Object.values(p.sources).every((source) => !source.ok)).toBe(true);
  });
});

it("bounds a hung source while preserving sources that answered", async () => {
  vi.useFakeTimers();
  try {
    const invoke = fakeInvoke(baseAnswers({ cmd_github_context: () => new Promise(() => {}) }));
    const loading = loadWork("/repo", { invoke: invoke as never, timeoutMs: 50 });
    await vi.advanceTimersByTimeAsync(50);
    const result = await loading;
    expect(result.sources.github.detail).toContain("deadline");
    expect(result.sources.tasks.ok).toBe(false); // title lookup missed the shared deadline
    expect(result.sources.ledger.ok).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});

it("starts no IPC for a cancelled load", async () => {
  const controller = new AbortController();
  controller.abort();
  const invoke = fakeInvoke(baseAnswers());
  const result = await loadWork("/repo", { invoke: invoke as never, signal: controller.signal });
  expect(invoke).not.toHaveBeenCalled();
  expect(result.degraded).toBe(true);
});
