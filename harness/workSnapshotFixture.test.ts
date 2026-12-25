// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { validateWorkResponse } from "../src/lib/work/contracts";
import { loadWork } from "../src/lib/work/load";
import { workSnapshotFixture, type WorkFacetFixtures } from "./workSnapshotFixture";

const worktree = (path: string, is_bare = false) => ({
  path, name: path.split("/").pop(), head: "abcdef0123456789", branch: is_bare ? null : "main", is_bare, is_detached: false, is_main: true,
  is_locked: false, is_prunable: false, dirty_files: 0, diff_stat: null, main_divergence: null, active_routes: [],
});
const collisions = {
  ok: true, error: "", overlapping_files: 0, worktrees_involved: 0, scanned_worktrees: 2, unscanned_worktrees: 0, failed_worktrees: 0,
  truncated: false, items: [], shared_worktree_files: 0, shared_worktrees: [], sessions_ok: true, sessions_error: "",
};
const fixtures = (over: Partial<WorkFacetFixtures> = {}): WorkFacetFixtures => ({
  cmd_task_view: () => ({ available: true, store_path: "", leases: [], error: "" }),
  cmd_list_worktrees: () => [worktree("/repo"), worktree("/repo-wt"), worktree("/bare", true)],
  cmd_ledger_tail: () => [],
  cmd_grants_view: () => ({ available: false, path: "", grants: [], error: "" }),
  cmd_collision_risk: () => collisions,
  cmd_worktree_task: (a) => (a.worktreePath === "/repo-wt" ? "T1" : null),
  cmd_task_scopes: (a) => (a.taskIds as string[]).map((id) => ({ id, title: `Title ${id}` })),
  ...over,
});
const args = { repoPath: "/repo", ledgerLimit: 500 };
const down = () => { throw new Error("store is down"); };

describe("workSnapshotFixture", () => {
  it("answers in the shape the app's own validator accepts, joining bindings to their titles", async () => {
    const snapshot = await workSnapshotFixture(fixtures(), args);
    expect(() => validateWorkResponse("cmd_work_snapshot", snapshot)).not.toThrow();
    expect(snapshot.bindings.value?.by_path).toEqual({ "/repo-wt": "T1" });
    expect(snapshot.scopes.value?.items.map((scope) => scope.title)).toEqual(["Title T1"]);
    expect(Object.keys(snapshot.operations.value?.by_path ?? {})).toEqual(["/repo", "/repo-wt"]);
  });

  it("fails only the facet whose fixture throws", async () => {
    const snapshot = await workSnapshotFixture(fixtures({ cmd_ledger_tail: down }), args);
    expect(snapshot.ledger).toEqual({ ok: false, value: null, error: "store is down" });
    expect([snapshot.tasks.ok, snapshot.worktrees.ok, snapshot.grants.ok, snapshot.collisions.ok]).toEqual([true, true, true, true]);
  });

  it("fails the worktree listing's dependants with it, as the backend does, and the app still loads", async () => {
    const snapshot = await workSnapshotFixture(fixtures({ cmd_list_worktrees: down }), args);
    for (const facet of [snapshot.worktrees, snapshot.operations, snapshot.bindings, snapshot.collisions]) {
      expect(facet).toEqual({ ok: false, value: null, error: "store is down" });
    }
    expect(() => validateWorkResponse("cmd_work_snapshot", snapshot)).not.toThrow();
    const invoke = async (command: string) =>
      command === "cmd_work_snapshot" ? snapshot : { available: false, error: null, pull_requests: [], workflow_runs: [], runs_error: null };
    const work = await loadWork("/repo", { invoke: invoke as never });
    expect(work.sources.worktrees).toMatchObject({ ok: false, detail: expect.stringContaining("store is down") });
    expect(work.sources.ledger.ok).toBe(true);
  });

  it("counts a failed operation probe rather than reporting the worktree idle", async () => {
    const snapshot = await workSnapshotFixture(
      fixtures({ cmd_repo_operation: (a) => (a.repoPath === "/repo" ? down() : null) }),
      args,
    );
    expect(snapshot.operations).toMatchObject({ ok: false, value: { failed: 1, first_error: "store is down", by_path: { "/repo-wt": null } } });
  });
});
