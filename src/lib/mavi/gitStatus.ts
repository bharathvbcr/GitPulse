/**
 * Pure Git / PR / CI status selector for Mavi threads.
 *
 * Joins each thread's branch against cached PR reads (`pullRequestReads`),
 * `readGitHubContext` snapshots, and `cmd_github_runs` updates. Degraded
 * GitHub states (untrusted repository, missing `gh`, rate limit, or error)
 * are surfaced explicitly rather than rendered as "no PR" or "no CI".
 */
import { asRunOutcome, type GitHubContext, type GitHubRunsReport, type PullRequestInfo, type RunOutcome, type WorkflowRunInfo } from "../github/types";
import type { PullRequestRead } from "../github/pullRequestReads";
import type { ThreadRecord } from "./threads";

export type GitHubDegradedKind = "untrusted" | "gh_missing" | "rate_limited" | "error";

export interface GitHubDegradedState {
  readonly kind: GitHubDegradedKind;
  readonly label: string;
  readonly detail: string;
}

export interface RepoGitHubSnapshot {
  readonly repoPath: string;
  readonly loading: boolean;
  readonly prs: readonly PullRequestInfo[];
  readonly runs: readonly WorkflowRunInfo[];
  readonly prsChecked: boolean;
  readonly runsChecked: boolean;
  readonly degraded: GitHubDegradedState | null;
  readonly updatedAt: number | null;
}

export interface ThreadPrSummary {
  readonly number: number;
  readonly title: string;
  readonly url: string;
  readonly isDraft: boolean;
  readonly state: string;
}

export interface ThreadCiSummary {
  readonly outcome: Exclude<RunOutcome, "unknown">;
  readonly label: string;
  readonly shortLabel: string;
  readonly tone: "accent" | "ok" | "danger" | "warn" | "neutral";
  readonly workflowName: string;
  readonly url: string;
}

export interface ThreadGitStatus {
  readonly repoPath: string | null;
  readonly branch: string | null;
  readonly pr: ThreadPrSummary | null;
  readonly ci: ThreadCiSummary | null;
  readonly degraded: GitHubDegradedState | null;
  readonly loading: boolean;
}

/** The local repository path whose GitHub context covers this thread, or null for SSH threads. */
export function threadRepoPath(
  record: Pick<ThreadRecord, "target" | "parentRepo"> | null | undefined,
): string | null {
  if (!record || record.target.kind !== "local") return null;
  const parent = typeof record.parentRepo === "string" ? record.parentRepo.trim() : "";
  return parent || record.target.root;
}

/** Classifies a degraded GitHub context or runs report honestly. */
export function classifyGitHubDegraded(input: {
  available?: boolean;
  checked?: boolean;
  cli_present?: boolean;
  error?: string | null;
  prs_error?: string | null;
  runs_error?: string | null;
}): GitHubDegradedState | null {
  const messages = [input.error, input.runs_error, input.prs_error]
    .filter((m): m is string => typeof m === "string" && m.trim().length > 0)
    .map((m) => m.trim());
  const detail = messages[0] ?? "";

  if (detail && /untrusted|not trusted|trust this repository|trust gate/i.test(detail)) {
    return { kind: "untrusted", label: "Untrusted repository", detail };
  }
  if (
    input.cli_present === false ||
    (detail && /gh.*not found|github cli|not installed|missing.*gh|no such file.*gh/i.test(detail))
  ) {
    return {
      kind: "gh_missing",
      label: "gh unavailable",
      detail: detail || "GitHub CLI (gh) is not installed or unavailable.",
    };
  }
  if (detail && /rate limit|secondary rate|api rate|403.*limit|throttl/i.test(detail)) {
    return { kind: "rate_limited", label: "GitHub rate limited", detail };
  }
  if (detail) {
    return { kind: "error", label: "GitHub unavailable", detail };
  }
  if (input.available === false || input.checked === false) {
    return {
      kind: "error",
      label: "GitHub unavailable",
      detail: "Couldn't check GitHub status.",
    };
  }
  return null;
}

export function ciOutcomeDisplay(
  outcome: RunOutcome,
): { label: string; shortLabel: string; tone: "accent" | "ok" | "danger" | "warn" | "neutral" } | null {
  switch (outcome) {
    case "in_flight":
      return { label: "CI running", shortLabel: "CI running", tone: "accent" };
    case "passed":
      return { label: "CI passed", shortLabel: "CI passed", tone: "ok" };
    case "failed":
      return { label: "CI failed", shortLabel: "CI failed", tone: "danger" };
    case "cancelled":
      return { label: "CI cancelled", shortLabel: "CI cancelled", tone: "neutral" };
    case "needs_person":
      return { label: "CI needs approval", shortLabel: "CI approval", tone: "warn" };
    default:
      return null;
  }
}

