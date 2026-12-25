// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { withDeadline } from "../async/deadline";
import { WORK_DEADLINE_MESSAGE, workTimeout } from "./request";
import { validateWorkResponse, validateWorktreeList } from "./contracts";
import { invoke } from "../ipc/invoke";
import { readGitHubContext } from "../ipc/githubContext";
import { formatError } from "../ui/formatError";
import type { GitHubContext } from "../github/types";
import { noteGitHubGlance } from "../github/githubGlance";
import { notePullRequests } from "../github/pullRequestReads";
import type { GrantView } from "../grants/types";
import type { CollisionRisk } from "../insights/types";
import type { LedgerEvent } from "../ledger/types";
import type { TaskScope, TaskView } from "../tasks/types";
import type { WorktreeInfo } from "../branches/types";
import type { RepoOperation } from "../repos/operation";
import { projectWork, type WorkInputs, type WorkProjection, type WorkSources } from "./projection";

/**
 * Gathering the local and remote sources the Work view joins.
 *
 * All local facets arrive together from one composite `cmd_work_snapshot` IPC,
 * while `cmd_github_context` runs asynchronously so network latency never
 * delays local row paint. Each facet carries its own `ok` / `error` state:
 * one source being down must degrade the screen, not blank it.
 */

/** Ledger rows read for the verdict tally. */
export const LEDGER_WINDOW = 500;

/** Default worktrees whose task binding is resolved inside `cmd_work_snapshot` (matches `FleetLimits::max_snapshot_worktrees`). */
export const MAX_BINDING_LOOKUPS = 128;

/** Default task scopes fetched for their titles inside `cmd_work_snapshot` (matches `FleetLimits::max_snapshot_worktrees`). */
export const MAX_TITLE_LOOKUPS = 128;

/** Default non-bare worktrees probed for parked git operations inside `cmd_work_snapshot` (matches `FleetLimits::max_snapshot_worktrees`). */
export const MAX_OPERATION_PROBES = 128;

export interface FacetResult<T> {
  ok: boolean;
  value: T | null;
  error: string | null;
}

export interface OperationsFacet {
  by_path: Record<string, RepoOperation | null>;
  failed: number;
  first_error: string | null;
  total_candidates: number;
  probed: number;
  truncated: boolean;
}

export interface BindingsFacet {
  by_path: Record<string, string>;
  failed: number;
  first_error: string | null;
  total_worktrees: number;
  looked_up: number;
  truncated: boolean;
}

export interface ScopesFacet {
  items: TaskScope[];
  total_task_ids: number;
  requested: number;
  truncated: boolean;
}

export interface WorkSnapshotTruncation {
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
}

export interface WorkSnapshot {
  tasks: FacetResult<TaskView>;
  worktrees: FacetResult<WorktreeInfo[]>;
  operations: FacetResult<OperationsFacet>;
  bindings: FacetResult<BindingsFacet>;
  scopes: FacetResult<ScopesFacet>;
  ledger: FacetResult<LedgerEvent[]>;
  grants: FacetResult<GrantView>;
  collisions: FacetResult<CollisionRisk>;
  truncation: WorkSnapshotTruncation;
}

export interface WorkLoadDeps {
  invoke?: typeof invoke;
  signal?: AbortSignal;
  timeoutMs?: number;
  /** Read GitHub again even if a fresh shared read exists: a refresh the person asked for. */
  forceGitHub?: boolean;
  /**
   * Invoked as soon as `cmd_work_snapshot` resolves (before `cmd_github_context`
   * finishes) so callers can paint local rows immediately while GitHub pull
   * requests and workflow runs overlay asynchronously.
   */
  onLocal?: (projection: WorkProjection) => void;
  /**
   * Invoked as soon as `cmd_work_snapshot` resolves with the embedded
   * `collisions` facet (isolated so collision failures never blank worktree rows).
   */
  onCollisions?: (risk: CollisionRisk | null, error: string | null) => void;
}

const ABSENT = { ok: true, present: false, detail: "" } as const;
const READ = { ok: true, present: true, detail: "" } as const;

function failed(e: unknown): WorkSources[keyof WorkSources] {
  return { ok: false, present: true, detail: formatError(e) };
}

/**
 * Records a second failure on a source that may already be degraded.
 *
 * Overwriting the first reason with the second would hide the one the
 * reader has not yet been told about; concatenating keeps both.
 */
function noteFailure(
  source: WorkSources[keyof WorkSources],
  detail: string,
): WorkSources[keyof WorkSources] {
  if (!source.ok && source.detail) {
    return { ok: false, present: true, detail: `${source.detail}; ${detail}` };
  }
  return { ok: false, present: true, detail };
}

