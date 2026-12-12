/**
 * Git worktree inspection, GitHub Actions CI summary, and commit / PR / land
 * actions for local Mavi threads running on a named branch in a linked worktree.
 */
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { familyFromCommonDir } from "../repos/repoFamily";
import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import { repoStore, type ResolvedRepo } from "../stores/repoStore";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import { squashesByDefault } from "../workbench/attemptBranch";
import type { WorktreeInfo } from "../branches/types";
import type { WorktreeMergeBatchLane, WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
import type { GitHubRunsReport, PrAction, RunOutcome, WorkflowRunInfo } from "../github/types";
import type { FileStatus } from "../repos/storeTypes";

export interface MaviWorktreeState {
  readonly root: string;
  readonly mainRoot: string;
  readonly branch: string;
  readonly targetBranch: string;
  readonly headOid: string;
  readonly dirtyFiles: number | null;
  readonly isLocked: boolean;
}

export interface BranchCiSummary {
  readonly outcome: RunOutcome;
  readonly label: string;
  readonly url: string;
  readonly workflowName: string;
  readonly passedCount: number;
  readonly totalCount: number;
}

export interface MaviBranchCiState {
  /** True when the repository has a GitHub remote and `gh` returned a checked report. */
  readonly available: boolean;
  readonly summary: BranchCiSummary | null;
}

export interface MaviWorktreeControlState {
  readonly hasUncommittedChanges: boolean;
  readonly canLand: boolean;
  readonly showCommitPrompt: boolean;
  readonly showPrAction: boolean;
  readonly showCiPill: boolean;
}

/**
 * Pure control visibility rules for the Mavi worktree action bar and Changes footer:
 * - Hide `Land` whenever the worktree is dirty or its cleanliness is unknown.
 * - Show a commit prompt when the worktree has uncommitted changes.
 * - Hide `Create PR` and CI status cleanly when GitHub / `gh` is unavailable.
 */
export function deriveMaviWorktreeControls(
  worktree: Pick<MaviWorktreeState, "dirtyFiles" | "isLocked">,
  ci: MaviBranchCiState,
): MaviWorktreeControlState {
  const hasUncommittedChanges = typeof worktree.dirtyFiles === "number" && worktree.dirtyFiles > 0;
  const isClean = worktree.dirtyFiles === 0;
  return {
    hasUncommittedChanges,
    canLand: isClean && !worktree.isLocked,
    showCommitPrompt: hasUncommittedChanges,
    showPrAction: ci.available,
    showCiPill: ci.available && ci.summary !== null,
  };
}

/**
 * Summarizes the latest GitHub Actions runs on `branch` from a `cmd_github_runs` report.
 * Returns `{ available: false, summary: null }` when GitHub / `gh` is unavailable or unchecked.
 */
export function summarizeBranchCi(report: GitHubRunsReport | null, branch: string): MaviBranchCiState {
  if (!report || !report.available || !report.checked || !report.cli_present) {
    return { available: false, summary: null };
  }
  const branchRuns = report.runs.filter((run) => run.head_branch === branch);
  if (branchRuns.length === 0) {
    return { available: true, summary: null };
  }
  const latest = branchRuns[0]!;
  const latestSha = latest.head_sha;
  const sameHead = latestSha
    ? branchRuns.filter((run) => run.head_sha === latestSha)
    : [latest];
  // Deduplicate by workflow name (keep newest per workflow).
  const byWorkflow = new Map<string, WorkflowRunInfo>();
  for (const run of sameHead) {
    const key = run.name || String(run.id);
    if (!byWorkflow.has(key)) byWorkflow.set(key, run);
  }
  const group = [...byWorkflow.values()];
  const totalCount = group.length;
  const passedCount = group.filter((r) => r.outcome === "passed").length;
  const hasFailed = group.some((r) => r.outcome === "failed");
  const hasInFlight = group.some((r) => r.outcome === "in_flight");
  const hasNeedsPerson = group.some((r) => r.outcome === "needs_person");
  const hasCancelled = group.some((r) => r.outcome === "cancelled");

  let outcome: RunOutcome = latest.outcome;
  if (hasFailed) outcome = "failed";
  else if (hasInFlight) outcome = "in_flight";
  else if (hasNeedsPerson) outcome = "needs_person";
  else if (passedCount === totalCount && totalCount > 0) outcome = "passed";
  else if (hasCancelled) outcome = "cancelled";

  const countSuffix = totalCount > 1 ? ` (${passedCount}/${totalCount})` : "";
  const label =
    outcome === "passed"
      ? `CI passed${countSuffix}`
      : outcome === "failed"
        ? `CI failed${countSuffix}`
        : outcome === "in_flight"
          ? `CI running${countSuffix}`
          : outcome === "needs_person"
            ? `CI needs approval${countSuffix}`
            : outcome === "cancelled"
              ? `CI cancelled${countSuffix}`
              : `CI ${latest.status || "unknown"}`;

  const representative =
    (hasFailed ? group.find((r) => r.outcome === "failed") : undefined) ??
    (hasInFlight ? group.find((r) => r.outcome === "in_flight") : undefined) ??
    latest;

  return {
    available: true,
    summary: {
      outcome,
      label,
      url: representative.url,
      workflowName: representative.name || "CI",
      passedCount,
      totalCount,
    },
  };
}

export function buildMaviLandLane(state: Pick<MaviWorktreeState, "root" | "branch" | "headOid">): WorktreeMergeBatchLane {
  return {
    worktree_path: state.root,
    branch: state.branch,
    source_oid: state.headOid || null,
    squash: squashesByDefault(state.branch),
    commit_message: null,
    hot_files: null,
    verify_in_scratch: false,
  };
}

/**
 * Inspects a local Mavi thread root. Returns `null` for main checkouts,
 * detached HEADs, or directories that are not a linked Git worktree.
 */
export async function inspectMaviWorktree(
  root: string,
  invokeFn: typeof invoke = invoke,
): Promise<MaviWorktreeState | null> {
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  const resolved = await invokeFn<ResolvedRepo>("cmd_resolve_repo", { repoPath: root });
  const mainRoot = familyFromCommonDir(resolved.common_dir, opts)?.root ?? null;
  if (!mainRoot) return null;
  const rootKey = identityKey(root, opts);
  const mainKey = identityKey(mainRoot, opts);
  if (!rootKey || !mainKey || rootKey === mainKey) return null;

  const worktrees = await invokeFn<WorktreeInfo[]>("cmd_list_worktrees", {
    repoPath: mainRoot,
    depth: "dirty",
  });
  const own = worktrees.find((wt) => identityKey(wt.path, opts) === rootKey);
  if (!own || own.is_main || own.is_bare || !own.branch) return null;
  const main = worktrees.find((wt) => wt.is_main);
  return {
    root: own.path,
    mainRoot,
    branch: own.branch,
    targetBranch: main?.branch || "main",
    headOid: own.head,
    dirtyFiles: own.dirty_files,
    isLocked: own.is_locked,
  };
}

export async function loadMaviBranchCi(
  root: string,
  branch: string,
  invokeFn: typeof invoke = invoke,
): Promise<MaviBranchCiState> {
  const report = await invokeFn<GitHubRunsReport>("cmd_github_runs", { repoPath: root });
  return summarizeBranchCi(report, branch);
}

/**
 * Stages any unstaged working-tree changes in `root` and commits them via `cmd_commit`.
 */
export async function commitMaviWorktree(
  root: string,
  message: string,
  invokeFn: typeof invoke = invoke,
): Promise<Guarded<string>> {
  const trimmed = message.trim();
  if (!trimmed) {
    throw new Error("Enter a commit message.");
  }
  const statuses = await invokeFn<FileStatus[]>("cmd_get_status", { repoPath: root });
  const unstaged = [
    ...new Set(
      statuses
        .filter((file) => !file.is_staged || (file.status_code.length >= 2 && file.status_code[1] !== " "))
        .map((file) => file.path),
    ),
  ];
  if (unstaged.length > 0) {
    const staged = await invokeFn<Guarded<number>>("cmd_change_index", {
      repoPath: root,
      filePaths: unstaged,
      action: "stage",
    });
    harnessStore.recordVerdict(staged.policy, root);
  }
  const committed = await invokeFn<Guarded<string>>("cmd_commit", {
    repoPath: root,
    message: trimmed,
    amend: false,
    allowSecrets: null,
  });
  harnessStore.recordVerdict(committed.policy, root);
  return committed;
}

/**
 * Pushes the Mavi worktree branch via `cmd_push` and opens a pull request via `cmd_github_pr_action`.
 */
export async function createMaviPullRequest(
  root: string,
  branch: string,
  options: { title: string; body: string; base: string; draft?: boolean },
  invokeFn: typeof invoke = invoke,
): Promise<Guarded<string>> {
  const title = options.title.trim();
  if (!title) {
    throw new Error("Enter a pull request title.");
  }
  const pushed = await invokeFn<Guarded<string>>("cmd_push", {
    repoPath: root,
    remote: null,
    branch,
    force: false,
    allowSecrets: null,
  });
  harnessStore.recordVerdict(pushed.policy, root);

  const action: PrAction = {
    kind: "create",
    title,
    body: options.body,
    base: options.base.trim() || "main",
    draft: options.draft ?? false,
  };
  try {
    const created = await invokeFn<Guarded<string>>("cmd_github_pr_action", {
      repoPath: root,
      action,
    });
    harnessStore.recordVerdict(created.policy, root);
    harnessStore.recordAction({
      repoPath: root,
      kind: "pr-create",
      label: `pr create ${action.base}`,
      ok: true,
    });
    return created;
  } catch (err) {
    harnessStore.recordAction({
      repoPath: root,
      kind: "pr-create",
      label: `pr create ${action.base}`,
      ok: false,
    });
    throw err;
  } finally {
    invalidateGitHubContext(root);
  }
}

/**
 * Lands a clean Mavi worktree branch into the repository's main checkout using
 * `cmd_worktree_merge_batch` (squash-by-default for `mavi/` branches) and
 * closes any stranded open tab if the worktree was removed.
 */
export async function landMaviWorktree(
  state: MaviWorktreeState,
  invokeFn: typeof invoke = invoke,
): Promise<WorktreeMergeBatchResult | null> {
  const trusted = await repoStore.trustRepo(state.root);
  if (!trusted) return null;
  const statuses = await invokeFn<FileStatus[]>("cmd_get_status", { repoPath: state.root });
  if (statuses.length > 0) {
    throw new Error("Worktree has uncommitted changes — commit before landing.");
  }
  const lane = buildMaviLandLane(state);
  const res = await invokeFn<WorktreeMergeBatchResult>("cmd_worktree_merge_batch", {
    repoPath: state.mainRoot,
    targetBranch: state.targetBranch || null,
    lanes: [lane],
    removeWorktrees: true,
  });
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  for (const outcome of res.outcomes) {
    if (outcome.worktree_removed && outcome.worktree_path) {
      const targetKey = identityKey(outcome.worktree_path, opts);
      const stranded = get(repoStore).openTabs.find((t) => identityKey(t.path, opts) === targetKey);
      if (stranded) await repoStore.closeTab(stranded.id);
    }
  }
  return res;
}
