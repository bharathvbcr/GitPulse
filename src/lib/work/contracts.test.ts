// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { validateWorkResponse } from "./contracts";

describe("validateWorkResponse", () => {
  it("accepts a valid cmd_list_worktrees payload", () => {
    const payload = [{ path: "/tmp/repo", name: "main", branch: "main", is_bare: false }];
    expect(() => validateWorkResponse("cmd_list_worktrees", payload)).not.toThrow();
  });

  it("accepts a valid cmd_task_scopes payload", () => {
    expect(() => validateWorkResponse("cmd_task_scopes", [{ id: "T1", title: "Task name" }])).not.toThrow();
  });

  it("accepts an empty task scopes list when the store holds none of the tasks", () => {
    expect(() => validateWorkResponse("cmd_task_scopes", [])).not.toThrow();
  });

  it("rejects a task scope that has no id to key it by", () => {
    expect(() => validateWorkResponse("cmd_task_scopes", [{ title: "Task name" }])).toThrow(
      "cmd_task_scopes: invalid response",
    );
  });

  it("accepts cmd_repo_operation with known kinds and numeric step counters", () => {
    expect(() =>
      validateWorkResponse("cmd_repo_operation", {
        kind: "Rebase",
        conflicted_total: 2,
        current_step: 1,
        total_steps: 3,
      }),
    ).not.toThrow();
  });

  it("accepts cmd_collision_risk payloads with itemized worktrees", () => {
    expect(() =>
      validateWorkResponse("cmd_collision_risk", {
        ok: true,
        truncated: false,
        error: "none",
        overlapping_files: 3,
        worktrees_involved: 2,
        scanned_worktrees: 2,
        unscanned_worktrees: 0,
        failed_worktrees: 0,
        shared_worktree_files: 0,
        shared_worktrees: [],
        sessions_ok: true,
        sessions_error: "",
        items: [{ path: "src/lib", worktrees: [{ path: "wt-a", agent_kind: "runner" }] }],
      }),
    ).not.toThrow();
  });

  const sharedRisk = () => ({
    ok: true, truncated: false, error: "", overlapping_files: 0, worktrees_involved: 0,
    scanned_worktrees: 1, unscanned_worktrees: 0, failed_worktrees: 0, items: [],
    shared_worktree_files: 1, sessions_ok: false, sessions_error: "codex: not observable",
    shared_worktrees: [{
      path: "/repo", branch: "main", scanned: true, truncated: false, files: ["a.ts"],
      sessions: [11, 12].map((pid) => ({ kind: "claude", pid, entrypoint: "cli", status: "busy", cwd: "/repo" })),
    }],
  });

  it("accepts cmd_collision_risk payloads naming a worktree two live sessions share", () => {
    expect(() => validateWorkResponse("cmd_collision_risk", sharedRisk())).not.toThrow();
  });

  it("rejects cmd_collision_risk payloads that cannot say whether sessions share a worktree", () => {
    for (const drop of ["shared_worktree_files", "shared_worktrees", "sessions_ok"] as const) {
      const risk: Record<string, unknown> = sharedRisk();
      delete risk[drop];
      expect(() => validateWorkResponse("cmd_collision_risk", risk), drop).toThrow(/invalid response/);
    }
    const unscanned = sharedRisk();
    (unscanned.shared_worktrees[0] as Record<string, unknown>).scanned = undefined;
    expect(() => validateWorkResponse("cmd_collision_risk", unscanned)).toThrow(/invalid response/);
  });

  it("accepts cmd_collision_risk payloads with an entity verdict on a row", () => {
    expect(() =>
      validateWorkResponse("cmd_collision_risk", {
        ok: true,
        truncated: false,
        error: "",
        overlapping_files: 1,
        worktrees_involved: 2,
        scanned_worktrees: 2,
        unscanned_worktrees: 0,
        failed_worktrees: 0,
        shared_worktree_files: 0,
        shared_worktrees: [],
        sessions_ok: true,
        sessions_error: "",
        items: [
          {
            path: "src/lib.rs",
            worktrees: [
              { path: "/a", agent_kind: "claude", branch: "main" },
              { path: "/b", agent_kind: "", branch: "feat" },
            ],
            entity: {
              path: "src/lib.rs",
              kind: "disjoint_symbols",
              reason: "file overlap, not a merge promise",
              shared_symbols: [],
            },
          },
        ],
      }),
    ).not.toThrow();
  });

  it("accepts a contended_line entity verdict carrying its contended_lines", () => {
    const risk = {
      ok: true, truncated: false, error: "", overlapping_files: 1, worktrees_involved: 2,
      scanned_worktrees: 2, unscanned_worktrees: 0, failed_worktrees: 0, shared_worktree_files: 0,
      shared_worktrees: [], sessions_ok: true, sessions_error: "",
      items: [{
        path: "src/lib.rs",
        worktrees: [{ path: "/a", agent_kind: "claude", branch: "main" }, { path: "/b", agent_kind: "", branch: "feat" }],
        entity: {
          path: "src/lib.rs", kind: "contended_line", reason: "edits touch at line 4",
          shared_symbols: [], contended_lines: [[4, 6]],
        },
      }],
    };
    expect(() => validateWorkResponse("cmd_collision_risk", risk)).not.toThrow();
    const bad = structuredClone(risk);
    (bad.items[0].entity as Record<string, unknown>).contended_lines = [[4]];
    expect(() => validateWorkResponse("cmd_collision_risk", bad)).toThrow(/contended_lines/);
  });

  it("accepts file claims on a collision payload and rejects a claim that names no path", () => {
    const risk = {
      ok: true, truncated: false, error: "", overlapping_files: 0, worktrees_involved: 0,
      scanned_worktrees: 1, unscanned_worktrees: 0, failed_worktrees: 0, shared_worktree_files: 0,
      shared_worktrees: [], sessions_ok: true, sessions_error: "", items: [],
      claims_error: "",
      file_claims: [{ source: "declared", run_id: "run-x", path: "a.rs", worktree: "/other", ts_ms: 1 }],
    };
    expect(() => validateWorkResponse("cmd_collision_risk", risk)).not.toThrow();
    const bad = structuredClone(risk);
    delete (bad.file_claims[0] as { path?: string }).path;
    expect(() => validateWorkResponse("cmd_collision_risk", bad)).toThrow(/invalid response/);
    expect(() => validateWorkResponse("cmd_collision_risk", { ...risk, claims_total: 900, claims_truncated: true })).not.toThrow();
    expect(() => validateWorkResponse("cmd_collision_risk", { ...risk, claims_total: "many" })).toThrow(/invalid response/);
    expect(() => validateWorkResponse("cmd_collision_risk", { ...risk, claims_truncated: "yes" })).toThrow(/invalid response/);
  });

  it("rejects malformed non-object payloads with command-scoped error", () => {
    expect(() => validateWorkResponse("cmd_task_scopes", "not-an-object")).toThrow(
      "cmd_task_scopes: invalid response",
    );
  });

  it("rejects cmd_repo_operation unknown operation kinds", () => {
    expect(() =>
      validateWorkResponse("cmd_repo_operation", { kind: "Unknown", conflicted_total: 0 }),
    ).toThrow("cmd_repo_operation: invalid response");
  });

  it("rejects an oversized list by enforcing response ceilings", () => {
    const items = Array.from({ length: 10_001 }, (_, index) => ({
      task_id: `${index}`,
      owner: "owner",
      status: "queued",
    }));
    expect(() => validateWorkResponse("cmd_task_view", { available: true, leases: items })).toThrow(
      "response exceeds 10000 records",
    );
  });

  it("maps all violations to a single command-scoped exception", () => {
    expect(() =>
      validateWorkResponse("cmd_github_context", {
        available: true,
        pull_requests: [{ title: "x", head_ref: 1, url: "x", ci_status: "queued", review_decision: "approve", number: 1, is_draft: false }],
      }),
    ).toThrow("cmd_github_context: invalid response");
  });

  const validSnapshot = () => ({
    tasks: { ok: true, value: { available: true, error: "", leases: [] }, error: null },
    worktrees: { ok: true, value: [{ path: "/tmp/repo", name: "main", branch: "main", is_bare: false }], error: null },
    operations: {
      ok: true,
      value: { by_path: { "/tmp/repo": null }, failed: 0, first_error: null, total_candidates: 1, probed: 1, truncated: false },
      error: null,
    },
    bindings: {
      ok: true,
      value: { by_path: { "/tmp/repo": "TASK-1" }, failed: 0, first_error: null, total_worktrees: 1, looked_up: 1, truncated: false },
      error: null,
    },
    scopes: {
      ok: true,
      value: { items: [{ id: "TASK-1", title: "Snapshot" }], total_task_ids: 1, requested: 1, truncated: false },
      error: null,
    },
    ledger: { ok: true, value: [], error: null },
    grants: { ok: true, value: { available: true, error: "", grants: [] }, error: null },
    collisions: {
      ok: true,
      value: {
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
      },
      error: null,
    },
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
    },
  });

  it("accepts a valid cmd_work_snapshot payload", () => {
    expect(() => validateWorkResponse("cmd_work_snapshot", validSnapshot())).not.toThrow();
  });

  it("accepts a degraded cmd_work_snapshot payload where one facet failed", () => {
    const snap = validSnapshot();
    snap.tasks = { ok: false, value: null as never, error: "database is locked" as never };
    expect(() => validateWorkResponse("cmd_work_snapshot", snap)).not.toThrow();
  });

  it("rejects malformed cmd_work_snapshot payloads with command-scoped error", () => {
    expect(() => validateWorkResponse("cmd_work_snapshot", null)).toThrow("cmd_work_snapshot: invalid response");
    const badOp = validSnapshot();
    (badOp.operations.value.by_path as Record<string, unknown>)["/tmp/repo"] = { kind: "Unknown", conflicted_total: 0 };
    expect(() => validateWorkResponse("cmd_work_snapshot", badOp)).toThrow("cmd_work_snapshot: invalid response");
    const badTrunc = validSnapshot();
    (badTrunc.truncation as Record<string, unknown>).ledger_limit = -1;
    expect(() => validateWorkResponse("cmd_work_snapshot", badTrunc)).toThrow("cmd_work_snapshot: invalid response");
  });
});