function asFacetRecord(snapshot: Record<string, unknown>, key: string): FacetResult<unknown> {
  const entry = snapshot[key];
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
    throw new Error(`cmd_work_snapshot: invalid response (missing ${key} facet)`);
  }
  const f = entry as Record<string, unknown>;
  if (typeof f.ok !== "boolean") {
    throw new Error(`cmd_work_snapshot: invalid response (${key}.ok must be boolean)`);
  }
  return {
    ok: f.ok,
    value: f.value ?? null,
    error: typeof f.error === "string" ? f.error : null,
  };
}

function applySnapshot(
  snapshot: WorkSnapshot,
  input: WorkInputs,
  sources: WorkSources,
): { risk: CollisionRisk | null; error: string | null } {
  const raw = snapshot as unknown as Record<string, unknown>;

  // 1. Tasks
  try {
    const tasks = asFacetRecord(raw, "tasks") as FacetResult<TaskView>;
    if (tasks.value != null) validateWorkResponse("cmd_task_view", tasks.value);
    if (!tasks.ok) {
      sources.tasks = failed(tasks.error ?? "task view failed");
    } else if (!tasks.value) {
      sources.tasks = failed("task view missing");
    } else if (tasks.value.error) {
      sources.tasks = failed(tasks.value.error);
    } else if (!tasks.value.available) {
      sources.tasks = { ...ABSENT };
    } else {
      sources.tasks = { ...READ };
      input.leases = tasks.value.leases;
    }
  } catch (e) {
    sources.tasks = failed(e);
  }

  // 2. Worktrees, parked operations, and bindings
  try {
    const worktrees = asFacetRecord(raw, "worktrees") as FacetResult<WorktreeInfo[]>;
    if (!worktrees.ok) {
      sources.worktrees = failed(worktrees.error ?? "worktree listing failed");
    } else {
      validateWorktreeList(worktrees.value);
      const distinct = [...new Map((worktrees.value ?? []).map((w) => [w.path, w])).values()];
      sources.worktrees = { ...READ };
      input.worktrees = distinct;

      // Parked operations facet
      const opsFacet = asFacetRecord(raw, "operations") as FacetResult<OperationsFacet>;
      if (opsFacet.value != null) {
        const ops = opsFacet.value;
        if (ops.truncated) {
          sources.worktrees = noteFailure(
            sources.worktrees,
            `only the first ${ops.probed} of ${ops.total_candidates} worktrees were probed for parked operations`,
          );
        }
        const operations: Record<string, RepoOperation | null> = Object.create(null);
        for (const [wtPath, op] of Object.entries(ops.by_path ?? {})) {
          validateWorkResponse("cmd_repo_operation", op);
          operations[wtPath] = op;
        }
        if (ops.failed > 0) {
          const why = ops.first_error ? ` (${ops.first_error})` : "";
          sources.worktrees = noteFailure(
            sources.worktrees,
            `couldn't read parked operations for ${ops.failed} worktree${ops.failed === 1 ? "" : "s"}${why}`,
          );
        } else if (!opsFacet.ok && opsFacet.error) {
          sources.worktrees = noteFailure(sources.worktrees, opsFacet.error);
        }
        input.operations = operations;
      } else if (!opsFacet.ok) {
        sources.worktrees = noteFailure(sources.worktrees, opsFacet.error ?? "parked operations failed");
      }

      // Bindings facet
      if (distinct.length > 0) {
        const bindFacet = asFacetRecord(raw, "bindings") as FacetResult<BindingsFacet>;
        if (bindFacet.value != null) {
          const binds = bindFacet.value;
          const bindings: Record<string, string> = Object.create(null);
          for (const [wtPath, taskId] of Object.entries(binds.by_path ?? {})) {
            if (typeof taskId === "string" && taskId) bindings[wtPath] = taskId;
          }
          input.bindings = bindings;
          if (binds.failed > 0) {
            const why = binds.first_error ? ` (${binds.first_error})` : "";
            sources.worktrees = noteFailure(
              sources.worktrees,
              `couldn't read task binding for ${binds.failed} worktree${binds.failed === 1 ? "" : "s"}${why}`,
            );
          } else if (!bindFacet.ok && bindFacet.error) {
            sources.worktrees = noteFailure(sources.worktrees, bindFacet.error);
          }
          if (binds.truncated) {
            sources.worktrees = noteFailure(
              sources.worktrees,
              `only the first ${binds.looked_up} of ${binds.total_worktrees} worktrees had their task binding resolved`,
            );
          }
        } else if (!bindFacet.ok) {
          sources.worktrees = noteFailure(sources.worktrees, bindFacet.error ?? "task bindings failed");
        }
      }
    }
  } catch (e) {
    sources.worktrees = failed(e);
  }

  // 3. Ledger
  try {
    const ledger = asFacetRecord(raw, "ledger") as FacetResult<LedgerEvent[]>;
    if (!ledger.ok) {
      sources.ledger = failed(ledger.error ?? "ledger tail failed");
    } else {
      validateWorkResponse("cmd_ledger_tail", ledger.value);
      sources.ledger = { ...READ };
      input.events = ledger.value;
    }
  } catch (e) {
    sources.ledger = failed(e);
  }

  // 4. Grants
  try {
    const grants = asFacetRecord(raw, "grants") as FacetResult<GrantView>;
    if (grants.value != null) validateWorkResponse("cmd_grants_view", grants.value);
    if (!grants.ok) {
      sources.grants = failed(grants.error ?? "grants view failed");
    } else if (!grants.value) {
      sources.grants = failed("grants view missing");
    } else if (grants.value.error) {
      sources.grants = failed(grants.value.error);
    } else if (!grants.value.available) {
      sources.grants = { ...ABSENT };
    } else {
      sources.grants = { ...READ };
      input.grants = grants.value.grants;
    }
  } catch (e) {
    sources.grants = failed(e);
  }

  // 5. Task scopes / titles
  try {
    const scopesFacet = asFacetRecord(raw, "scopes") as FacetResult<ScopesFacet>;
    const sc = scopesFacet.value;
    if (sc != null) {
      if (sc.truncated) {
        sources.tasks = noteFailure(
          sources.tasks,
          `titles loaded for ${sc.requested} of ${sc.total_task_ids} tasks; other rows use task IDs`,
        );
      }
      if (!scopesFacet.ok) {
        const reason = scopesFacet.error ?? "task scopes failed";
        sources.tasks = noteFailure(sources.tasks, `task titles couldn't be read (${reason}); using task IDs`);
      } else {
        validateWorkResponse("cmd_task_scopes", sc.items);
        const titles: Record<string, string> = Object.create(null);
        for (const scope of sc.items) {
          if (scope.title) titles[scope.id] = scope.title;
        }
        input.titles = titles;
      }
    } else if (!scopesFacet.ok) {
      const reason = scopesFacet.error ?? "task scopes failed";
      sources.tasks = noteFailure(sources.tasks, `task titles couldn't be read (${reason}); using task IDs`);
    }
  } catch (e) {
    sources.tasks = noteFailure(sources.tasks, `task titles couldn't be read (${formatError(e)}); using task IDs`);
  }

  // 6. Embedded collisions facet (isolated: never degrades worktree rows)
  return extractCollisionsFacet(raw);
}

