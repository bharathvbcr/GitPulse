// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { TaskScope } from "../src/lib/tasks/types";
import type { BindingsFacet, FacetResult, OperationsFacet, ScopesFacet, WorkSnapshot } from "../src/lib/work/load";

type Answer = (args: Record<string, unknown>) => unknown;

/** The per-facet commands a page already answers. The first five are required. */
export type WorkFacetFixtures = Record<
  "cmd_task_view" | "cmd_list_worktrees" | "cmd_ledger_tail" | "cmd_grants_view" | "cmd_collision_risk",
  Answer
> & Partial<Record<"cmd_repo_operation" | "cmd_worktree_task" | "cmd_task_scopes", Answer>>;

const message = (cause: unknown) => (cause instanceof Error ? cause.message : String(cause));
const ok = <T>(value: T): FacetResult<T> => ({ ok: true, value, error: null });
const failed = <T>(error: string, value: T | null = null): FacetResult<T> => ({ ok: false, value, error });

/**
 * `cmd_work_snapshot`, assembled from the page's own per-facet fixtures the way
 * `build_work_snapshot` (src-tauri/src/work_snapshot.rs) assembles it from the
 * same reads. A page keeps one description of its repository: a fixture that
 * throws fails only its facet, and one that is held holds the snapshot.
 */
export async function workSnapshotFixture(
  fixtures: WorkFacetFixtures,
  args: { repoPath: string; ledgerLimit: number },
): Promise<WorkSnapshot> {
  const { repoPath, ledgerLimit } = args;
  const read = async <T>(answer: Answer, input: Record<string, unknown>): Promise<FacetResult<T>> => {
    try {
      return ok((await answer(input)) as T);
    } catch (cause) {
      return failed(message(cause));
    }
  };
  const [tasks, worktrees, ledger, grants] = await Promise.all([
    read<NonNullable<WorkSnapshot["tasks"]["value"]>>(fixtures.cmd_task_view, { repoPath }),
    read<NonNullable<WorkSnapshot["worktrees"]["value"]>>(fixtures.cmd_list_worktrees, { repoPath }),
    read<NonNullable<WorkSnapshot["ledger"]["value"]>>(fixtures.cmd_ledger_tail, { repoPath, sinceMs: 0, limit: ledgerLimit }),
    read<NonNullable<WorkSnapshot["grants"]["value"]>>(fixtures.cmd_grants_view, { repoPath }),
  ]);

  const list = worktrees.value ?? [];
  let operations: FacetResult<OperationsFacet>;
  let bindings: FacetResult<BindingsFacet>;
  let collisions: WorkSnapshot["collisions"];
  if (!worktrees.ok) {
    // One failed listing is four failed facets, as in the backend.
    const why = worktrees.error ?? "";
    operations = failed(why);
    bindings = failed(why);
    collisions = failed(why);
  } else {
    const probes = list.filter((worktree) => !worktree.is_bare);
    const ops: OperationsFacet = { by_path: {}, failed: 0, first_error: null, total_candidates: probes.length, probed: probes.length, truncated: false };
    for (const { path } of probes) {
      const answer = fixtures.cmd_repo_operation ? await read<OperationsFacet["by_path"][string]>(fixtures.cmd_repo_operation, { repoPath: path }) : ok(null);
      if (answer.ok) ops.by_path[path] = answer.value;
      else {
        ops.failed++;
        ops.first_error ??= answer.error;
      }
    }
    const plural = ops.failed === 1 ? "" : "s";
    operations = ops.failed ? failed(`couldn't read parked operations for ${ops.failed} worktree${plural} (${ops.first_error})`, ops) : ok(ops);

    const binds: BindingsFacet = { by_path: {}, failed: 0, first_error: null, total_worktrees: list.length, looked_up: list.length, truncated: false };
    for (const { path } of list) {
      const task = await fixtures.cmd_worktree_task?.({ repoPath, worktreePath: path });
      if (typeof task === "string" && task) binds.by_path[path] = task;
    }
    bindings = ok(binds);

    collisions = await read(fixtures.cmd_collision_risk, { repoPath });
    if (collisions.value && !collisions.value.ok) collisions = failed(collisions.value.error || "collision check failed", collisions.value);
  }

  const taskIds = [...new Set([
    ...(tasks.value?.available && !tasks.value.error ? tasks.value.leases.map((lease) => lease.task_id) : []),
    ...list.flatMap(({ path }) => bindings.value?.by_path[path] ?? []),
  ])];
  const items = taskIds.length && fixtures.cmd_task_scopes
    ? await read<TaskScope[]>(fixtures.cmd_task_scopes, { repoPath, taskIds })
    : ok<TaskScope[]>([]);
  const scopesValue: ScopesFacet = { items: items.value ?? [], total_task_ids: taskIds.length, requested: taskIds.length, truncated: false };
  const scopes = items.ok ? ok(scopesValue) : failed(items.error ?? "", scopesValue);

  return {
    tasks, worktrees, operations, bindings, scopes, ledger, grants, collisions,
    truncation: {
      operations_truncated: false,
      operations_probed: operations.value?.probed ?? 0,
      operations_total: operations.value?.total_candidates ?? 0,
      bindings_truncated: false,
      bindings_looked_up: bindings.value?.looked_up ?? 0,
      bindings_total: bindings.value?.total_worktrees ?? 0,
      titles_truncated: false,
      titles_loaded: scopesValue.items.length,
      titles_total: taskIds.length,
      ledger_limit: ledgerLimit,
    },
  };
}
