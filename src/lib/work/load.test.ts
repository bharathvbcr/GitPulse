// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

const OK_GRANTS = { available: true, path: "/repo/.devcouncil/harness-grants.json", grants: [], error: "" };

const OK_COLLISIONS = {
  ok: true,
  error: "",
  overlapping_files: 0,
  worktrees_involved: 0,
  scanned_worktrees: 1,
  unscanned_worktrees: 0,
  failed_worktrees: 0,
  truncated: false,
  shared_worktree_files: 0,
  shared_worktrees: [],
  sessions_ok: true,
  sessions_error: "",
  items: [],
};

function makeSnapshot(over: {
  tasks?: { ok: boolean; value: unknown; error: string | null };
  worktrees?: { ok: boolean; value: unknown; error: string | null };
  operations?: { ok: boolean; value: unknown; error: string | null };
  bindings?: { ok: boolean; value: unknown; error: string | null };
  scopes?: { ok: boolean; value: unknown; error: string | null };
  ledger?: { ok: boolean; value: unknown; error: string | null };
  grants?: { ok: boolean; value: unknown; error: string | null };
  collisions?: { ok: boolean; value: unknown; error: string | null };
  truncation?: Partial<{
    operations_truncated: boolean;
    operations_probed: number;
    operations_total: number;
    bindings_truncated: boolean;
    bindings_looked_up: number;
    bindings_total: number;
    titles_truncated: boolean;
    titles_loaded: number;
    titles_total: number;
    ledger_limit: number;
  }>;
} = {}) {
  return {
    tasks: over.tasks ?? { ok: true, value: OK_TASKS, error: null },
    worktrees: over.worktrees ?? { ok: true, value: OK_WORKTREES, error: null },
    operations: over.operations ?? {
      ok: true,
      value: {
        by_path: { "/repo": null },
        failed: 0,
        first_error: null,
        total_candidates: 1,
        probed: 1,
        truncated: false,
      },
      error: null,
    },
    bindings: over.bindings ?? {
      ok: true,
      value: {
        by_path: {},
        failed: 0,
        first_error: null,
        total_worktrees: 1,
        looked_up: 1,
        truncated: false,
      },
      error: null,
    },
    scopes: over.scopes ?? {
      ok: true,
      value: {
        items: [{ id: "TASK-1", title: "Close the gate bypass", status: "in_progress", planned_files: [], agent_appended_files: [], forbidden_changes: [], allowed_commands: [] }],
        total_task_ids: 1,
        requested: 1,
        truncated: false,
      },
      error: null,
    },
    ledger: over.ledger ?? { ok: true, value: [], error: null },
    grants: over.grants ?? { ok: true, value: OK_GRANTS, error: null },
    collisions: over.collisions ?? { ok: true, value: OK_COLLISIONS, error: null },
    truncation: {
      operations_truncated: false,
      operations_probed: 1,
      operations_total: 1,
      bindings_truncated: false,
      bindings_looked_up: 1,
      bindings_total: 1,
      titles_truncated: false,
      titles_loaded: 1,
      titles_total: 1,
      ledger_limit: 500,
      ...over.truncation,
    },
  };
}

function baseAnswers(over: Record<string, unknown> = {}) {
  return {
    cmd_work_snapshot: makeSnapshot(),
    cmd_github_context: OK_GITHUB,
    ...over,
  };
}

