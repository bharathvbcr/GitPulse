import type { PullRequestDetail } from "./types";

export type PrCompletionStage =
  | "merged"
  | "closed"
  | "draft"
  | "behind"
  | "auto_merge"
  | "clean"
  | "conflicting"
  | "blocked";

export type PrCompletionActionKind =
  | "ready"
  | "convert_to_draft"
  | "update_branch"
  | "enable_auto_merge"
  | "disable_auto_merge"
  | "merge"
  | "close"
  | "reopen";

export interface PrCompletionPlan {
  stage: PrCompletionStage;
  statusLabel: string;
  tone: "ok" | "warn" | "danger" | "neutral" | "accent";
  summary: string;
  primaryAction: PrCompletionActionKind | null;
  secondaryActions: PrCompletionActionKind[];
}

export const PR_COMPLETION_ACTION_LABELS: Readonly<Record<PrCompletionActionKind, string>> = {
  ready: "Ready for review…",
  convert_to_draft: "Convert to draft…",
  update_branch: "Update branch…",
  enable_auto_merge: "Enable auto-merge…",
  disable_auto_merge: "Disable auto-merge…",
  merge: "Merge…",
  close: "Close PR…",
  reopen: "Reopen PR…",
};

type PrCompletionInput = Pick<
  PullRequestDetail,
  "state" | "is_draft" | "merge_state" | "ci_status" | "auto_merge"
> & {
  mergeable?: string;
};

function ciIsPending(ci: string): boolean {
  return (
    ci === "pending" ||
    ci === "in_progress" ||
    ci === "queued" ||
    ci === "waiting" ||
    ci === "requested"
  );
}

function ciIsFailing(ci: string): boolean {
  return ci === "failure" || ci === "failing" || ci === "error" || ci === "timed_out" || ci === "cancelled";
}

/**
 * Derives the single recommended next step and grouped secondary lifecycle
 * actions for a pull request from its state, draft flag, merge state, CI
 * status, and auto-merge status.
 */
export function derivePrCompletionPlan(detail: PrCompletionInput): PrCompletionPlan {
  const state = detail.state.trim().toUpperCase();
  const mergeState = detail.merge_state.trim().toUpperCase();
  const ci = detail.ci_status.trim().toLowerCase();
  const mergeable = (detail.mergeable ?? "").trim().toUpperCase();
  const autoMerge = Boolean(detail.auto_merge);

  if (state === "MERGED") {
    return {
      stage: "merged",
      statusLabel: "Merged",
      tone: "ok",
      summary: "This pull request has been merged.",
      primaryAction: null,
      secondaryActions: [],
    };
  }

  if (state === "CLOSED") {
    return {
      stage: "closed",
      statusLabel: "Closed",
      tone: "neutral",
      summary: "This pull request is closed. Reopen it to resume review or merge.",
      primaryAction: "reopen",
      secondaryActions: [],
    };
  }

  if (detail.is_draft) {
    return {
      stage: "draft",
      statusLabel: "Draft",
      tone: "neutral",
      summary: "Mark this draft ready for review before merging or enabling auto-merge.",
      primaryAction: "ready",
      secondaryActions: ["close"],
    };
  }

  if (mergeState === "DIRTY" || mergeable === "CONFLICTING") {
    return {
      stage: "conflicting",
      statusLabel: "Merge conflicts",
      tone: "danger",
      summary: "Resolve merge conflicts locally before merging.",
      primaryAction: null,
      secondaryActions: autoMerge
        ? ["disable_auto_merge", "convert_to_draft", "close"]
        : ["convert_to_draft", "close"],
    };
  }

  if (mergeState === "BEHIND") {
    return {
      stage: "behind",
      statusLabel: "Behind base",
      tone: "warn",
      summary: "This branch is behind its base branch. Update it to bring it current before merging.",
      primaryAction: "update_branch",
      secondaryActions: autoMerge
        ? ["disable_auto_merge", "convert_to_draft", "close"]
        : ["enable_auto_merge", "convert_to_draft", "close"],
    };
  }

  if (autoMerge) {
    return {
      stage: "auto_merge",
      statusLabel: "Auto-merge enabled",
      tone: "accent",
      summary: "GitHub will merge this pull request automatically once all requirements pass.",
      primaryAction: "disable_auto_merge",
      secondaryActions: ["convert_to_draft", "close"],
    };
  }

  const pending = ciIsPending(ci);
  const failing = ciIsFailing(ci);
  const clean =
    (mergeState === "CLEAN" || mergeState === "HAS_HOOKS" || (mergeState === "" && mergeable === "MERGEABLE")) &&
    !pending &&
    !failing;

  if (clean) {
    return {
      stage: "clean",
      statusLabel: "Ready to merge",
      tone: "ok",
      summary: "Branch and checks are clean. Ready to merge.",
      primaryAction: "merge",
      secondaryActions: ["enable_auto_merge", "convert_to_draft", "close"],
    };
  }

  const statusLabel = pending
    ? "Checks running"
    : failing
      ? "Checks failing"
      : mergeState === "UNSTABLE"
        ? "Checks unstable"
        : "Blocked";

  const summary = pending
    ? "Checks are still running. Enable auto-merge to land automatically once they pass."
    : failing
      ? "Checks are failing. Enable auto-merge once fixed, or convert back to draft."
      : "Waiting on required reviews or branch protection rules. Enable auto-merge to land once unblocked.";

  return {
    stage: "blocked",
    statusLabel,
    tone: failing ? "danger" : "warn",
    summary,
    primaryAction: "enable_auto_merge",
    secondaryActions: ["convert_to_draft", "close"],
  };
}