function extractCollisionsFacet(
  raw: Record<string, unknown>,
): { risk: CollisionRisk | null; error: string | null } {
  try {
    const colFacet = asFacetRecord(raw, "collisions") as FacetResult<CollisionRisk>;
    if (colFacet.value != null) {
      validateWorkResponse("cmd_collision_risk", colFacet.value);
      const risk = colFacet.value;
      const error =
        colFacet.ok && risk.ok
          ? null
          : colFacet.error || risk.error || "collision check failed";
      return { risk, error };
    }
    return {
      risk: null,
      error: colFacet.error || "collision check failed",
    };
  } catch (e) {
    return {
      risk: null,
      error: formatError(e),
    };
  }
}

function applyGitHub(
  repoPath: string,
  github: { ok: true; v: GitHubContext } | { ok: false; e: unknown },
  input: WorkInputs,
  sources: WorkSources,
): void {
  if (!github.ok) {
    sources.github = failed(github.e);
  } else if (github.v.error) {
    sources.github = failed(github.v.error);
  } else if (!github.v.available) {
    sources.github = { ...ABSENT };
  } else {
    // A section that failed inside an otherwise usable context degrades this
    // source too: the runs list being empty because `gh` choked is not the
    // same fact as there being no runs.
    const details = [
      github.v.prs_error,
      github.v.runs_error,
      ...(github.v.warnings ?? []),
      github.v.prs_truncated ? "pull request list truncated" : "",
      github.v.runs_truncated ? "workflow run list truncated" : "",
    ].filter(Boolean);
    sources.github = details.length ? failed(details.join("; ")) : { ...READ };
    input.pullRequests = github.v.pull_requests;
    // Row 2's glance shows the branch's pull request from this read.
    notePullRequests(repoPath, github.v);
    input.runs = github.v.workflow_runs;
  }
}

