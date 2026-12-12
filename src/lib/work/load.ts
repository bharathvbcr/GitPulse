import { withDeadline } from "../async/deadline";
import { WORK_DEADLINE_MESSAGE, workTimeout } from "./request";
import { validateWorkResponse } from "./contracts";
import { invoke } from "../ipc/invoke";
import { readGitHubContext } from "../ipc/githubContext";
import { formatError } from "../ui/formatError";
import { mapItems, DEFAULT_FAN_OUT } from "../async/pool";
import type { GitHubContext } from "../github/types";
import { notePullRequests } from "../github/pullRequestReads";
import type { GrantView } from "../grants/types";
import type { LedgerEvent } from "../ledger/types";
import { loadWorktreeTasks } from "../tasks/bindings";
import { loadTaskScopes } from "../tasks/scopes";
import type { TaskView } from "../tasks/types";
import type { WorktreeInfo } from "../branches/types";
import type { RepoOperation } from "../repos/operation";
import { projectWork, type WorkInputs, type WorkProjection, type WorkSources } from "./projection";

/**
 * Gathering the five sources the Work view joins.
 *
 * Each is fetched independently and each failure is recorded rather than
 * thrown: one source being down must degrade the screen, not blank it. What
 * the projection then renders is "here is what we could see, and here is what
 * we could not" — which is the only honest thing a joined view can say.
 */

/** Ledger rows read for the verdict tally. */
export const LEDGER_WINDOW = 500;

/** Worktrees whose task binding is resolved. Each costs one IPC round trip. */
export const MAX_BINDING_LOOKUPS = 64;

/** Task scopes fetched for their titles. */
export const MAX_TITLE_LOOKUPS = 32;

/**
 * Worktrees probed for a parked merge/rebase/cherry-pick. One IPC round trip
 * each, and the probe is a single `git rev-parse` on an idle worktree — but a
 * repository with hundreds of worktrees must not turn opening this screen into
 * hundreds of subprocesses, so the sweep is bounded like every other here.
 */
export const MAX_OPERATION_PROBES = 32;