describe("loadWork", () => {
  it("joins every source into rows", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          bindings: {
            ok: true,
            value: { by_path: { "/repo": "TASK-1" }, failed: 0, first_error: null, total_worktrees: 1, looked_up: 1, truncated: false },
            error: null,
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.degraded).toBe(false);
    expect(p.rows.map((r) => r.taskId)).toEqual(["TASK-1"]);
    expect(p.rows[0].title).toBe("Close the gate bypass");
    expect(p.rows[0].worktrees[0].worktree.path).toBe("/repo");
  });

  it("reads every task title in the composite snapshot without extra scope IPCs", async () => {
    const leases = Array.from({ length: 20 }, (_, i) => ({ ...OK_TASKS.leases[0], task_id: `TASK-${i}` }));
    const items = leases.map((l) => ({
      id: l.task_id,
      title: `title of ${l.task_id}`,
      status: "in_progress",
      planned_files: [],
      agent_appended_files: [],
      forbidden_changes: [],
      allowed_commands: [],
    }));
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          tasks: { ok: true, value: { ...OK_TASKS, leases }, error: null },
          scopes: { ok: true, value: { items, total_task_ids: 20, requested: 20, truncated: false }, error: null },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    const scopeCalls = invoke.mock.calls.filter(([cmd]) => cmd.startsWith("cmd_task_scope"));
    expect(scopeCalls).toHaveLength(0);
    expect(p.rows.find((r) => r.taskId === "TASK-7")?.title).toBe("title of TASK-7");
    expect(p.sources.tasks.ok).toBe(true);
  });

  it("names a failed title read and falls back to task ids", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          scopes: {
            ok: false,
            value: { items: [], total_task_ids: 1, requested: 1, truncated: false },
            error: "store is locked",
          },
        }),
      }),
    );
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
        cmd_work_snapshot: makeSnapshot({
          tasks: { ok: true, value: { available: false, store_path: "", leases: [], error: "" }, error: null },
          grants: { ok: true, value: { available: false, path: "", grants: [], error: "" }, error: null },
          scopes: { ok: true, value: { items: [], total_task_ids: 0, requested: 0, truncated: false }, error: null },
        }),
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
        cmd_work_snapshot: makeSnapshot({
          tasks: { ok: true, value: { available: true, store_path: "/s", leases: [], error: "database is locked" }, error: null },
        }),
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
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          worktrees: { ok: true, value: many, error: null },
          bindings: {
            ok: true,
            value: {
              by_path: {},
              failed: 0,
              first_error: null,
              total_worktrees: many.length,
              looked_up: MAX_BINDING_LOOKUPS,
              truncated: true,
            },
            error: null,
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });

    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain(`${MAX_BINDING_LOOKUPS}`);
    expect(p.degraded).toBe(true);
  });

  it("keeps rows but degrades the worktree source when a binding lookup throws", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          worktrees: {
            ok: true,
            value: [
              OK_WORKTREES[0],
              { ...OK_WORKTREES[0], path: "/wt/failed", name: "failed", is_main: false },
            ],
            error: null,
          },
          bindings: {
            ok: false,
            value: {
              by_path: { "/repo": "TASK-1" },
              failed: 1,
              first_error: "ledger is locked",
              total_worktrees: 2,
              looked_up: 2,
              truncated: false,
            },
            error: "couldn't read task binding for 1 worktree (ledger is locked)",
          },
        }),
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
        cmd_work_snapshot: makeSnapshot({
          bindings: {
            ok: true,
            value: { by_path: { "/repo": "TASK-1" }, failed: 0, first_error: null, total_worktrees: 1, looked_up: 1, truncated: false },
            error: null,
          },
          operations: {
            ok: true,
            value: {
              by_path: {
                "/repo": {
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
              },
              failed: 0,
              first_error: null,
              total_candidates: 1,
              probed: 1,
              truncated: false,
            },
            error: null,
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.rows[0].operation?.kind).toBe("Rebase");
    expect(p.rows[0].worktrees[0].operation?.kind).toBe("Rebase");
  });

  it("degrades when an operation probe throws rather than calling the worktree idle", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          operations: {
            ok: false,
            value: {
              by_path: {},
              failed: 1,
              first_error: "git dir is locked",
              total_candidates: 1,
              probed: 1,
              truncated: false,
            },
            error: "couldn't read parked operations for 1 worktree (git dir is locked)",
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.degraded).toBe(true);
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain("git dir is locked");
    expect(p.rows[0]?.operation).toBeNull();
  });

  it("does not degrade when bare worktrees are excluded from operation-probe cap", async () => {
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
        cmd_work_snapshot: makeSnapshot({
          worktrees: { ok: true, value: many, error: null },
          operations: {
            ok: true,
            value: {
              by_path: Object.fromEntries(many.slice(1).map((w) => [w.path, null])),
              failed: 0,
              first_error: null,
              total_candidates: MAX_OPERATION_PROBES,
              probed: MAX_OPERATION_PROBES,
              truncated: false,
            },
            error: null,
          },
          bindings: {
            ok: true,
            value: { by_path: {}, failed: 0, first_error: null, total_worktrees: many.length, looked_up: many.length, truncated: false },
            error: null,
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.worktrees.ok).toBe(true);
  });

  it("says so when it could not probe every worktree for a parked operation", async () => {
    const many = Array.from({ length: MAX_OPERATION_PROBES + 4 }, (_, i) => ({
      ...OK_WORKTREES[0],
      path: `/wt/${i}`,
      name: `${i}`,
      is_main: false,
    }));
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          worktrees: { ok: true, value: many, error: null },
          operations: {
            ok: true,
            value: {
              by_path: Object.fromEntries(many.slice(0, MAX_OPERATION_PROBES).map((w) => [w.path, null])),
              failed: 0,
              first_error: null,
              total_candidates: many.length,
              probed: MAX_OPERATION_PROBES,
              truncated: true,
            },
            error: null,
          },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.worktrees.detail).toContain(`${MAX_OPERATION_PROBES}`);
    expect(p.sources.worktrees.detail).toContain("parked operations");
    expect(p.degraded).toBe(true);
  });

  it("reads all local facets in one cmd_work_snapshot call alongside cmd_github_context", async () => {
    const invoke = fakeInvoke(baseAnswers());
    await loadWork("/repo", { invoke: invoke as never });

    const commands = invoke.mock.calls.map((c) => c[0]);
    expect(commands).toEqual(["cmd_work_snapshot", "cmd_github_context"]);
    expect(invoke.mock.calls[0][1]).toEqual({ repoPath: "/repo", ledgerLimit: 500 });
  });
});


