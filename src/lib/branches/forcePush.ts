/**
 * Shared confirmation gate for every explicit `--force-with-lease` push trigger.
 *
 * Force-pushing rewrites remote history after an amend or rebase. Routing all
 * entry points (sidebar split push, collapsed rail menu, branch context menu,
 * Command Palette, and stacked PR sync) through one helper guarantees that
 * every force push names the target branch, highlights default-branch risk,
 * uses the destructive confirmation button, and captures the repository target
 * before awaiting user input so a tab switch cannot redirect the push.
 */
import { get } from "svelte/store";
import { askConfirm, type ConfirmPromptOptions } from "../stores/modalStore";
import { repoStore, type BranchInfo, type MutationOutcome } from "../stores/repoStore";
import type { MutationTarget } from "../repos/storeTypes";

export interface ForcePushPromptParams {
  /** Target branch name shown in the confirmation copy. */
  branchName?: string | null;
  /** Explicit remote name (e.g. "origin"), if known. */
  remote?: string | null;
  /** Tracking upstream ref (e.g. "origin/feat/login"), if known. */
  upstream?: string | null;
  /** True when the target branch is the repository default branch. */
  isDefault?: boolean;
}

export interface ForcePushOptions {
  /** Explicit branch ref passed to `repoStore.push`. Omit to push the current branch. */
  branch?: string;
  /** Display name for the branch when `branch` is omitted (e.g. from a palette snapshot). */
  branchLabel?: string | null;
  /** Explicit remote name passed to `repoStore.push`. */
  remote?: string;
  /** Override whether the target branch is the default branch; otherwise resolved from `repoStore`. */
  isDefault?: boolean;
  /** Tracking upstream ref (e.g. "origin/feat") shown in the prompt; otherwise resolved from `repoStore`. */
  upstream?: string | null;
  /** Pre-captured repository target; captured automatically before prompting when omitted. */
  target?: MutationTarget | null;
}

function formatDestination(remote?: string | null, upstream?: string | null): string {
  const trimmedUpstream = upstream?.trim();
  if (trimmedUpstream) return `"${trimmedUpstream}"`;
  const trimmedRemote = remote?.trim();
  if (trimmedRemote) return `"${trimmedRemote}"`;
  return "its upstream remote";
}

/**
 * Builds the destructive confirmation prompt options for a single-branch
 * `--force-with-lease --force-if-includes` push.
 */
export function buildForcePushConfirmOptions(
  params: ForcePushPromptParams,
): Omit<ConfirmPromptOptions, "mode"> {
  const name = params.branchName?.trim() || "the current branch";
  const isDefault = Boolean(params.isDefault);
  const destination = formatDestination(params.remote, params.upstream);

  const lines: string[] = [];
  if (isDefault) {
    lines.push(
      `Warning: "${name}" is the repository default branch. Rewriting its remote history can disrupt collaborators.`,
    );
  }
  lines.push(
    `Push "${name}" to ${destination} using --force-with-lease --force-if-includes?`,
  );
  lines.push(
    "This rewrites remote history for this branch. Git will still refuse the push if the remote has commits you have not fetched or integrated.",
  );

  return {
    title: isDefault
      ? `Force push default branch "${name}"?`
      : `Force push "${name}"?`,
    message: lines.join("\n\n"),
    confirmLabel: isDefault ? "Force push default branch" : "Force push with lease",
    cancelLabel: "Cancel",
    destructive: true,
  };
}

/**
 * Builds the destructive confirmation prompt options for force-pushing one or
 * more branches in a stacked PR sync.
 */
export function buildBatchForcePushConfirmOptions(
  branches: readonly string[],
  branchInfos: readonly Pick<BranchInfo, "name" | "is_remote" | "is_default" | "upstream">[] = [],
): Omit<ConfirmPromptOptions, "mode"> {
  if (branches.length === 1) {
    const only = branches[0];
    const info = branchInfos.find((b) => !b.is_remote && b.name === only);
    return buildForcePushConfirmOptions({
      branchName: only,
      upstream: info?.upstream,
      isDefault: info?.is_default,
    });
  }

  const defaultBranches = branches.filter((name) =>
    branchInfos.some((b) => !b.is_remote && b.name === name && b.is_default),
  );
  const hasDefault = defaultBranches.length > 0;
  const lines: string[] = [];
  if (hasDefault) {
    lines.push(
      `Warning: ${defaultBranches.map((b) => `"${b}"`).join(", ")} is the repository default branch. Rewriting its remote history can disrupt collaborators.`,
    );
  }
  lines.push(
    `Force push ${branches.length} branches with --force-with-lease --force-if-includes?\n${branches.map((b) => `• ${b}`).join("\n")}`,
  );
  lines.push(
    "This rewrites remote history for each listed branch. Git will still refuse any branch whose remote has commits you have not fetched or integrated.",
  );

  return {
    title: hasDefault
      ? `Force push ${branches.length} branches (includes default branch)?`
      : `Force push ${branches.length} branches?`,
    message: lines.join("\n\n"),
    confirmLabel: hasDefault ? "Force push with lease (includes default)" : "Force push with lease",
    cancelLabel: "Cancel",
    destructive: true,
  };
}

/**
 * Prompts the user for destructive confirmation and, if confirmed, executes
 * `repoStore.push(..., true, target)`. Returns `null` when cancelled without
 * invoking `cmd_push`.
 */
export async function confirmAndForcePush(
  options: ForcePushOptions = {},
): Promise<MutationOutcome | null> {
  // Capture the repository target before opening the confirmation modal so a
  // tab switch while the modal is open cannot redirect the force push.
  const target = options.target !== undefined ? options.target : repoStore.captureTarget();
  const state = get(repoStore);
  const lookupName = options.branch ?? options.branchLabel ?? state.currentBranch ?? undefined;
  const branchInfo = state.branches.find(
    (b) => !b.is_remote && (lookupName ? b.name === lookupName : b.is_current),
  );

  const confirmed = await askConfirm(
    buildForcePushConfirmOptions({
      branchName: lookupName ?? branchInfo?.name,
      remote: options.remote,
      upstream: options.upstream !== undefined ? options.upstream : branchInfo?.upstream,
      isDefault: options.isDefault !== undefined ? options.isDefault : branchInfo?.is_default,
    }),
  );
  if (!confirmed) return null;

  return repoStore.push(options.remote, options.branch, true, target);
}

/**
 * Prompts the user for destructive confirmation before force-pushing a list of
 * stack branches. Returns `true` only on explicit confirmation.
 */
export async function confirmForcePushBranches(
  branches: readonly string[],
  branchInfos?: readonly BranchInfo[],
): Promise<boolean> {
  if (branches.length === 0) return true;
  const infos = branchInfos ?? get(repoStore).branches;
  return askConfirm(buildBatchForcePushConfirmOptions(branches, infos));
}