export interface WorkLoadDeps {
  invoke?: typeof invoke;
  signal?: AbortSignal;
  timeoutMs?: number;
  /** Read GitHub again even if a fresh shared read exists: a refresh the person asked for. */
  forceGitHub?: boolean;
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

/**
 * Loads and joins everything the Work view shows for one repository.
 *
 * Never rejects: a failure anywhere becomes a degraded source in the result.
 * The caller renders a projection either way, because a screen that vanishes
 * on one bad source tells the reader less than one that says which source.
 */
export async function loadWork(repoPath: string, deps: WorkLoadDeps = {}): Promise<WorkProjection> {
  // The real IPC shares one GitHub read with the other panels; an injected
  // `invoke` is a test's private seam and is called as given.
  const nativeCall = deps.invoke ?? invoke;
  const sharesGitHub = deps.invoke === undefined;
  const deadline = Date.now() + workTimeout(deps.timeoutMs);
  const call: typeof invoke = async <T>(
    command: string,
    args?: Parameters<typeof invoke>[1],
    options?: Parameters<typeof invoke>[2],
  ): Promise<T> => {
    if (deps.signal?.aborted) throw new Error("Overview refresh superseded");
    const read =
      sharesGitHub && command === "cmd_github_context"
        ? () => readGitHubContext<T>(repoPath, { force: deps.forceGitHub === true })
        : () => nativeCall<T>(command, args, options);
    const result = await withDeadline(read, deadline - Date.now(), {
      signal: deps.signal,
      message: WORK_DEADLINE_MESSAGE,
    });
    validateWorkResponse(command, result);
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

  // Fetched together: they do not depend on each other, and the view is not
  // worth five sequential round trips.
  const [tasks, worktrees, github, ledger, grants] = await Promise.all([
    call<TaskView>("cmd_task_view", { repoPath }).then(
      (v) => ({ ok: true as const, v }),
      (e) => ({ ok: false as const, e }),
    ),
    // Dirty counts are all this view reads; the full scan is the panel's.
    call<WorktreeInfo[]>("cmd_list_worktrees", { repoPath, depth: "dirty" }).then(
      (v) => ({ ok: true as const, v }),
      (e) => ({ ok: false as const, e }),
    ),
    call<GitHubContext>("cmd_github_context", { repoPath }).then(
      (v) => ({ ok: true as const, v }),
      (e) => ({ ok: false as const, e }),
    ),
    call<LedgerEvent[]>("cmd_ledger_tail", { repoPath, cursor: 0, limit: LEDGER_WINDOW }).then(
      (v) => ({ ok: true as const, v }),
      (e) => ({ ok: false as const, e }),
    ),
    call<GrantView>("cmd_grants_view", { repoPath }).then(
      (v) => ({ ok: true as const, v }),
      (e) => ({ ok: false as const, e }),
    ),
  ]);

  if (!tasks.ok) {
    sources.tasks = failed(tasks.e);
  } else if (tasks.v.error) {
    sources.tasks = failed(tasks.v.error);
  } else if (!tasks.v.available) {
    sources.tasks = { ...ABSENT };
  } else {
    sources.tasks = { ...READ };
    input.leases = tasks.v.leases;
  }

  if (!worktrees.ok) {
    sources.worktrees = failed(worktrees.e);
  } else {
    sources.worktrees = { ...READ };
    input.worktrees = worktrees.v;

    // Parked operations, per worktree. `cmd_repo_operation` answers for the
    // worktree it is given — MERGE_HEAD and friends live in the linked
    // worktree's own git dir — so this is the only way to learn that the
    // worktree in the NEXT window is stuck mid-rebase.
    //
    // Filter before slicing: a bare entry at the front used to consume a
    // probe slot, so a later non-bare worktree past the cap was never asked
    // and never reported as unasked. A probe that throws is a degraded
    // source, not an idle worktree — showing nothing because the check
    // itself broke is the failure mode that strands a user mid-rebase with
    // a UI insisting everything is fine.
    const distinct = [...new Map(worktrees.v.map((w) => [w.path, w])).values()];
    input.worktrees = distinct;
    const candidates = distinct.filter((w) => !w.is_bare);
    const probes = candidates.slice(0, MAX_OPERATION_PROBES);
    if (candidates.length > probes.length) {
      sources.worktrees = noteFailure(
        sources.worktrees,
        `only the first ${MAX_OPERATION_PROBES} of ${candidates.length} worktrees were probed for parked operations`,
      );
    }
    // Bounded rather than all at once: every probe spawns git, and 32 of them
    // in the same instant is a share of the descriptor budget this view has no
    // claim to — see `async/pool`.
    const parked = await mapItems(probes, DEFAULT_FAN_OUT, (w) =>
      call<RepoOperation | null>("cmd_repo_operation", { repoPath: w.path }).then(
        (v) => ({ path: w.path, operation: v, ok: true as const }),
        (e) => ({ path: w.path, operation: null, ok: false as const, detail: formatError(e) }),
      ),
    );
    const operations: Record<string, RepoOperation | null> = Object.create(null);
    let probeFailures = 0;
    let probeFailureDetail = "";
    for (const result of parked) {
      if (!result.ok) {
        probeFailures += 1;
        if (!probeFailureDetail) probeFailureDetail = result.detail;
        continue;
      }
      operations[result.path] = result.operation;
    }
    if (probeFailures > 0) {
      const why = probeFailureDetail ? ` (${probeFailureDetail})` : "";
      sources.worktrees = noteFailure(
        sources.worktrees,
        `couldn't read parked operations for ${probeFailures} worktree${probeFailures === 1 ? "" : "s"}${why}`,
      );
    }
    input.operations = operations;
  }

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

  if (!ledger.ok) {
    sources.ledger = failed(ledger.e);
  } else {
    sources.ledger = { ...READ };
    input.events = ledger.v;
  }

  if (!grants.ok) {
    sources.grants = failed(grants.e);
  } else if (grants.v.error) {
    sources.grants = failed(grants.v.error);
  } else if (!grants.v.available) {
    sources.grants = { ...ABSENT };
  } else {
    sources.grants = { ...READ };
    input.grants = grants.v.grants;
  }

  // Worktree → task bindings. One call each, so it is capped; a worktree past
  // the cap lands in the unbound bucket, and `worktrees` is marked degraded so
  // that never silently reads as "bound to nothing".
  if (input.worktrees && input.worktrees.length > 0) {
    const looked = input.worktrees.slice(0, MAX_BINDING_LOOKUPS);
    const bindings: Record<string, string> = Object.create(null);
    const bindingReads = await loadWorktreeTasks(
      call,
      repoPath,
      looked.map((worktree) => worktree.path),
    );
    let bindingFailures = 0;
    let bindingFailureDetail = "";
    for (const result of bindingReads) {
      if (!result.ok) {
        bindingFailures += 1;
        if (!bindingFailureDetail) bindingFailureDetail = result.detail;
        continue;
      }
      if (result.taskId) bindings[result.path] = result.taskId;
    }
    input.bindings = bindings;
    if (bindingFailures > 0) {
      const why = bindingFailureDetail ? ` (${bindingFailureDetail})` : "";
      sources.worktrees = noteFailure(
        sources.worktrees,
        `couldn't read task binding for ${bindingFailures} worktree${bindingFailures === 1 ? "" : "s"}${why}`,
      );
    }
    if (input.worktrees.length > looked.length) {
      sources.worktrees = noteFailure(
        sources.worktrees,
        `only the first ${MAX_BINDING_LOOKUPS} of ${input.worktrees.length} worktrees ` +
          `had their task binding resolved`,
      );
    }
  }

  // Titles for the tasks that ended up on screen.
  const allTaskIds = [
    ...new Set([...(input.leases ?? []).map((l) => l.task_id), ...Object.values(input.bindings)]),
  ];
  const taskIds = allTaskIds.slice(0, MAX_TITLE_LOOKUPS);
  if (taskIds.length < allTaskIds.length)
    sources.tasks = noteFailure(
      sources.tasks,
      `titles loaded for ${taskIds.length} of ${allTaskIds.length} tasks; other rows use task IDs`,
    );
  if (taskIds.length > 0) {
    const titles: Record<string, string> = Object.create(null);
    try {
      const scopes = await loadTaskScopes(call, repoPath, taskIds);
      for (const taskId of taskIds) {
        const title = scopes[taskId]?.title;
        if (title) titles[taskId] = title;
      }
    } catch (e) {
      sources.tasks = noteFailure(
        sources.tasks,
        `task titles couldn't be read (${formatError(e)}); using task IDs`,
      );
    }
    input.titles = titles;
  }

  return projectWork(input);
}