describe("Overview source honesty", () => {
  it("surfaces partial GitHub warnings and both relevant truncation flags", async () => {
    const invoke = fakeInvoke(baseAnswers({ cmd_github_context: {
      ...OK_GITHUB, warnings: ["PR response could not be parsed"], prs_truncated: true, runs_truncated: true,
    } }));
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("PR response could not be parsed");
    expect(p.sources.github.detail).toMatch(/pull request.*truncated/i);
    expect(p.sources.github.detail).toMatch(/run.*truncated/i);
  });

  it("keeps tasks, github, and grants errors when available is false", async () => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          tasks: { ok: true, value: { ...OK_TASKS, available: false, error: "permission denied" }, error: null },
          grants: { ok: true, value: { ...OK_GRANTS, available: false, error: "permission denied" }, error: null },
        }),
        cmd_github_context: { ...OK_GITHUB, available: false, error: "permission denied" },
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.tasks.ok).toBe(false);
    expect(p.sources.tasks.detail).toContain("permission denied");
    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("permission denied");
    expect(p.sources.grants.ok).toBe(false);
    expect(p.sources.grants.detail).toContain("permission denied");
  });

  it.each([null, {}, "invalid"])("isolates a malformed worktree response: %j", async value => {
    const invoke = fakeInvoke(
      baseAnswers({
        cmd_work_snapshot: makeSnapshot({
          worktrees: { ok: true, value, error: null },
        }),
      }),
    );
    const p = await loadWork("/repo", { invoke: invoke as never });
    expect(p.sources.worktrees.ok).toBe(false);
    expect(p.sources.tasks.ok).toBe(true);
  });

  it("isolates a synchronous IPC failure", async () => {
    const call = () => { throw new Error("bridge unavailable"); };
    const p = await loadWork("/repo", { invoke: call });
    expect(Object.values(p.sources).every(source => !source.ok)).toBe(true);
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
    expect(result.sources.tasks.ok).toBe(true); // local snapshot completed before GitHub timed out
    expect(result.sources.ledger.ok).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  } finally { vi.useRealTimers(); }
});

it("starts no IPC for a cancelled load", async () => {
  const controller = new AbortController(); controller.abort();
  const invoke = fakeInvoke(baseAnswers());
  const result = await loadWork("/repo", { invoke: invoke as never, signal: controller.signal });
  expect(invoke).not.toHaveBeenCalled();
  expect(result.degraded).toBe(true);
});