export function snapshotFromContext(
  repoPath: string,
  ctx: GitHubContext,
  now: number = Date.now(),
): RepoGitHubSnapshot {
  const degraded = classifyGitHubDegraded({
    available: ctx.available,
    cli_present: ctx.cli_present,
    error: ctx.error,
    prs_error: ctx.prs_error,
    runs_error: ctx.runs_error,
  });
  return {
    repoPath,
    loading: false,
    prs: ctx.available && !ctx.error && !ctx.prs_error ? ctx.pull_requests : [],
    runs: ctx.available && !ctx.error && !ctx.runs_error ? ctx.workflow_runs : [],
    prsChecked: ctx.available && !ctx.error && !ctx.prs_error,
    runsChecked: ctx.available && !ctx.error && !ctx.runs_error,
    degraded,
    updatedAt: now,
  };
}

export function applyRunsReport(
  previous: RepoGitHubSnapshot | undefined,
  repoPath: string,
  report: GitHubRunsReport,
  now: number = Date.now(),
): RepoGitHubSnapshot {
  if (!report.checked) {
    const degraded = classifyGitHubDegraded({
      available: report.available,
      checked: report.checked,
      cli_present: report.cli_present,
      error: report.error,
    });
    return {
      repoPath,
      loading: false,
      prs: previous?.prs ?? [],
      runs: previous?.runs ?? [],
      prsChecked: previous?.prsChecked ?? false,
      runsChecked: false,
      degraded: degraded ?? previous?.degraded ?? null,
      updatedAt: previous?.updatedAt ?? now,
    };
  }
  return {
    repoPath,
    loading: false,
    prs: previous?.prs ?? [],
    runs: report.runs,
    prsChecked: previous?.prsChecked ?? false,
    runsChecked: true,
    degraded: previous?.degraded?.kind === "untrusted" ? previous.degraded : null,
    updatedAt: now,
  };
}

function matchPrForBranch(prs: readonly PullRequestInfo[], branch: string): ThreadPrSummary | null {
  const candidates = prs.filter((pr) => !pr.is_cross_repository && pr.head_ref === branch);
  if (candidates.length === 0) return null;
  const open = candidates.find((pr) => pr.state.toUpperCase() === "OPEN") ?? candidates[0]!;
  return {
    number: open.number,
    title: open.title,
    url: open.url,
    isDraft: open.is_draft,
    state: open.state,
  };
}

function runSortKey(run: WorkflowRunInfo): string {
  return run.updated_at || run.started_at || run.created_at || "";
}

function matchCiForBranch(runs: readonly WorkflowRunInfo[], branch: string): ThreadCiSummary | null {
  const matching = runs.filter((run) => run.head_branch === branch);
  if (matching.length === 0) return null;
  const sorted = [...matching].sort((a, b) => {
    const cmp = runSortKey(b).localeCompare(runSortKey(a));
    return cmp !== 0 ? cmp : b.id - a.id;
  });
  for (const run of sorted) {
    const outcome = asRunOutcome(run.outcome);
    const display = ciOutcomeDisplay(outcome);
    if (display && outcome !== "unknown") {
      return {
        outcome,
        label: display.label,
        shortLabel: display.shortLabel,
        tone: display.tone,
        workflowName: run.name || run.title || "CI",
        url: run.url,
      };
    }
  }
  return null;
}

/** Joins a thread's branch against cached PR reads and the repository's GitHub snapshot. */
export function selectThreadGitStatus(input: {
  repoPath: string | null;
  branch: string | null;
  prRead?: PullRequestRead | null;
  snapshot?: RepoGitHubSnapshot | null;
}): ThreadGitStatus {
  const { repoPath, branch, prRead, snapshot } = input;
  if (!repoPath) {
    return {
      repoPath: null,
      branch,
      pr: null,
      ci: null,
      degraded: null,
      loading: false,
    };
  }

  const prs = snapshot?.prsChecked ? snapshot.prs : prRead?.prs ?? [];
  const runs = snapshot?.runsChecked ? snapshot.runs : [];
  const pr = branch ? matchPrForBranch(prs, branch) : null;
  const ci = branch ? matchCiForBranch(runs, branch) : null;

  return {
    repoPath,
    branch,
    pr,
    ci,
    degraded: snapshot?.degraded ?? null,
    loading: snapshot?.loading ?? false,
  };
}
