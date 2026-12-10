import type { PrAction, PullRequestDetail } from "./types";
import { shortHash } from "../format";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { askConfirm } from "../stores/modalStore";
import { harnessStore, verdictLabel, type Guarded, type PolicyVerdict } from "../stores/harnessStore";
import { worktreeSetupNotices, type WorktreeCreated } from "../branches/types";
import {
  checkoutForgePullRequest,
  forgeKindLabel,
  forgePrNoun,
  forgePrPrefix,
  openForgePullRequestWorktree,
  runForgePrAction,
  type ForgeKind,
  type ForgeRepoRef,
} from "../forge/client";

/** A pull request checked out in its own worktree. Mirrors `github::pr_worktree::PrWorktreeOpened`. */
export interface PrWorktreeOpened {
  path: string;
  branch: string;
  reused: boolean;
  head_oid: string;
  cross_repository: boolean;
  head_ref: string;
  head_owner: string;
  /** Present when this call created the worktree; null when one was reused. */
  created: WorktreeCreated | null;
  /** Why the branch was not brought up to the pull request head; null when it was. */
  update_error: string | null;
}

/**
 * The notice for a worktree that was created or reused: where it is, and
 * every step that did not happen. A branch that could not be updated is said
 * first, so a stale `pr/N` is never read as the pull request's current head.
 */
export function describePrWorktree(opened: PrWorktreeOpened): string {
  const verb = opened.reused ? "Reused" : "Opened";
  const parts = [`${verb} worktree ${opened.branch} at ${opened.path}`];
  if (opened.update_error) {
    parts.push(`${opened.branch} was not brought up to the pull request head: ${opened.update_error}`);
  }
  const created = opened.created;
  if (created) {
    parts.push(...worktreeSetupNotices(created, "create"));
    if (created.low_disk) {
      parts.push(`Build caches were not copied for want of disk: ${created.low_disk.skipped.join(", ")}`);
    }
    if (created.disk_unknown) parts.push("Free disk space couldn't be read, so no cache copy was limited on its account");
    if (created.devmap?.status === "failed") parts.push(`Code map setup failed: ${created.devmap.error}`);
    if (created.devmap?.status === "skipped") parts.push(`Code map setup was skipped: ${created.devmap.reason}`);
  }
  return parts.join("; ");
}

function withVerdict(message: string, policy: PolicyVerdict | null | undefined): string {
  return policy ? `${message} — ${verdictLabel(policy)}` : message;
}

/**
 * Opens the pull/merge request in a new worktree. Records the gate verdict once.
 * Callers must not record it again.
 */
