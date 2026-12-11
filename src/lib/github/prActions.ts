import type { ForgePrAction, PrAction, PullRequestDetail } from "./types";
import { forgeKindLabel, forgePrNoun, type ForgeKind, type ForgeRepoRef } from "../forge/client";
import { shortHash } from "../format";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { askConfirm } from "../stores/modalStore";
import { harnessStore, verdictLabel, type Guarded, type PolicyVerdict } from "../stores/harnessStore";
import { worktreeSetupNotices, type WorktreeCreated } from "../branches/types";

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
 * Opens the pull request in a new worktree. Records the gate verdict once.
 * Callers must not record it again.
 */
export async function openPullRequestWorktree(
  repoPath: string,
  number: number,
): Promise<Guarded<PrWorktreeOpened>> {
  const result = await invoke<Guarded<PrWorktreeOpened>>("cmd_github_open_pr_worktree", {
    repoPath,
    number,
    cowCaches: true,
    runHooks: false,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

/**
 * Checks the pull request out in the open checkout. Records the gate verdict
 * once. Callers must not record it again.
 */
export async function checkoutPullRequestInPlace(
  repoPath: string,
  number: number,
): Promise<Guarded<string>> {
  const result = await invoke<Guarded<string>>("cmd_github_checkout_pr", {
    repoPath,
    number,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export { withVerdict };

export interface PrActionContext {
  pr?: PullRequestDetail | null;
  headBranch?: string | null;
  forgeKind?: ForgeKind;
  forgeOverride?: ForgeRepoRef | null;
}

/**
 * Confirms, sends and journals one pull-request or merge-request action —
 * the only way the panel sends one. Resolves `null` when the person cancels;
 * a refusal or forge failure rejects with the backend's message.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: ForgePrAction,
  slug: string,
  context: PrActionContext,
): Promise<Guarded<string> | null> {
  const confirmation = describePrAction(action, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const prefix = context.forgeKind === "git_lab" ? "!" : "#";
  const label =
    action.kind === "create"
      ? `pr create ${action.base}`
      : `pr ${action.kind} ${prefix}${action.number}`;
  try {
    const result = await invoke<Guarded<string>>("cmd_forge_pr_action", {
      repoPath,
      action,
      forgeOverride: context.forgeOverride ?? null,
    });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: false });
    throw error;
  } finally {
    // Merged, closed or created: every reader of the shared GitHub context
    // (Work, the Remote panel, the MANVI panel) must see it, not a read taken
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
 * The confirmation every pull-request or merge-request action shows before it
 * is sent.
 *
 * Each of these is published on the active forge (GitHub, GitLab, or Bitbucket)
 * under the person's account and is visible to everyone with access to the
 * repository, which every message says. `slug` names where it lands; `pr` is
 * the detail the reader looked at, so the message can name the exact head
 * commit a merge is pinned to.
 */
export function describePrAction(
  action: PrAction,
  slug: string,
  context: PrActionContext,
): PrActionConfirmation {
  const kind: ForgeKind = context.forgeKind ?? "git_hub";
  const forgeName = forgeKindLabel(kind);
  const noun = forgePrNoun(kind);
  const nounLower = noun.toLowerCase();
  const prefix = kind === "git_lab" ? "!" : "#";
  const published = `This is published on ${forgeName} (${slug}) under your account.`;

  switch (action.kind) {
    case "create": {
      const lines = [
        `Open ${action.draft ? "a draft" : "a"} ${nounLower} from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
        `Title: ${action.title.trim()}`,
      ];
      if (action.reviewers && action.reviewers.length > 0) {
        lines.push(`Reviewers: ${action.reviewers.join(", ")}`);
      }
      if (action.labels && action.labels.length > 0) {
        lines.push(`Labels: ${action.labels.join(", ")}`);
      }
      lines.push(
        `Waylode does not push implicitly: make sure the branch is on ${forgeName} (or use push-before-create).`,
        published,
      );
      return {
        title: `Open ${noun}`,
        message: lines.join("\n\n"),
        confirmLabel: `Open ${noun}`,
        destructive: false,
      };
    }
    case "ready": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      return {
        title: "Mark Ready for Review",
        message: [
          `Mark ${subject} ready for review?`,
          `This removes its draft status so reviewers can merge it.`,
          published,
        ].join("\n\n"),
        confirmLabel: "Mark Ready",
        destructive: false,
      };
    }
    case "edit": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      const changes: string[] = [];
      if (action.title !== undefined) changes.push(`Title: ${action.title.trim()}`);
      if (action.base !== undefined) changes.push(`Target branch: ${action.base}`);
      if (action.body !== undefined) changes.push("Description updated.");
      if (action.add_labels && action.add_labels.length > 0) {
        changes.push(`Add labels: ${action.add_labels.join(", ")}`);
      }
      if (action.remove_labels && action.remove_labels.length > 0) {
        changes.push(`Remove labels: ${action.remove_labels.join(", ")}`);
      }
      if (action.add_reviewers && action.add_reviewers.length > 0) {
        changes.push(`Add reviewers: ${action.add_reviewers.join(", ")}`);
      }
      return {
        title: `Update ${noun}`,
        message: [`Update ${subject}?`, changes.join("\n"), published].filter(Boolean).join("\n\n"),
        confirmLabel: "Save Changes",
        destructive: false,
      };
    }
    case "review": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      return {
        title: action.verdict === "approve" ? `Approve ${noun}` : "Submit Review",
        message: [
          `${VERDICT_LABEL[action.verdict]} ${subject}?`,
          action.body.trim() ? `Review text:\n${action.body.trim()}` : "No review text.",
          published,
        ].join("\n\n"),
        confirmLabel: action.verdict === "approve" ? "Approve" : "Submit Review",
        destructive: false,
      };
    }
    case "merge": {
      const pr = context.pr;
      const lines = [
        `Merge ${prefix}${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${pr.head_ref} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
      ];
      if (action.head_oid) {
        lines.push(
          `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes ${forgeName} refuse rather than merge commits not shown here.`,
        );
      }
      if (action.delete_branch) {
        lines.push(
          `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on ${forgeName}${kind === "git_hub" ? " and locally; if you have it checked out, gh switches you to the base branch" : ""}.`,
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
    case "close": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      const verb = kind === "bitbucket" ? "Decline" : "Close";
      const lines = [`${verb} ${subject}?`];
      if (action.comment?.trim()) {
        lines.push(`Comment:\n${action.comment.trim()}`);
      }
      lines.push(published);
      return {
        title: `${verb} ${noun}`,
        message: lines.join("\n\n"),
        confirmLabel: `${verb} ${noun}`,
        destructive: true,
      };
    }
    case "reopen": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      return {
        title: `Reopen ${noun}`,
        message: [`Reopen ${subject}?`, published].join("\n\n"),
        confirmLabel: `Reopen ${noun}`,
        destructive: false,
      };
    }
    case "update_branch": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      return {
        title: "Update Branch",
        message: [
          `Update ${subject} with the latest commits from its base branch on ${forgeName}?`,
          published,
        ].join("\n\n"),
        confirmLabel: "Update Branch",
        destructive: false,
      };
    }
  }
}
