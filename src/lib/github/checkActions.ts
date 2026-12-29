// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Re-running and cancelling GitHub Actions work from a pull request's checks.
 * GitHub shows both to everyone, so each is confirmed first, by name.
 */
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import { askConfirm } from "../stores/modalStore";
import type { PrActionConfirmation } from "./prActions";
import type { PullRequestCheckRun } from "./types";

export type CheckAction =
  | { readonly kind: "rerun_failed"; readonly runId: number; readonly workflow: string }
  | { readonly kind: "rerun_job"; readonly runId: number; readonly jobId: number; readonly workflow: string; readonly job: string }
  | { readonly kind: "cancel_run"; readonly runId: number; readonly workflow: string };

/** What can be done from one check's row; null where GitHub would refuse. */
export interface CheckRowActions {
  readonly rerun: CheckAction | null;
  readonly cancel: CheckAction | null;
}

function workflowOf(check: PullRequestCheckRun): string {
  return check.workflow_name || `run ${check.workflow_run_id}`;
}

/** Runs with a job still to finish. GitHub takes no re-run of any part of them. */
function unfinishedRuns(checks: readonly PullRequestCheckRun[]): Set<number> {
  return new Set(
    checks.flatMap((check) => (check.bucket === "pending" && check.workflow_run_id ? [check.workflow_run_id] : [])),
  );
}

export function checkRowActions(check: PullRequestCheckRun, checks: readonly PullRequestCheckRun[]): CheckRowActions {
  const runId = check.workflow_run_id;
  if (!check.is_actions_job || !runId) return { rerun: null, cancel: null };
  const workflow = workflowOf(check);
  if (check.bucket === "pending") return { rerun: null, cancel: { kind: "cancel_run", runId, workflow } };
  if (!check.check_run_id || unfinishedRuns(checks).has(runId)) return { rerun: null, cancel: null };
  return { rerun: { kind: "rerun_job", runId, jobId: check.check_run_id, workflow, job: check.name }, cancel: null };
}

/** One "re-run failed jobs" for each finished run that has a failed job. */
export function failedRunActions(checks: readonly PullRequestCheckRun[]): Extract<CheckAction, { kind: "rerun_failed" }>[] {
  const unfinished = unfinishedRuns(checks);
  const byRun = new Map<number, Extract<CheckAction, { kind: "rerun_failed" }>>();
  for (const check of checks) {
    const runId = check.workflow_run_id;
    if (check.bucket !== "fail" || !check.is_actions_job || !runId || unfinished.has(runId) || byRun.has(runId)) continue;
    byRun.set(runId, { kind: "rerun_failed", runId, workflow: workflowOf(check) });
  }
  return [...byRun.values()];
}

/** The action being sent is held as reactive state, which is another object. */
export function sameCheckAction(a: CheckAction | null, b: CheckAction): boolean {
  return (
    a?.kind === b.kind &&
    a.runId === b.runId &&
    (a.kind !== "rerun_job" || b.kind !== "rerun_job" || a.jobId === b.jobId)
  );
}

/** "Couldn't <verb> <object>" for one that did not go through. */
export function checkActionFailure(action: CheckAction): { verb: string; object: string } {
  switch (action.kind) {
    case "rerun_failed":
      return { verb: "re-run the failed jobs of", object: action.workflow };
    case "rerun_job":
      return { verb: "re-run", object: action.job };
    case "cancel_run":
      return { verb: "cancel", object: action.workflow };
  }
}

export function checkActionDone(action: CheckAction): string {
  switch (action.kind) {
    case "rerun_failed":
      return `Re-running the failed jobs of ${action.workflow}.`;
    case "rerun_job":
      return `Re-running ${action.job}.`;
    case "cancel_run":
      return `Asked GitHub to cancel ${action.workflow}.`;
  }
}

export function describeCheckAction(action: CheckAction, repository: string): PrActionConfirmation {
  const where = `This is done on GitHub (${repository}) under your account.`;
  const run = `workflow run ${action.runId}`;
  switch (action.kind) {
    case "rerun_failed":
      return {
        title: "Re-run Failed Jobs",
        message: [`Re-run every failed job of ${action.workflow} (${run}), and the jobs that depend on them?`, where].join("\n\n"),
        confirmLabel: "Re-run Failed Jobs",
        destructive: false,
      };
    case "rerun_job":
      return {
        title: "Re-run Job",
        message: [`Re-run the job ${action.job} of ${action.workflow} (${run}), and the jobs that depend on it?`, where].join("\n\n"),
        confirmLabel: "Re-run Job",
        destructive: false,
      };
    case "cancel_run":
      return {
        title: "Cancel Workflow Run",
        message: [`Cancel ${action.workflow} (${run})?`, "Every job of this run that has not finished stops, not only this one.", where].join("\n\n"),
        confirmLabel: "Cancel Run",
        destructive: true,
      };
  }
}

function send(repoPath: string, action: CheckAction, repository: string): Promise<Guarded<string>> {
  const { runId } = action;
  switch (action.kind) {
    case "rerun_failed":
      return invoke<Guarded<string>>("cmd_github_rerun_run", { repoPath, runId, repository, mode: "failed" });
    case "rerun_job":
      return invoke<Guarded<string>>("cmd_github_rerun_run", { repoPath, runId, repository, mode: "job", jobId: action.jobId });
    case "cancel_run":
      return invoke<Guarded<string>>("cmd_github_cancel_run", { repoPath, runId, repository });
  }
}

/** Confirms and sends one; null when the person said no. `repository` is the one on screen. */
export async function confirmAndRunCheckAction(
  repoPath: string,
  action: CheckAction,
  repository: string,
): Promise<Guarded<string> | null> {
  if (!(await askConfirm(describeCheckAction(action, repository)))) return null;
  const label = `${action.kind.replaceAll("_", " ")} ${action.runId}`;
  try {
    const result = await send(repoPath, action, repository);
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: action.kind, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: action.kind, label, ok: false });
    throw error;
  } finally {
    invalidateGitHubContext(repoPath);
  }
}