export async function openPullRequestWorktree(
  repoPath: string,
  number: number,
  forge?: ForgeRepoRef | null,
): Promise<Guarded<PrWorktreeOpened>> {
  const result =
    forge && forge.kind !== "git_hub"
      ? await openForgePullRequestWorktree(repoPath, forge, number, true, false)
      : await invoke<Guarded<PrWorktreeOpened>>("cmd_github_open_pr_worktree", {
          repoPath,
          number,
          cowCaches: true,
          runHooks: false,
        });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

/**
 * Checks the pull/merge request out in the open checkout. Records the gate verdict
 * once. Callers must not record it again.
 */
export async function checkoutPullRequestInPlace(
  repoPath: string,
  number: number,
  forge?: ForgeRepoRef | null,
): Promise<Guarded<string>> {
  const result =
    forge && forge.kind !== "git_hub"
      ? await checkoutForgePullRequest(repoPath, forge, number)
      : await invoke<Guarded<string>>("cmd_github_checkout_pr", {
          repoPath,
          number,
        });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export { withVerdict };

/**
 * Confirms, sends and journals one pull/merge-request action — the only way the
 * panel sends one. Resolves `null` when the person cancels; a refusal or a
 * provider failure rejects with its own message.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: PrAction,
  slug: string,
  context: {
    pr?: PullRequestDetail | null;
    headBranch?: string | null;
    headSha?: string | null;
    forge?: ForgeRepoRef | null;
  },
): Promise<Guarded<string> | null> {
  const forge = context.forge ?? null;
  const forgeKind: ForgeKind = forge?.kind ?? "git_hub";
  const confirmation = describePrAction(action, slug, {
    pr: context.pr,
    headBranch: context.headBranch,
    headSha: context.headSha,
    forgeKind,
  });
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const prefix = forgePrPrefix(forgeKind);
  const label = action.kind === "create" ? `pr create ${action.base}` : `pr ${action.kind} ${prefix}${action.number}`;
  try {
    const result =
      forge && forge.kind !== "git_hub"
        ? await runForgePrAction(repoPath, forge, action)
        : await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: false });
    throw error;
  } finally {
    // Merged, closed or created: every reader of the shared GitHub context
    // (Work, the GitHub panel, the MANVI panel) must see it, not a read taken
    // before the action.
    invalidateGitHubContext(repoPath);
  }
}

export interface PrActionConfirmation {
  title: string;
  message: string;
  confirmLabel: string;
  destructive: boolean;
}

const VERDICT_LABEL = {
  approve: "Approve",
  request_changes: "Request changes on",
  comment: "Comment on",
} as const;

const METHOD_LABEL = {
  merge: "a merge commit",
  squash: "one squashed commit",
  rebase: "rebased commits",
} as const;

/**
 * The confirmation every pull/merge-request action shows before it is sent.
 *
 * Each of these is published on the target forge under the person's account and
 * is visible to everyone with access to the repository, which every message
 * says. `slug` names where it lands; `pr` is the detail the reader looked at
 * (for review and merge), so the message can name the exact head commit SHA.
 */
export function describePrAction(
  action: PrAction,
  slug: string,
  context: {
    pr?: PullRequestDetail | null;
    headBranch?: string | null;
    headSha?: string | null;
    forgeKind?: ForgeKind;
  },
): PrActionConfirmation {
  const forgeKind: ForgeKind = context.forgeKind ?? "git_hub";
  const forgeName = forgeKindLabel(forgeKind);
  const noun = forgePrNoun(forgeKind);
  const nounLower = noun.toLowerCase();
  const prefix = forgePrPrefix(forgeKind);
  const headSha = context.pr?.head_oid || context.headSha || null;
  const published = `This is published on ${forgeName} (${slug}) under your account.`;
  switch (action.kind) {
    case "create": {
      const lines = [
        `Open ${action.draft ? "a draft" : "a"} ${nounLower} from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
        `Title: ${action.title.trim()}`,
      ];
      if (headSha) {
        lines.push(`Head commit: ${shortHash(headSha)}`);
      }
      lines.push(
        forgeKind === "git_hub"
          ? "Waylode does not push: the branch must already be on GitHub, or gh refuses."
          : `Waylode does not push: the branch must already be on ${forgeName}, or the API refuses.`,
      );
      lines.push(published);
      return {
        title: `Open ${noun}`,
        message: lines.join("\n\n"),
        confirmLabel: `Open ${noun}`,
        destructive: false,
      };
    }
    case "review": {
      const subject = context.pr ? `${prefix}${action.number} ${context.pr.title}` : `${prefix}${action.number}`;
      const lines = [
        `${VERDICT_LABEL[action.verdict]} ${subject}?`,
        action.body.trim() ? `Review text:\n${action.body.trim()}` : "No review text.",
      ];
      if (forgeKind !== "git_hub" && headSha) {
        lines.push(`Head commit: ${shortHash(headSha)}`);
      }
      lines.push(published);
      return {
        title: action.verdict === "approve" ? `Approve ${noun}` : "Submit Review",
        message: lines.join("\n\n"),
        confirmLabel: action.verdict === "approve" ? "Approve" : "Submit Review",
        destructive: false,
      };
    }
    case "merge": {
      const pr = context.pr;
      const lines = [
        `Merge ${prefix}${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${pr.head_ref} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
        forgeKind === "git_hub"
          ? `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes gh refuse rather than merge commits not shown here.`
          : `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes ${forgeName} refuse rather than merge commits not shown here.`,
      ];
      if (action.delete_branch) {
        lines.push(
          forgeKind === "git_hub"
            ? `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.`
            : `The source branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on ${forgeName} after merge.`,
        );
      }
      lines.push(`${published} A merge cannot be undone from here.`);
      return {
        title: `Merge ${noun}`,
        message: lines.join("\n\n"),
        confirmLabel: "Merge",
        destructive: true,
      };
    }
  }
}

/** Confirmation dialog for outbound issue creation on non-GitHub forges. */
export function describeIssueAction(target: {
  forgeKind: ForgeKind;
  slug: string;
  title: string;
  labels: string[];
  headSha?: string | null;
}): PrActionConfirmation {
  const forgeName = forgeKindLabel(target.forgeKind);
  const lines = [
    `Create an issue on ${forgeName} (${target.slug})?`,
    `Title: ${target.title.trim()}`,
  ];
  if (target.labels.length > 0) {
    lines.push(`Labels: ${target.labels.join(", ")}`);
  }
  if (target.headSha) {
    lines.push(`Local HEAD commit: ${shortHash(target.headSha)}`);
  }
  lines.push(`This is published on ${forgeName} (${target.slug}) under your account.`);
  return {
    title: `Create ${forgeName} Issue`,
    message: lines.join("\n\n"),
    confirmLabel: "Create Issue",
    destructive: false,
  };
}

/** Confirmation dialog for outbound pipeline trigger, rerun, or cancel actions. */
export function describePipelineAction(
  kind: "trigger" | "rerun" | "cancel",
  target: {
    forgeKind: ForgeKind;
    slug: string;
    gitRef?: string;
    runId?: number;
    runLabel?: string;
    headSha?: string | null;
  },
): PrActionConfirmation {
  const forgeName = forgeKindLabel(target.forgeKind);
  const published = `Target: ${forgeName} (${target.slug}).`;
  const shaLine = target.headSha ? `Head commit: ${shortHash(target.headSha)}` : null;

  if (kind === "trigger") {
    const lines = [
      `Trigger a new ${forgeName} pipeline on ref ${target.gitRef ?? "HEAD"}?`,
      ...(shaLine ? [shaLine] : []),
      published,
    ];
    return {
      title: `Trigger ${forgeName} Pipeline`,
      message: lines.join("\n\n"),
      confirmLabel: "Trigger Pipeline",
      destructive: false,
    };
  }

  if (kind === "rerun") {
    const name = target.runLabel || `#${target.runId ?? ""}`;
    const lines = [
      `Re-run ${forgeName} pipeline ${name}?`,
      ...(shaLine ? [shaLine] : []),
      published,
    ];
    return {
      title: `Re-run ${forgeName} Pipeline`,
      message: lines.join("\n\n"),
      confirmLabel: "Re-run Pipeline",
      destructive: false,
    };
  }

  const name = target.runLabel || `#${target.runId ?? ""}`;
  const lines = [
    `Cancel ${forgeName} pipeline ${name}?`,
    ...(shaLine ? [shaLine] : []),
    published,
  ];
  return {
    title: `Cancel ${forgeName} Pipeline`,
    message: lines.join("\n\n"),
    confirmLabel: "Cancel Pipeline",
    destructive: true,
  };
}
