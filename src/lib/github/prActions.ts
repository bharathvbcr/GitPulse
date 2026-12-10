import type {
  PrAction,
  PrBatchedReviewInput,
  PrThreadAction,
  PullRequestDetail,
  PullRequestReviewThread,
} from "./types";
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
  const label = action.kind === "create" ? `pr create ${action.base}` : `pr ${action.kind} #${action.number}`;
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action });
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
    case "create":
      return {
        title: "Open Pull Request",
        message: [
          `Open ${action.draft ? "a draft" : "a"} pull request from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
          `Title: ${action.title.trim()}`,
          "Waylode does not push: the branch must already be on GitHub, or gh refuses.",
          published,
        ].join("\n\n"),
        confirmLabel: "Open Pull Request",
        destructive: false,
      };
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
  }
}

/** Fetches inline GitHub review threads for a pull request. Read-only. */
export async function fetchPullRequestReviewThreads(
  repoPath: string,
  number: number,
): Promise<PullRequestReviewThread[]> {
  return invoke<PullRequestReviewThread[]>("cmd_github_pr_review_threads", {
    repoPath,
    number,
  });
}

/**
 * Confirmation copy for replying to, resolving, or unresolving an inline
 * GitHub pull request review thread.
 */
export function describePrThreadAction(
  action: PrThreadAction,
  slug: string,
  context: { pr?: PullRequestDetail | null; path?: string; line?: number | null },
): PrActionConfirmation {
  const published = `This is published on GitHub (${slug}) under your account.`;
  const prLabel = context.pr ? `#${context.pr.number} ${context.pr.title}` : "this pull request";
  const location = context.path
    ? context.line
      ? `${context.path}:${context.line}`
      : context.path
    : "the selected thread";

  switch (action.kind) {
    case "reply":
      return {
        title: "Post Thread Reply",
        message: [
          `Reply to review thread on ${location} (${prLabel})?`,
          `Reply text:\n${action.body.trim()}`,
          published,
        ].join("\n\n"),
        confirmLabel: "Post Reply",
        destructive: false,
      };
    case "resolve":
      return {
        title: "Resolve Review Thread",
        message: [
          `Mark the review thread on ${location} (${prLabel}) as resolved?`,
          published,
        ].join("\n\n"),
        confirmLabel: "Resolve Thread",
        destructive: false,
      };
    case "unresolve":
      return {
        title: "Unresolve Review Thread",
        message: [
          `Reopen the review thread on ${location} (${prLabel}) as unresolved?`,
          published,
        ].join("\n\n"),
        confirmLabel: "Unresolve Thread",
        destructive: false,
      };
  }
}

/**
 * Confirms, sends, and journals one inline review thread action (reply,
 * resolve, or unresolve). Resolves `null` when the reviewer cancels.
 */
export async function confirmAndRunPrThreadAction(
  repoPath: string,
  action: PrThreadAction,
  slug: string,
  context: { pr?: PullRequestDetail | null; path?: string; line?: number | null },
): Promise<Guarded<string> | null> {
  const confirmation = describePrThreadAction(action, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const prTag = context.pr ? `#${context.pr.number}` : action.thread_id;
  const label = `pr thread ${action.kind} ${prTag}`;
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_thread_action", { repoPath, action });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-thread-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-thread-${action.kind}`, label, ok: false });
    throw error;
  } finally {
    invalidateGitHubContext(repoPath);
  }
}

/**
 * Confirmation preview for submitting a batched GitHub review pinned to `head_oid`.
 */
export function describeBatchedReview(
  review: PrBatchedReviewInput,
  slug: string,
  context: { pr?: PullRequestDetail | null },
): PrActionConfirmation {
  const published = `This is published on GitHub (${slug}) under your account.`;
  const subject = context.pr ? `#${review.number} ${context.pr.title}` : `#${review.number}`;
  const count = review.comments.length;
  const lines = [
    `${VERDICT_LABEL[review.verdict]} ${subject} with ${count} inline comment${count === 1 ? "" : "s"}?`,
    `Pinned to head commit ${shortHash(review.head_oid)} so stale line positions fail safely if a new commit lands.`,
  ];
  if (review.body.trim()) {
    lines.push(`Review summary:\n${review.body.trim()}`);
  }
  if (count > 0) {
    const preview = review.comments
      .slice(0, 5)
      .map((c) => `• ${c.path}:${c.line} (${c.side}): ${c.body.trim()}`);
    if (count > 5) {
      preview.push(`…and ${count - 5} more comment${count - 5 === 1 ? "" : "s"}`);
    }
    lines.push(`Inline comments:\n${preview.join("\n")}`);
  }
  lines.push(published);
  return {
    title: review.verdict === "approve" ? "Approve Pull Request" : "Submit Review to GitHub",
    message: lines.join("\n\n"),
    confirmLabel: review.verdict === "approve" ? "Approve & Submit" : "Submit Review",
    destructive: false,
  };
}

/**
 * Confirms, submits, and journals a batched GitHub pull request review pinned
 * to `head_oid`. Resolves `null` when the reviewer cancels.
 */
export async function confirmAndSubmitBatchedReview(
  repoPath: string,
  review: PrBatchedReviewInput,
  slug: string,
  context: { pr?: PullRequestDetail | null },
): Promise<Guarded<string> | null> {
  const confirmation = describeBatchedReview(review, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const label = `pr review #${review.number} (${review.verdict}, ${review.comments.length} inline)`;
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_submit_review", { repoPath, review });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: "pr-batched-review", label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: "pr-batched-review", label, ok: false });
    throw error;
  } finally {
    invalidateGitHubContext(repoPath);
  }
}
