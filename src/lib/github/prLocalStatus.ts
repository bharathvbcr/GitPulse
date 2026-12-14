/**
 * Pull-request fork origin formatting and local checkout correlation.
 *
 * Cross-repository (fork) pull requests carry a `head_ref` that names a branch
 * in the contributor's repository, not this one (a fork's `main` is never our
 * `main`). Meanwhile, `pr_worktree.rs` always checks out a PR worktree on the
 * local branch `pr/<number>`. These pure helpers format fork refs as
 * `owner:head_ref` and correlate a PR against `$repoStore` without extra `gh`
 * or git calls.
 */

import type { BranchInfo } from "../branches/types";
import type { OpenRepoTab } from "../repos/storeTypes";

/** Minimal PR shape needed to format fork origin. */
export interface PrOriginRef {
  head_ref: string;
  is_cross_repository?: boolean;
  head_owner?: string;
}

/** Minimal PR shape needed to resolve local checkout / worktree state. */
export interface PrLocalLookup extends PrOriginRef {
  number: number;
}

/** Slice of `$repoStore` needed to correlate a PR with local state. */
export interface RepoLocalSlice {
  currentBranch: string | null;
  activeTabId?: string | null;
  currentPath?: string | null;
  branches: readonly Pick<BranchInfo, "name" | "is_remote">[];
  openTabs: readonly Pick<
    OpenRepoTab,
    "id" | "path" | "label" | "family" | "isActive" | "currentBranch"
  >[];
}

export type PrLocalState =
  | {
      kind: "checked_out";
      branch: string;
      label: "checked out";
      tone: "ok";
      title: string;
    }
  | {
      kind: "worktree_open";
      branch: string;
      tabId: string;
      tabLabel: string;
      tabPath: string;
      label: "worktree open";
      tone: "info";
      title: string;
    }
  | {
      kind: "local_branch";
      branch: string;
      isPrWorktreeBranch: boolean;
      label: string;
      tone: "neutral";
      title: string;
    };

/**
 * Tooltip on the `fork` chip explaining why provenance freshness and same-name
 * local branch matching intentionally skip cross-repository pull requests.
 */
export const FORK_CHIP_TOOLTIP =
  "Head branch lives in a fork repository. Provenance freshness and same-name local branch matching skip forks so a contributor's branch is never confused with a local branch of the same name.";

/** Local branch name `pr_worktree.rs` always creates for pull request `#number`. */
export function prWorktreeBranch(number: number): string {
  return `pr/${number}`;
}

/**
 * Formats a PR's head ref for display.
 *
 * Cross-repository PRs render as `owner:head_ref` when `head_owner` is known,
 * and fall back to `head_ref` when the fork owner is missing (e.g. a deleted
 * fork repository) while the `fork` chip still signals cross-repository origin.
 */
export function formatPrHeadRef(pr: PrOriginRef): string {
  if (pr.is_cross_repository === true) {
    const owner = pr.head_owner?.trim() ?? "";
    if (owner.length > 0) {
      return `${owner}:${pr.head_ref}`;
    }
  }
  return pr.head_ref;
}

/**
 * Correlates a pull request with local checkout, open sibling worktree tab,
 * and local branch state from `$repoStore`.
 *
 * Fork pull requests match ONLY the `pr/<number>` worktree branch, never a
 * same-named local branch (so a fork PR from `main` never appears checked out
 * on this repository's `main`).
 */
export function resolvePrLocalState(
  pr: PrLocalLookup,
  repo: RepoLocalSlice,
): PrLocalState | null {
  const prBranch = prWorktreeBranch(pr.number);
  const headRef = pr.head_ref.trim();
  const isFork = pr.is_cross_repository === true;

  const candidates = new Set<string>([prBranch]);
  if (!isFork && headRef.length > 0) {
    candidates.add(headRef);
  }

  // 1. Active checkout in the current tab.
  if (repo.currentBranch && candidates.has(repo.currentBranch)) {
    return {
      kind: "checked_out",
      branch: repo.currentBranch,
      label: "checked out",
      tone: "ok",
      title: `Checked out in this tab on ${repo.currentBranch}`,
    };
  }

  // 2. Open sibling worktree tab in the same repository family.
  const activeTab =
    repo.openTabs.find(
      (t) =>
        t.isActive ||
        (repo.activeTabId != null && t.id === repo.activeTabId) ||
        (repo.currentPath != null && t.path === repo.currentPath),
    ) ?? null;

  if (activeTab?.family) {
    const sibling = repo.openTabs.find(
      (t) =>
        t.id !== activeTab.id &&
        t.family === activeTab.family &&
        t.currentBranch != null &&
        candidates.has(t.currentBranch),
    );
    if (sibling && sibling.currentBranch) {
      return {
        kind: "worktree_open",
        branch: sibling.currentBranch,
        tabId: sibling.id,
        tabLabel: sibling.label,
        tabPath: sibling.path,
        label: "worktree open",
        tone: "info",
        title: `Open in worktree tab "${sibling.label}" on ${sibling.currentBranch}`,
      };
    }
  }

  // 3. Local branch exists (not checked out in the active or an open sibling tab).
  let hasPrBranch = false;
  let hasHeadBranch = false;
  for (const branch of repo.branches) {
    if (branch.is_remote) continue;
    if (branch.name === prBranch) {
      hasPrBranch = true;
    } else if (!isFork && headRef.length > 0 && branch.name === headRef) {
      hasHeadBranch = true;
    }
  }

  if (hasPrBranch) {
    return {
      kind: "local_branch",
      branch: prBranch,
      isPrWorktreeBranch: true,
      label: `local ${prBranch}`,
      tone: "neutral",
      title: `Local PR branch ${prBranch} exists in this repository`,
    };
  }

  if (hasHeadBranch) {
    return {
      kind: "local_branch",
      branch: headRef,
      isPrWorktreeBranch: false,
      label: "local branch",
      tone: "neutral",
      title: `Local branch ${headRef} exists in this repository`,
    };
  }

  return null;
}
