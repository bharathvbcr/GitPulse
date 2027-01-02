// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { changePage, explainRefusal } from "./manviRefusal";
import type { GitHubWriteTarget, PrAction, PrReviewComment, PrReviewCommentSide, PullRequestDetail } from "./types";
import type { ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
import { shortHash } from "../format";
import { isForkPr, prHeadLabel } from "../provenance/pullRequests";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import type { PushDestination } from "../repos/remotes";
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
  repository: string,
  number: number,
): Promise<Guarded<PrWorktreeOpened>> {
  const result = await invoke<Guarded<PrWorktreeOpened>>("cmd_github_open_pr_worktree", {
    repoPath,
    number,
    cowCaches: true,
    runHooks: false,
    repository,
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
  repository: string,
  number: number,
): Promise<Guarded<string>> {
  const result = await invoke<Guarded<string>>("cmd_github_checkout_pr", {
    repoPath,
    number,
    repository,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export { withVerdict };

/** Every action others can see, so every one the person is asked about. */
export type PublishedPrAction = Exclude<PrAction, { kind: "set_file_viewed" }>;

export interface PrActionContext {
  /** The detail the reader looked at, for a review or merge. */
  pr?: PullRequestDetail | null;
  headBranch?: string | null;
  /** For a create: the branch as GitHub's compare page names it, when that is known. */
  compareHead?: string | null;
  /**
   * For a create from a branch that tracks no existing remote branch: where it is
   * pushed, which the confirmation names, and the push, once the person has
   * confirmed. `push` resolves false when it did not happen, which its owner
   * says, and then no pull request is opened.
   */
  publish?: { to: PushDestination; push: () => Promise<boolean> };
}

/**
 * Where a push of `branch` goes when no remote is named; rejects when no one
 * remote is the answer. With `unconfirmed` it also rejects when the host would
 * refuse that push until a person has confirmed the destination. With `remote`
 * it asks about the push that names that remote, as a force push does.
 */
export function readPushDestination(
  repoPath: string,
  branch: string,
  unconfirmed = false,
  remote?: string,
): Promise<PushDestination> {
  return invoke<PushDestination>("cmd_push_destination", { repoPath, branch, unconfirmed, remote });
}

/**
 * One repository as the host names it: `owner/repo` on github.com, else
 * `host/owner/repo`. A pull-request action passes the one on screen.
 */
export function repositoryRef(host: string, owner: string, repo: string): string {
  return host && host.toLowerCase() !== "github.com" ? `${host}/${owner}/${repo}` : `${owner}/${repo}`;
}

/** Where a write from this checkout goes; rejects when that cannot be read. */
export function readWriteTarget(repoPath: string): Promise<GitHubWriteTarget> {
  return invoke<GitHubWriteTarget>("cmd_github_write_target", { repoPath });
}

/**
 * What to say beside a button or in its confirmation: the repository, when it
 * is not the one `origin` points at. Empty otherwise.
 */
export function elsewhereNotice(target: GitHubWriteTarget | null | undefined): string {
  return target?.apart_from_origin ? `This goes to ${target.repository}, not to origin.` : "";
}

/**
 * Sets the reader's own viewed mark on one file, through the same gate as any
 * pull-request action. Only they see it, so it is not confirmed.
 */
export async function setPullRequestFileViewed(
  repoPath: string,
  repository: string,
  number: number,
  pullRequestId: string,
  path: string,
  viewed: boolean,
): Promise<void> {
  const action: PrAction = { kind: "set_file_viewed", number, pull_request_id: pullRequestId, path, viewed };
  const label = `pr ${viewed ? "mark" : "unmark"} viewed #${number} ${path}`;
  try {
    const result = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action, repository });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: false });
    throw explainRefusal(error, changePage(repository, action));
  }
}

/**
 * Asks the host whether this pull request may be opened, and sends nothing.
 * Rejects with the refusal. Asked before its branch is pushed: a refusal after
 * the push would leave the branch published. In a stack, `base` says where the
 * base branch is pushed in the same go, and whether it is one of the stack's: it
 * has to be in `repository` too. An edit is asked about for its new base alone.
 */
export async function checkPullRequestCreate(
  repoPath: string,
  repository: string,
  action: Extract<PrAction, { kind: "create" | "edit" }>,
  base: { remote?: string; inStack?: boolean } = {},
): Promise<void> {
  await invoke<void>("cmd_github_pr_create_check", {
    repoPath,
    action,
    repository,
    baseRemote: base.remote,
    baseInStack: base.inStack ?? false,
  });
}

/**
 * Confirms, sends and journals one published pull-request action — the only way
 * the panel sends one. Resolves `null` when the person cancels; a refusal or a
 * gh failure rejects with gh's own message. `repository` is the one on screen:
 * the confirmation names it, and the host refuses to send anywhere else.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: PublishedPrAction,
  repository: string,
  context: PrActionContext,
): Promise<Guarded<string> | null> {
  const confirmation = describePrAction(action, repository, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const label = action.kind === "create" ? `pr create ${action.base}` : `pr ${action.kind} #${action.number}`;
  try {
    if (action.kind === "create" && context.publish) {
      // Only after the yes: that dialog is where the person agreed to the push.
      await checkPullRequestCreate(repoPath, repository, action);
      if (!(await context.publish.push())) return null;
    }
    const result = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action, repository });
    harnessStore.recordVerdict(result.policy, repoPath);
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: true });
    return result;
  } catch (error) {
    harnessStore.recordAction({ repoPath, kind: `pr-${action.kind}`, label, ok: false });
    throw explainRefusal(error, changePage(repository, action.kind === "create" ? { ...action, head: context.compareHead } : action));
  } finally {
    // Merged, closed or created: every reader of the shared GitHub context
    // (Work, the GitHub panel, the MANVI panel) must see it, not a read taken
    // before the action.
    invalidateGitHubContext(repoPath);
  }
}

/**
 * The edit that turns `before` into what the form holds, or `null` when it
 * changes nothing or would leave no title or base. A description that was cut
 * for display is never sent back: saving it would drop the rest.
 */
export function pullRequestEdit(
  before: Pick<PullRequestDetail, "number" | "title" | "base_ref" | "body" | "body_truncated">,
  form: { title: string; base: string; body: string },
): Extract<PrAction, { kind: "edit" }> | null {
  const title = form.title.trim();
  const base = form.base.trim();
  if (!title || !base) return null;
  // A text field turns `\r\n` into `\n`; that alone is not an edit.
  const lines = (text: string) => text.replaceAll("\r\n", "\n");
  const bodyChanged = !before.body_truncated && lines(form.body) !== lines(before.body);
  // Lines nobody touched keep the endings GitHub has for them.
  const body = before.body.includes("\r\n") ? lines(form.body).replaceAll("\n", "\r\n") : form.body;
  if (title === before.title.trim() && base === before.base_ref && !bodyChanged) return null;
  return {
    kind: "edit",
    number: before.number,
    ...(title !== before.title.trim() ? { title } : {}),
    ...(base !== before.base_ref ? { base } : {}),
    ...(bodyChanged ? { body, expected_body: before.body } : {}),
  };
}

/** "Couldn't <verb> <object>" for an action that did not go through. */
export function prActionFailure(action: PublishedPrAction): { verb: string; object: string } {
  switch (action.kind) {
    case "create":
      return { verb: "open", object: "the pull request" };
    case "review":
      return { verb: "submit", object: "the review" };
    case "merge":
      return { verb: "merge", object: `#${action.number}` };
    case "comment":
      return { verb: "post", object: "the comment" };
    case "toggle_checklist_item":
      return { verb: "update", object: "the checklist" };
    case "reply_thread":
      return { verb: "reply to", object: "the review thread" };
    case "resolve_thread":
      return { verb: action.resolved ? "resolve" : "unresolve", object: "the review thread" };
    case "ready":
      return action.undo
        ? { verb: "convert", object: `#${action.number} to a draft` }
        : { verb: "mark", object: `#${action.number} ready for review` };
    case "edit":
      return { verb: "edit", object: `#${action.number}` };
    case "close":
      return { verb: "close", object: `#${action.number}` };
    case "reopen":
      return { verb: "reopen", object: `#${action.number}` };
    case "update_branch":
      return { verb: "update", object: `the branch of #${action.number}` };
    case "enable_auto_merge":
      return { verb: "enable auto-merge on", object: `#${action.number}` };
    case "disable_auto_merge":
      return { verb: "disable auto-merge on", object: `#${action.number}` };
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
 * Maps Waylode's local diff side (`old`, `new`, `ctx`) to the IPC
 * `PrReviewCommentSide` (`left` for deletions, `right` for additions and
 * context lines), which the backend serializes as `LEFT` / `RIGHT` for GitHub.
 */
export function mapReviewCommentSide(side: ReviewCommentSide): PrReviewCommentSide {
  return side === "old" ? "left" : "right";
}

/**
 * Converts locally anchored `ReviewComment` records into GitHub Pull Request
 * Reviews API inline comment payloads. Multi-line ranges populate `start_line`
 * and `start_side` alongside `line` and `side`; single-line comments omit them
 * because GitHub rejects `start_line === line`.
 */
export function mapReviewCommentsToGitHub(
  comments: readonly ReviewComment[],
): PrReviewComment[] {
  return comments.map((comment) => {
    const side = mapReviewCommentSide(comment.side);
    const base: PrReviewComment = {
      path: comment.filePath,
      line: comment.endLine,
      side,
      body: comment.note,
    };
    if (comment.endLine > comment.startLine) {
      return {
        ...base,
        start_line: comment.startLine,
        start_side: side,
      };
    }
    return base;
  });
}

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
  action: PublishedPrAction,
  slug: string,
  context: PrActionContext,
): PrActionConfirmation {
  const published = `This is published on GitHub (${slug}) under your account.`;
  switch (action.kind) {
    case "create": {
      const headName = action.head?.trim() || context.headBranch || "the current branch";
      const pushTo = context.publish?.to;
      const lines = [
        `Open ${action.draft ? "a draft" : "a"} pull request from ${headName} into ${action.base}?`,
        `Title: ${action.title.trim()}`,
      ];
      if (action.reviewers?.length) lines.push(`Reviewers: ${action.reviewers.join(", ")}`);
      if (action.labels?.length) lines.push(`Labels: ${action.labels.join(", ")}`);
      if (action.assignees?.length) lines.push(`Assignees: ${action.assignees.join(", ")}`);
      lines.push(
        pushTo
          ? `${headName} does not track an existing remote branch, so Waylode first pushes it to ${pushTo.remote} (${pushTo.url}).`
          : "Waylode does not push: the branch must already be on GitHub, or gh refuses.",
      );
      lines.push(published);
      return {
        title: "Open Pull Request",
        message: lines.join("\n\n"),
        confirmLabel: pushTo ? "Push and Open Pull Request" : "Open Pull Request",
        destructive: false,
      };
    }
    case "review": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const inlineCount = action.comments?.length ?? 0;
      const commitOid = action.commit_id ?? context.pr?.head_oid ?? "";
      const lines = [`${VERDICT_LABEL[action.verdict]} ${subject}?`];
      if (inlineCount > 0) {
        const pinned = commitOid ? ` pinned to ${shortHash(commitOid)}` : "";
        lines.push(
          `Includes ${inlineCount} inline comment${inlineCount === 1 ? "" : "s"}${pinned}.`,
        );
      }
      if (action.verdict === "approve" && commitOid) {
        lines.push(`Approves commit ${shortHash(commitOid)}. If the head has moved past it, nothing is approved.`);
      }
      lines.push(
        action.body.trim()
          ? `Review text:\n${action.body.trim()}`
          : inlineCount > 0
            ? "No summary text."
            : "No review text.",
      );
      lines.push(published);
      return {
        title: action.verdict === "approve" ? "Approve Pull Request" : "Submit Review",
        message: lines.join("\n\n"),
        confirmLabel: action.verdict === "approve" ? "Approve" : "Submit Review",
        destructive: false,
      };
    }
    case "merge": {
      const pr = context.pr;
      const lines = [
        `Merge #${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${prHeadLabel(pr)} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
        `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes gh refuse rather than merge commits not shown here.`,
      ];
      if (action.delete_branch) {
        lines.push(
          pr && isForkPr(pr)
            ? `The branch ${prHeadLabel(pr)} is in a fork, so it is not deleted.`
            : `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.`,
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
    case "comment": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: "Post Pull Request Comment",
        message: [
          `Post a comment on ${subject}?`,
          `Comment text:\n${action.body.trim()}`,
          published,
        ].join("\n\n"),
        confirmLabel: "Post Comment",
        destructive: false,
      };
    }
    case "toggle_checklist_item": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const verb = action.expected_checked ? "Uncheck" : "Check off";
      const item = action.item_label.trim() ? `"${action.item_label.trim()}"` : `checklist item #${action.item_index + 1}`;
      return {
        title: "Update Pull Request Checklist",
        message: [
          `${verb} ${item} in ${subject}?`,
          "Waylode re-fetches the pull request description first and refuses to save if it changed on GitHub.",
          published,
        ].join("\n\n"),
        confirmLabel: action.expected_checked ? "Uncheck Item" : "Check Off Item",
        destructive: false,
      };
    }
    case "reply_thread": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: "Reply to Review Thread",
        message: [
          `Post a reply in a review thread on ${subject}?`,
          `Reply text:\n${action.body.trim()}`,
          published,
        ].join("\n\n"),
        confirmLabel: "Post Reply",
        destructive: false,
      };
    }
    case "resolve_thread": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const verb = action.resolved ? "Resolve" : "Unresolve";
      return {
        title: `${verb} Review Thread`,
        message: [`${verb} this review thread on ${subject}?`, published].join("\n\n"),
        confirmLabel: verb,
        destructive: false,
      };
    }
    case "ready": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: action.undo ? "Convert to Draft" : "Mark Ready for Review",
        message: [
          action.undo ? `Convert ${subject} back to a draft?` : `Mark ${subject} ready for review?`,
          action.undo ? "It can't be merged until it is marked ready again." : "GitHub then asks any code owners to review it.",
          published,
        ].join("\n\n"),
        confirmLabel: action.undo ? "Convert to Draft" : "Mark Ready",
        destructive: false,
      };
    }
    case "edit": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      const lines = [`Save these changes to ${subject}?`];
      if (action.title !== undefined) lines.push(`New title: ${action.title.trim()}`);
      if (action.base !== undefined) {
        lines.push(`Base branch: ${context.pr ? `${context.pr.base_ref} → ` : ""}${action.base}`);
      }
      if (action.body !== undefined) {
        lines.push(
          action.body.trim() ? "The description is replaced with your text." : "The description is removed.",
          "Waylode reads the description again first and refuses to save if it changed on GitHub.",
        );
      }
      lines.push(published);
      return { title: "Edit Pull Request", message: lines.join("\n\n"), confirmLabel: "Save Changes", destructive: false };
    }
    case "close": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: "Close Pull Request",
        message: [
          `Close ${subject} without merging it?`,
          `The branch${context.pr ? ` ${prHeadLabel(context.pr)}` : ""} is kept, and the pull request can be reopened.`,
          published,
        ].join("\n\n"),
        confirmLabel: "Close Pull Request",
        destructive: true,
      };
    }
    case "reopen": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: "Reopen Pull Request",
        message: [`Reopen ${subject}?`, published].join("\n\n"),
        confirmLabel: "Reopen",
        destructive: false,
      };
    }
    case "update_branch": {
      const pr = context.pr;
      const head = pr ? prHeadLabel(pr) : `the branch of #${action.number}`;
      const base = pr ? pr.base_ref : "its base branch";
      return {
        title: action.rebase ? "Rebase Pull Request Branch" : "Update Pull Request Branch",
        message: [
          action.rebase
            ? `Rebase ${head} onto ${base} on GitHub? This rewrites the commits of ${head}.`
            : `Merge ${base} into ${head} on GitHub?`,
          "Local copies of the branch are not changed: pull before you commit to it again.",
          published,
        ].join("\n\n"),
        confirmLabel: action.rebase ? "Rebase Branch" : "Update Branch",
        destructive: action.rebase === true,
      };
    }
    case "enable_auto_merge": {
      const pr = context.pr;
      return {
        title: "Enable Auto-Merge",
        message: [
          `Enable auto-merge on #${action.number}${pr ? ` ${pr.title} from ${prHeadLabel(pr)} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
          "GitHub then merges it by itself once the base branch's requirements are met. If they are met already, it may merge right away.",
          `Turned on only if its head is still ${shortHash(action.head_oid)}. Commits pushed later are merged with it.`,
          "Waylode does not delete the branch.",
          `${published} A merge cannot be undone from here.`,
        ].join("\n\n"),
        confirmLabel: "Enable Auto-Merge",
        destructive: true,
      };
    }
    case "disable_auto_merge": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
      return {
        title: "Disable Auto-Merge",
        message: [`Disable auto-merge on ${subject}?`, published].join("\n\n"),
        confirmLabel: "Disable Auto-Merge",
        destructive: false,
      };
    }
  }
}