/**
 * Loads and joins everything the Work view shows for one repository.
 *
 * Fetches all local facets via one `cmd_work_snapshot` IPC while running
 * `cmd_github_context` asynchronously in parallel. If `deps.onLocal` is
 * supplied, it fires immediately once the local snapshot lands so the UI
 * paints local rows before GitHub responds.
 *
 * Never rejects: a failure anywhere becomes a degraded source in the result.
 */
export async function loadWork(
  repoPath: string,
  deps: WorkLoadDeps = {},
): Promise<WorkProjection> {
  // The real IPC shares one GitHub read with the other panels; an injected
  // `invoke` is a test's private seam and is called as given.
  const nativeCall = deps.invoke ?? invoke;
  const sharesGitHub = deps.invoke === undefined;
  const deadline = Date.now() + workTimeout(deps.timeoutMs);
  const invokeFn: typeof invoke = async <T>(
    command: string,
    args?: Parameters<typeof invoke>[1],
    options?: Parameters<typeof invoke>[2],
  ): Promise<T> => {
    if (deps.signal?.aborted) throw new Error("Dashboard refresh superseded");
    const read =
      sharesGitHub && command === "cmd_github_context"
        ? () => readGitHubContext<T>(repoPath, { force: deps.forceGitHub === true })
        : () => nativeCall<T>(command, args, options);
    const result = await withDeadline(read, deadline - Date.now(), {
      signal: deps.signal,
      message: WORK_DEADLINE_MESSAGE,
    });
    if (command !== "cmd_work_snapshot") {
      validateWorkResponse(command, result);
    }
    return result;
  };

  const sources: WorkSources = {
    tasks: { ...ABSENT },
    worktrees: { ...ABSENT },
    github: { ...ABSENT },
    ledger: { ...ABSENT },
    grants: { ...ABSENT },
  };

  const input: WorkInputs = {
    leases: null,
    titles: {},
    worktrees: null,
    bindings: {},
    pullRequests: null,
    runs: null,
    events: null,
    grants: null,
    operations: {},
    sources,
  };

  // Start the single local composite snapshot and the async GitHub read
  // together. Local rows never wait for GitHub.
  const snapshotPromise = invokeFn<WorkSnapshot>("cmd_work_snapshot", {
    repoPath,
    ledgerLimit: LEDGER_WINDOW,
  }).then(
    (v) => ({ ok: true as const, v }),
    (e) => ({ ok: false as const, e }),
  );
  const githubPromise = invokeFn<GitHubContext>("cmd_github_context", { repoPath }).then(
    (v) => ({ ok: true as const, v }),
    (e) => ({ ok: false as const, e }),
  );

  const snapshot = await snapshotPromise;
  let collisionsOutcome: { risk: CollisionRisk | null; error: string | null };
  if (!snapshot.ok) {
    sources.tasks = failed(snapshot.e);
    sources.worktrees = failed(snapshot.e);
    sources.ledger = failed(snapshot.e);
    sources.grants = failed(snapshot.e);
    collisionsOutcome = { risk: null, error: formatError(snapshot.e) };
  } else if (!snapshot.v || typeof snapshot.v !== "object" || Array.isArray(snapshot.v)) {
    const err = new Error("cmd_work_snapshot: invalid response (expected an object)");
    sources.tasks = failed(err);
    sources.worktrees = failed(err);
    sources.ledger = failed(err);
    sources.grants = failed(err);
    collisionsOutcome = { risk: null, error: formatError(err) };
  } else {
    collisionsOutcome = applySnapshot(snapshot.v, input, sources);
  }

  if (!deps.signal?.aborted) {
    deps.onCollisions?.(collisionsOutcome.risk, collisionsOutcome.error);
  }

  if (deps.onLocal && !deps.signal?.aborted) {
    deps.onLocal(
      projectWork({
        ...input,
        sources: {
          tasks: { ...sources.tasks },
          worktrees: { ...sources.worktrees },
          github: { ...sources.github },
          ledger: { ...sources.ledger },
          grants: { ...sources.grants },
        },
      }),
    );
  }

  const github = await githubPromise;
  // The Dashboard's cards read the pull requests and issues of this same answer.
  // A superseded load says nothing about GitHub, so it is not recorded.
  if (!deps.signal?.aborted) {
    noteGitHubGlance(
      repoPath,
      github.ok ? { ok: true, context: github.v } : { ok: false, error: formatError(github.e) },
    );
  }
  applyGitHub(repoPath, github, input, sources);

  return projectWork(input);
}