it("loads 50 worktrees via one cmd_work_snapshot IPC and renders local rows before cmd_github_context resolves", async () => {
  const worktrees = Array.from({ length: 50 }, (_, i) => ({
    ...OK_WORKTREES[0],
    path: i === 0 ? "/repo" : `/repo-wt-${i}`,
    name: i === 0 ? "repo" : `wt-${i}`,
    branch: i === 0 ? "main" : `feat/wt-${i}`,
    is_main: i === 0,
  }));
  let resolveGitHub!: (value: typeof OK_GITHUB) => void;
  const githubPromise = new Promise<typeof OK_GITHUB>((resolve) => {
    resolveGitHub = resolve;
  });

  const snapshot = {
    tasks: { ok: true, value: OK_TASKS, error: null },
    worktrees: { ok: true, value: worktrees, error: null },
    operations: {
      ok: true,
      value: {
        by_path: Object.fromEntries(worktrees.map((w) => [w.path, null])),
        failed: 0,
        first_error: null,
        total_candidates: 50,
        probed: 50,
        truncated: false,
      },
      error: null,
    },
    bindings: {
      ok: true,
      value: {
        by_path: { "/repo": "TASK-1" },
        failed: 0,
        first_error: null,
        total_worktrees: 50,
        looked_up: 50,
        truncated: false,
      },
      error: null,
    },
    scopes: {
      ok: true,
      value: {
        items: [{ id: "TASK-1", title: "Close the gate bypass", status: "in_progress", planned_files: [], agent_appended_files: [], forbidden_changes: [], allowed_commands: [] }],
        total_task_ids: 1,
        requested: 1,
        truncated: false,
      },
      error: null,
    },
    ledger: { ok: true, value: [], error: null },
    grants: { ok: true, value: OK_GRANTS, error: null },
    collisions: {
      ok: true,
      value: { ...OK_COLLISIONS, scanned_worktrees: 50 },
      error: null,
    },
    truncation: {
      operations_truncated: false,
      operations_probed: 50,
      operations_total: 50,
      bindings_truncated: false,
      bindings_looked_up: 50,
      bindings_total: 50,
      titles_truncated: false,
      titles_loaded: 1,
      titles_total: 1,
      ledger_limit: 500,
    },
  };

  const invoke = fakeInvoke({
    cmd_work_snapshot: snapshot,
    cmd_github_context: () => githubPromise,
  });

  const localSnapshots: Awaited<ReturnType<typeof loadWork>>[] = [];
  const collisionEvents: Array<{ risk: unknown; error: string | null }> = [];
  const loading = loadWork("/repo", {
    invoke: invoke as never,
    onLocal: (local) => {
      localSnapshots.push(local);
    },
    onCollisions: (risk, error) => {
      collisionEvents.push({ risk, error });
    },
  });

  // Wait for microtasks so cmd_work_snapshot settles while cmd_github_context is still pending.
  for (let i = 0; i < 10; i++) await Promise.resolve();

  expect(localSnapshots).toHaveLength(1);
  expect(localSnapshots[0].rows.find((r) => r.taskId === "TASK-1")?.title).toBe("Close the gate bypass");
  expect(localSnapshots[0].sources.worktrees.ok).toBe(true);
  expect(localSnapshots[0].sources.worktrees.detail).toBe("");
  expect(collisionEvents).toHaveLength(1);
  expect(collisionEvents[0].error).toBeNull();
  expect((collisionEvents[0].risk as { scanned_worktrees: number }).scanned_worktrees).toBe(50);
  expect(MAX_OPERATION_PROBES).toBeGreaterThanOrEqual(50);

  const snapshotCalls = invoke.mock.calls.filter(([cmd]) => cmd === "cmd_work_snapshot");
  const legacyLocalCalls = invoke.mock.calls.filter(([cmd]) =>
    ["cmd_task_view", "cmd_list_worktrees", "cmd_ledger_tail", "cmd_grants_view", "cmd_repo_operation", "cmd_worktree_task", "cmd_task_scopes", "cmd_collision_risk"].includes(cmd),
  );
  expect(snapshotCalls).toHaveLength(1);
  expect(legacyLocalCalls).toHaveLength(0);

  // Now resolve GitHub asynchronously and verify the final merged projection.
  resolveGitHub({
    ...OK_GITHUB,
    pull_requests: [
      {
        number: 42,
        title: "Add composite snapshot",
        head_ref: "main",
        base_ref: "main",
        url: "https://github.com/o/r/pull/42",
        is_draft: false,
        ci_status: "passing",
        review_decision: "approved",
        author: "dev",
        updated_at: "2026-09-01T12:00:00Z",
      },
    ] as unknown as typeof OK_GITHUB.pull_requests,
  });
  const finalProjection = await loading;
  expect(finalProjection.sources.github.ok).toBe(true);
  expect(finalProjection.rows.find((r) => r.taskId === "TASK-1")?.pullRequests).toHaveLength(1);
});

it("isolates a failed or malformed embedded collisions facet without degrading worktree rows", async () => {
  const onCollisions = vi.fn();
  const invoke = fakeInvoke({
    cmd_work_snapshot: makeSnapshot({
      collisions: {
        ok: false,
        value: { ...OK_COLLISIONS, scanned_worktrees: NaN },
        error: "deadline exceeded",
      },
    }),
    cmd_github_context: OK_GITHUB,
  });

  const projection = await loadWork("/repo", {
    invoke: invoke as never,
    onCollisions,
  });

  expect(projection.sources.worktrees.ok).toBe(true);
  expect(projection.rows.length).toBeGreaterThan(0);
  expect(onCollisions).toHaveBeenCalledWith(null, expect.stringContaining("invalid response"));
});

it("passes on why an overlap scan failed even when it carries partial results", async () => {
  // Without the reason the view shows the zero it was handed, which reads as "no overlaps".
  const scan = { ...OK_COLLISIONS, ok: false, error: "", scanned_worktrees: 0, overlapping_files: 0 };
  for (const [facet, reason] of [
    [{ ok: false, value: scan, error: "collision scan exceeded deadline" }, "collision scan exceeded deadline"],
    [{ ok: true, value: { ...scan, error: "one worktree unreadable" }, error: null }, "one worktree unreadable"],
    [{ ok: true, value: scan, error: null }, "collision check failed"],
  ] as const) {
    const onCollisions = vi.fn();
    const invoke = fakeInvoke({
      cmd_work_snapshot: makeSnapshot({ collisions: facet as never }),
      cmd_github_context: OK_GITHUB,
    });
    await loadWork("/repo", { invoke: invoke as never, onCollisions });
    expect(onCollisions).toHaveBeenCalledWith(expect.objectContaining({ scanned_worktrees: 0 }), reason);
  }
});
