import type { PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestInfo } from "../github/types";
import { shortHash } from "../format";
import { forgeKindLabel, forgePrNoun, type ForgeKind, type ForgeRepoRef } from "./client";

export interface ForgeConfirmDialogSpec {
  title: string;
  message: string;
  confirmLabel: string;
  destructive: boolean;
}

/** Formats a forge PR/MR identifier (`!42` for GitLab, `#12` for Bitbucket/GitHub). */
export function formatForgePrNumber(kind: ForgeKind, number: number): string {
  return kind === "git_lab" ? `!${number}` : `#${number}`;
}

/**
 * Returns true only when an active local repository is open, its detected remote
 * is a non-GitHub forge, and the drawer's current target matches that remote.
 */
export function forgeTargetMatchesLocalRepo(
  currentRepoPath: string | null | undefined,
  discovered: ForgeRepoRef | null | undefined,
  target: ForgeRepoRef | null | undefined,
): boolean {
  if (!currentRepoPath?.trim() || !discovered || !target) return false;
  if (target.kind === "git_hub") return false;
  return (
    discovered.kind === target.kind &&
    discovered.host.trim().toLowerCase() === target.host.trim().toLowerCase() &&
    discovered.full_path.trim().toLowerCase() === target.full_path.trim().toLowerCase()
  );
}

/** Filters MR/PR items by number, title, source/base branch, or author. */
export function filterForgePullRequests(
  prs: readonly PullRequestInfo[],
  query: string,
): PullRequestInfo[] {
  const clean = query.trim().toLowerCase();
  if (!clean) return [...prs];
  const numeric = clean.replace(/^[!#]/, "");
  return prs.filter((pr) => {
    if (numeric && String(pr.number) === numeric) return true;
    return (
      pr.title.toLowerCase().includes(clean) ||
      pr.head_ref.toLowerCase().includes(clean) ||
      pr.base_ref.toLowerCase().includes(clean) ||
      (pr.head_owner ?? "").toLowerCase().includes(clean)
    );
  });
}

const VERDICT_LABEL: Record<PrReviewVerdict, string> = {
  approve: "Approve",
  request_changes: "Request changes on",
  comment: "Comment on",
};

const MERGE_METHOD_LABEL: Record<PrMergeMethod, string> = {
  merge: "a merge commit",
  squash: "one squashed commit",
  rebase: "fast-forward / rebased commits",
};

/** Builds the `askConfirm` dialog copy for a GitLab or Bitbucket review action. */
export function describeForgeReviewConfirmation(
  repo: ForgeRepoRef,
  prNumber: number,
  verdict: PrReviewVerdict,
  body: string,
  detail: PullRequestDetail | null,
): ForgeConfirmDialogSpec {
  const forgeName = forgeKindLabel(repo.kind);
  const noun = forgePrNoun(repo.kind);
  const refTag = formatForgePrNumber(repo.kind, prNumber);
  const subject = detail ? `${refTag} ${detail.title}` : refTag;
  const trimmed = body.trim();
  const title =
    verdict === "approve"
      ? `Approve ${noun}`
      : verdict === "request_changes"
        ? `Request Changes on ${noun}`
        : `Comment on ${noun}`;
  return {
    title,
    message: [
      `${VERDICT_LABEL[verdict]} ${subject}?`,
      trimmed ? `Review text:\n${trimmed}` : "No review text.",
      `This is published on ${forgeName} (${repo.full_path} on ${repo.host}) using your configured token.`,
    ].join("\n\n"),
    confirmLabel: verdict === "approve" ? "Approve" : verdict === "request_changes" ? "Request changes" : "Post comment",
    destructive: false,
  };
}

/** Builds the destructive `askConfirm` dialog copy for a SHA-pinned GitLab or Bitbucket merge. */
export function describeForgeMergeConfirmation(
  repo: ForgeRepoRef,
  detail: PullRequestDetail,
  method: PrMergeMethod,
  deleteBranch: boolean,
): ForgeConfirmDialogSpec {
  const forgeName = forgeKindLabel(repo.kind);
  const noun = forgePrNoun(repo.kind);
  const refTag = formatForgePrNumber(repo.kind, detail.number);
  const lines = [
    `Merge ${refTag} ${detail.title} from ${detail.head_ref} into ${detail.base_ref} as ${MERGE_METHOD_LABEL[method]}?`,
    `Pinned to head commit ${shortHash(detail.head_oid)} — if a newer commit was pushed, the merge will be refused.`,
  ];
  if (deleteBranch) {
    lines.push(`The source branch ${detail.head_ref} will also be deleted on ${forgeName}.`);
  }
  lines.push(`This is published on ${forgeName} (${repo.full_path} on ${repo.host}). A merge cannot be undone from here.`);
  return {
    title: `Merge ${noun}`,
    message: lines.join("\n\n"),
    confirmLabel: "Merge",
    destructive: true,
  };
}