describe("validateWorkResponse rows", () => {
  const ledger = [{ id: 1, task_id: null, worktree_path: "/w", verdict_json: null }];
  const github = (run: Record<string, unknown>) => ({
    available: true, error: null, runs_error: null, pull_requests: [],
    workflow_runs: [{ name: "ci", title: "t", head_branch: "main", status: "completed", conclusion: "", url: "", created_at: "", id: 4, ...run }],
  });
  const grants = (scope: unknown) => ({ available: true, error: null, grants: [{ scope }] });
  const risk = (entity: unknown) => ({
    ok: true, truncated: false, error: "", overlapping_files: 1, worktrees_involved: 2, scanned_worktrees: 2, unscanned_worktrees: 0,
    failed_worktrees: 0, shared_worktree_files: 0, sessions_ok: true, sessions_error: "", shared_worktrees: [],
    items: [{ path: "a.ts", worktrees: [], entity }],
  });
  const contended = (lines: unknown) => ({ path: "a.ts", kind: "contended_line", reason: "both edit", contended_lines: lines });

  it.each([
    ["cmd_ledger_tail", ledger, [{ ...ledger[0], id: "1" }]],
    ["cmd_github_context", github({}), github({ id: -1.5 })],
    ["cmd_grants_view", grants({ task_id: "T" }), grants({})],
    ["cmd_collision_risk", risk(contended([[1, 2]])), risk(contended([[1]]))],
  ])("%s accepts a well-formed row and refuses a damaged one", (command, good, bad) => {
    expect(() => validateWorkResponse(command, good)).not.toThrow();
    expect(() => validateWorkResponse(command, bad)).toThrow(/invalid response/);
  });
});
