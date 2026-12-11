import type { PrAction, PullRequestDetail } from "./types";
import { shortHash } from "../format";
import { invoke } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { askConfirm } from "../stores/modalStore";
import { harnessStore, verdictLabel, type Guarded, type PolicyVerdict } from "../stores/harnessStore";
import { worktreeSetupNotices, type WorktreeCreated } from "../branches/types";
import {
  checkoutForgePullRequest,
  createForgePullRequest,
  forgeKindLabel,
  forgePrNoun,
  mergeForgePullRequest,
  reviewForgePullRequest,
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

/** Non-GitHub forge REST actions bypass the MANVI `gh` policy gate. */
const UNCHECKED_FORGE_VERDICT: PolicyVerdict = {
  status: "unchecked",
  checked: false,
  target: "",
  rule: "",
  severity: "",
  reason: "",
  demoted: "",
  grant_id: "",
  granted_by: "",
  widened: "",
  degraded: [],
  task_id: "",
  detail: "",
  detail_code: "",
};

/**
 * Checks the pull request out in the open checkout. Records the gate verdict
 * once. Callers must not record it again.
 */
export async function checkoutPullRequestInPlace(
  repoPath: string,
  number: number,
  forgeOptions?: { forgeRef?: ForgeRepoRef | null; headRef?: string | null },
): Promise<Guarded<string>> {
  const forgeRef = forgeOptions?.forgeRef;
  if (forgeRef && forgeRef.kind !== "git_hub") {
    const headRef = forgeOptions?.headRef?.trim() ?? "";
    const output = await checkoutForgePullRequest(repoPath, forgeRef, headRef);
    return { policy: UNCHECKED_FORGE_VERDICT, output };
  }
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
 * forge/gh failure rejects with its own message.
 */
export async function confirmAndRunPrAction(
  repoPath: string,
  action: PrAction,
  slug: string,
  context: { pr?: PullRequestDetail | null; headBranch?: string | null; forgeRef?: ForgeRepoRef | null },
): Promise<Guarded<string> | null> {
  const confirmation = describePrAction(action, slug, context);
  const confirmed = await askConfirm(confirmation);
  if (!confirmed) return null;
  const label = action.kind === "create" ? `pr create ${action.base}` : `pr ${action.kind} #${action.number}`;
  const forgeRef = context.forgeRef;
  try {
    let result: Guarded<string>;
    if (forgeRef && forgeRef.kind !== "git_hub") {
      let output: string;
      switch (action.kind) {
        case "create": {
          const created = await createForgePullRequest(forgeRef, {
            title: action.title,
            body: action.body,
            head: context.headBranch ?? "",
            base: action.base,
            draft: action.draft,
          });
          const noun = forgePrNoun(forgeRef.kind);
          const prefix = forgeRef.kind === "git_lab" ? "!" : "#";
          output = `Opened ${noun.toLowerCase()} ${prefix}${created.number}${created.title ? ` ${created.title}` : ""}.`;
          break;
        }
        case "review":
          output = await reviewForgePullRequest(forgeRef, action.number, action.verdict, action.body);
          break;
        case "merge":
          output = await mergeForgePullRequest(forgeRef, action.number, {
            method: action.method,
            deleteBranch: action.delete_branch,
            headOid: action.head_oid,
          });
          break;
      }
      result = { policy: UNCHECKED_FORGE_VERDICT, output };
    } else {
      result = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action });
      harnessStore.recordVerdict(result.policy, repoPath);
    }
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
  context: { pr?: PullRequestDetail | null; headBranch?: string | null; forgeRef?: ForgeRepoRef | null },
): PrActionConfirmation {
  const forgeRef = context.forgeRef;
  const isNonGitHub = !!forgeRef && forgeRef.kind !== "git_hub";
  const hostLabel = isNonGitHub ? forgeKindLabel(forgeRef.kind) : "GitHub";
  const noun = isNonGitHub ? forgePrNoun(forgeRef.kind) : "Pull Request";
  const nounLower = noun.toLowerCase();
  const published = `This is published on ${hostLabel} (${slug}) under your account.`;
  switch (action.kind) {
    case "create":
      return {
        title: `Open ${noun}`,
        message: [
          `Open ${action.draft ? "a draft" : "a"} ${nounLower} from ${context.headBranch ?? "the current branch"} into ${action.base}?`,
          `Title: ${action.title.trim()}`,
          isNonGitHub
            ? `Waylode does not push: the branch must already be on ${hostLabel}, or the API will reject it.`
            : "Waylode does not push: the branch must already be on GitHub, or gh refuses.",
          published,
        ].join("\n\n"),
        confirmLabel: `Open ${noun}`,
        destructive: false,
      };
    case "review": {
      const subject = context.pr ? `#${action.number} ${context.pr.title}` : `#${action.number}`;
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
        `Merge #${action.number}${pr ? ` ${pr.title}` : ""}${pr ? ` from ${pr.head_ref} into ${pr.base_ref}` : ""} as ${METHOD_LABEL[action.method]}?`,
      ];
      if (!isNonGitHub) {
        lines.push(
          `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes gh refuse rather than merge commits not shown here.`,
        );
      } else if (forgeRef.kind === "git_lab" && action.head_oid) {
        lines.push(
          `Only if its head is still ${shortHash(action.head_oid)} — a newer push makes GitLab refuse rather than merge commits not shown here.`,
        );
      }
      if (action.delete_branch) {
        lines.push(
          isNonGitHub
            ? `The source branch${pr ? ` ${pr.head_ref}` : ""} will be deleted on ${hostLabel} after merge.`
            : `The branch${pr ? ` ${pr.head_ref}` : ""} is then deleted on GitHub and locally; if you have it checked out, gh switches you to the base branch.`,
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
