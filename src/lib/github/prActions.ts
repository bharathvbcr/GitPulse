import type {
  PrAction,
  PrPendingReviewAction,
  PrReviewInlineComment,
  PrReviewMutation,
  PrReviewMutationResult,
  PrThreadAction,
  PullRequestDetail,
} from "./types";
import type { ReviewComment } from "../diff/reviewComments";
import { forgeKindLabel, forgePrNoun, forgePrPrefix, type ForgeKind } from "../forge/client";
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
  remoteName?: string | null,
): Promise<Guarded<PrWorktreeOpened>> {
  const result = await invoke<Guarded<PrWorktreeOpened>>("cmd_github_open_pr_worktree", {
    repoPath,
    number,
    cowCaches: true,
    runHooks: false,
    ...(remoteName ? { remoteName } : {}),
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
  remoteName?: string | null,
): Promise<Guarded<string>> {
  const result = await invoke<Guarded<string>>(
    "cmd_github_checkout_pr",
    remoteName ? { repoPath, number, remoteName } : { repoPath, number },
  );
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export { withVerdict };

/** Maps local anchored draft comments into GitHub inline review comment payloads. */
export function reviewCommentsToInlinePayload(
  comments: readonly ReviewComment[],
): PrReviewInlineComment[] {
  return comments.map((comment) => {
    const side = comment.side === "old" ? "LEFT" : "RIGHT";
    const payload: PrReviewInlineComment = {
      path: comment.filePath,
      line: comment.endLine,
      side,
      body: comment.note,
    };
    if (comment.endLine > comment.startLine) {
      payload.start_line = comment.startLine;
      payload.start_side = side;
    }
    return payload;
  });
}

export type ConfirmablePrAction = PrAction | PrPendingReviewAction;

/**
 * Replies to, resolves, or unresolves an existing GitHub pull request review
 * thread through the command gate. Records the policy verdict and action once.
 */
export async function runPrThreadAction(
  repoPath: string,
  action: PrThreadAction,
): Promise<Guarded<string>> {
  const label = `pr thread ${action.kind} ${action.thread_id}`;
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_thread_action", {
      repoPath,
      action,
    });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-thread-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-thread-${action.kind}`, label, ok: false });
    throw error;
  }
}

/**
 * Confirms, sends and journals one pull/merge-request action — the only way the
 * panel sends one. Resolves `null` when the person cancels; a refusal or a
 * provider failure rejects with its message.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: ConfirmablePrAction,
  slug: string,
  context: {
    pr?: PullRequestDetail | null;
    headBranch?: string | null;
    forgeKind?: ForgeKind | null;
    remoteName?: string | null;
  },
): Promise<Guarded<string> | null> {
  const confirmation = describePrAction(action, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const prefix = context.forgeKind ? forgePrPrefix(context.forgeKind) : "#";
  const label = action.kind === "create" ? `pr create ${action.base}` : `pr ${action.kind} ${prefix}${action.number}`;
  try {
    if (action.kind === "submit_pending_review" || action.kind === "discard_pending_review") {
      const mutation: PrReviewMutation =
        action.kind === "submit_pending_review"
          ? {
              kind: "submit_pending_review",
              review_id: action.review_id,
              verdict: action.verdict,
              body: action.body,
            }
          : {
              kind: "discard_pending_review",
              review_id: action.review_id,
            };
      const result = await invoke<Guarded<PrReviewMutationResult>>("cmd_github_pr_review_mutation", {
        repoPath,
        mutation,
      });
      harnessStore.recordVerdict(result.policy, repoPath);
      harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
      return { policy: result.policy, output: result.output.message };
    }
    const result = await invoke<Guarded<string>>(
      "cmd_github_pr_action",
      context.remoteName
        ? { repoPath, action, remoteName: context.remoteName }
        : { repoPath, action },
    );
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: false });
    throw error;
  } finally {
    // Merged, closed or created: every reader of the shared Remote context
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
 * The confirmation every pull-request action shows before it is sent.
 *
 * Each of these is published on GitHub under the person's account and is
 * visible to everyone with access to the repository, which every message
 * says. `slug` names where it lands; `pr` is the detail the reader looked at
 * (for review and merge), so the message can name the exact head commit a
 * merge is pinned to.
 */
export function describePrAction(
  action: ConfirmablePrAction,
  slug: string,
  context: {
    pr?: PullRequestDetail | null;
    headBranch?: string | null;
    forgeKind?: ForgeKind | null;
    remoteName?: string | null;
  },
): PrActionConfirmation {
  const kind: ForgeKind = context.forgeKind ?? "git_hub";
  const forgeName = forgeKindLabel(kind);
  const prNoun = forgePrNoun(kind);
  const prefix = forgePrPrefix(kind);
  const published = `This is published on ${forgeName} (${slug}) under your account.`;
  switch (action.kind) {
    case "create":
      return {
        title: `Open ${prNoun}`,
        message: [
          `Open ${action.draft ? "a draft" : "a"} ${prNoun.toLowerCase()} from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
          `Title: ${action.title.trim()}`,
          kind === "git_hub"
            ? "Waylode does not push: the branch must already be on GitHub, or gh refuses."
            : `Waylode does not push: the branch must already exist on ${forgeName}.`,
          published,
        ].join("\n\n"),
        confirmLabel: `Open ${prNoun}`,
        destructive: false,
      };
    case "edit": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const changes: string[] = [];
      if (action.base) changes.push(`Retarget base branch to ${action.base}.`);
      if (action.body !== undefined && action.body !== null) changes.push("Update pull request description.");
      return {
        title: "Update Pull Request",
        message: [
          `Update ${subject}?`,
          ...changes,
          published,
        ].join("\n\n"),
        confirmLabel: "Update Pull Request",
        destructive: false,
      };
    }
    case "review": {
      const subject = context.pr
        ? `${prefix}${action.number} ${context.pr.title}`
        : `${prefix}${action.number}`;
      const inlineCount = action.comments?.length ?? 0;
      if (inlineCount > 0) {
        const pinned = shortHash(action.head_oid ?? context.pr?.head_oid);
        const lines = [
          `${VERDICT_LABEL[action.verdict]} ${subject}?`,
          `Includes ${inlineCount} inline comment${inlineCount === 1 ? "" : "s"}${pinned ? ` pinned to ${pinned}` : ""}.`,
        ];
        if (action.body.trim()) {
          lines.push(`Review text:\n${action.body.trim()}`);
        }
        lines.push(published);
        return {
          title: action.verdict === "approve" ? `Approve ${prNoun}` : "Publish Review",
          message: lines.join("\n\n"),
          confirmLabel: `Publish to ${forgeName}`,
          destructive: false,
        };
      }
      return {
        title: action.verdict === "approve" ? `Approve ${prNoun}` : "Submit Review",
        message: [
          `${VERDICT_LABEL[action.verdict]} ${subject}?`,
          action.body.trim() ? `Review text:\n${action.body.trim()}` : "No review text.",
          published,
        ].join("\n\n"),
        confirmLabel: action.verdict === "approve" ? "Approve" : "Submit Review",
        destructive: false,
      };
    }
    case "submit_pending_review": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const countLine = `${action.pending_count} pending inline comment${action.pending_count === 1 ? "" : "s"} will be published with this review.`;
      return {
        title: action.verdict === "approve" ? "Submit Pending Approval" : "Submit Pending Review",
        message: [
          `${VERDICT_LABEL[action.verdict]} ${subject}?`,
          countLine,
          action.body.trim() ? `Review summary:\n${action.body.trim()}` : "No summary comment.",
          published,
        ].join("\n\n"),
        confirmLabel: action.verdict === "approve" ? "Approve & Submit" : "Submit Review",
        destructive: false,
      };
    }
    case "discard_pending_review": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const countLine =
        action.pending_count > 0
          ? `This deletes ${action.pending_count} pending draft comment${action.pending_count === 1 ? "" : "s"} on GitHub (${slug}) and cannot be undone.`
          : `This deletes your empty pending review on GitHub (${slug}).`;
      return {
        title: "Discard Pending Review",
        message: [`Discard your pending review on ${subject}?`, countLine].join("\n\n"),
        confirmLabel: "Discard Pending Review",
        destructive: true,
      };
    }
    case "merge": {
      const pr = context.pr;
      const lines = [
        `Merge ${prefix}${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${pr.head_ref} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
        kind === "git_hub"
          ? `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes gh refuse rather than merge commits not shown here.`
          : `Head commit: ${shortHash(action.head_oid)}.`,
      ];
      if (action.delete_branch) {
        lines.push(
          kind === "git_hub"
            ? `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.`
            : `The source branch${pr ? ` ${pr.head_ref}` : ""} will be deleted on ${forgeName} after merge.`,
        );
      }
      lines.push(`${published} A merge cannot be undone from here.`);
      return {
        title: `Merge ${prNoun}`,
        message: lines.join("\n\n"),
        confirmLabel: "Merge",
        destructive: true,
      };
    }
  }
}
