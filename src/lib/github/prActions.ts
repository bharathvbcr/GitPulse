import type { PrAction, PullRequestDetail } from "./types";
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

function prActionJournalKind(action: PrAction): string {
  switch (action.kind) {
    case "update_branch":
      return "pr-update-branch";
    case "ready":
      return action.undo ? "pr-draft" : "pr-ready";
    default:
      return `pr-${action.kind}`;
  }
}

function prActionJournalLabel(action: PrAction): string {
  switch (action.kind) {
    case "create":
      return `pr create ${action.base}`;
    case "ready":
      return `pr ${action.undo ? "ready --undo" : "ready"} #${action.number}`;
    case "update_branch":
      return `pr update-branch #${action.number}`;
    default:
      return `pr ${action.kind} #${action.number}`;
  }
}

/**
 * Confirms, sends and journals one pull-request action — the only way the
 * panel sends one. Resolves `null` when the person cancels; a refusal or a
 * gh failure rejects with gh's own message.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: PrAction,
  slug: string,
  context: { pr?: PullRequestDetail | null; headBranch?: string | null },
): Promise<Guarded<string> | null> {
  const confirmation = describePrAction(action, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const kind = prActionJournalKind(action);
  const label = prActionJournalLabel(action);
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind, label, ok: false });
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
 * The confirmation every pull-request action shows before it is sent.
 *
 * Each of these is published on GitHub under the person's account and is
 * visible to everyone with access to the repository, which every message
 * says. `slug` names where it lands; `pr` is the detail the reader looked at
 * (for review and merge), so the message can name the exact head commit a
 * merge is pinned to.
 */
export function describePrAction(
  action: PrAction,
  slug: string,
  context: { pr?: PullRequestDetail | null; headBranch?: string | null },
): PrActionConfirmation {
  const published = `This is published on GitHub (${slug}) under your account.`;
  switch (action.kind) {
    case "create": {
      const lines = [
        `Open ${action.draft ? "a draft" : "a"} pull request from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
        `Title: ${action.title.trim()}`,
      ];
      if (action.reviewers && action.reviewers.length > 0) {
        lines.push(`Reviewers: ${action.reviewers.join(", ")}`);
      }
      if (action.labels && action.labels.length > 0) {
        lines.push(`Labels: ${action.labels.join(", ")}`);
      }
      lines.push("Waylode does not push: the branch must already be on GitHub, or gh refuses.");
      lines.push(published);
      return {
        title: "Open Pull Request",
        message: lines.join("\n\n"),
        confirmLabel: "Open Pull Request",
        destructive: false,
      };
    }
    case "review": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: action.verdict === "approve" ? "Approve Pull Request" : "Submit Review",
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
        `Merge #${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${pr.head_ref} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
        `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes gh refuse rather than merge commits not shown here.`,
      ];
      if (action.delete_branch) {
        lines.push(
          `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.`,
        );
      }
      lines.push(`${published} A merge cannot be undone from here.`);
      return {
        title: "Merge Pull Request",
        message: lines.join("\n\n"),
        confirmLabel: "Merge",
        destructive: true,
      };
    }
    case "ready": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      if (action.undo) {
        return {
          title: "Convert to Draft",
          message: [
            `Convert ${subject} back to a draft pull request?`,
            "Draft pull requests cannot be merged until marked ready for review.",
            published,
          ].join("\n\n"),
          confirmLabel: "Convert to Draft",
          destructive: false,
        };
      }
      return {
        title: "Mark Ready for Review",
        message: [
          `Mark ${subject} ready for review?`,
          "Reviewers will be notified and merging will unlock once checks pass.",
          published,
        ].join("\n\n"),
        confirmLabel: "Mark Ready",
        destructive: false,
      };
    }
    case "edit": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const changes: string[] = [];
      if (action.title !== undefined) changes.push(`Title: ${action.title.trim()}`);
      if (action.body !== undefined) changes.push("Description updated.");
      if (action.base !== undefined) changes.push(`Base branch: ${action.base}`);
      if (action.add_reviewers?.length) changes.push(`Add reviewers: ${action.add_reviewers.join(", ")}`);
      if (action.remove_reviewers?.length) changes.push(`Remove reviewers: ${action.remove_reviewers.join(", ")}`);
      if (action.add_labels?.length) changes.push(`Add labels: ${action.add_labels.join(", ")}`);
      if (action.remove_labels?.length) changes.push(`Remove labels: ${action.remove_labels.join(", ")}`);
      return {
        title: "Edit Pull Request",
        message: [
          `Update ${subject}?`,
          ...(changes.length > 0 ? [changes.join("\n")] : []),
          published,
        ].join("\n\n"),
        confirmLabel: "Save Changes",
        destructive: false,
      };
    }
    case "close": {
      const pr = context.pr;
      const subject = pr ? `#${action.number} ${pr.title}` : `#${action.number}`;
      const lines = [`Close ${subject}?`];
      if (action.comment?.trim()) {
        lines.push(`Comment:\n${action.comment.trim()}`);
      }
      if (action.delete_branch) {
        lines.push(`The branch${pr ? ` ${pr.head_ref}` : ""} will also be deleted.`);
      }
      lines.push(published);
      return {
        title: "Close Pull Request",
        message: lines.join("\n\n"),
        confirmLabel: "Close Pull Request",
        destructive: true,
      };
    }
    case "reopen": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const lines = [`Reopen ${subject}?`];
      if (action.comment?.trim()) {
        lines.push(`Comment:\n${action.comment.trim()}`);
      }
      lines.push(published);
      return {
        title: "Reopen Pull Request",
        message: lines.join("\n\n"),
        confirmLabel: "Reopen",
        destructive: false,
      };
    }
    case "update_branch": {
      const pr = context.pr;
      const subject = pr ? `#${action.number} ${pr.title}` : `#${action.number}`;
      const branchLine = pr
        ? `Update ${subject} (${pr.head_ref}) from ${pr.base_ref}${action.rebase ? " using rebase" : ""}?`
        : `Update ${subject} from its base branch${action.rebase ? " using rebase" : ""}?`;
      return {
        title: "Update Pull Request Branch",
        message: [branchLine, published].join("\n\n"),
        confirmLabel: "Update Branch",
        destructive: false,
      };
    }
  }
}
