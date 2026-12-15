import type { InboxPullRequest, PersistedStackLink } from "./types";

export type InboxQueue = "review" | "authored" | "assigned" | "mentions" | "drafts";

export const INBOX_QUEUES: readonly InboxQueue[] = [
  "review",
  "authored",
  "assigned",
  "mentions",
  "drafts",
] as const;

export const INBOX_QUEUE_LABELS: Readonly<Record<InboxQueue, string>> = {
  review: "Needs my review",
  authored: "Authored",
  assigned: "Assigned",
  mentions: "Mentions",
  drafts: "Drafts",
};

export interface InboxStackRow {
  readonly pr: InboxPullRequest;
  readonly stackIndex: number | null;
  readonly stackTotal: number | null;
  readonly isMergedParent: boolean;
  readonly parentSquashed: boolean;
  readonly mergedParentBranch: string | null;
  readonly mergedParentPr: number | null;
  readonly affectedChildCount: number;
}

export interface InboxRepoGroup {
  readonly repoPath: string;
  readonly repoSlug: string;
  readonly stackedCount: number;
  readonly openCount: number;
  readonly rows: readonly InboxStackRow[];
}

function sameLogin(a: string, b: string): boolean {
  return a.trim().length > 0 && a.trim().toLowerCase() === b.trim().toLowerCase();
}

export function isOpenPr(pr: Pick<InboxPullRequest, "state">): boolean {
  return pr.state.trim().toUpperCase() === "OPEN";
}

export function isMergedPr(pr: Pick<InboxPullRequest, "state">): boolean {
  return pr.state.trim().toUpperCase() === "MERGED";
}

/** True when `pr` belongs to personal queue `queue` for `viewerLogin`. */
export function prInInboxQueue(
  pr: InboxPullRequest,
  queue: InboxQueue,
  viewerLogin: string,
): boolean {
  if (!isOpenPr(pr)) return false;
  const me = viewerLogin.trim().toLowerCase();
  switch (queue) {
    case "review":
      if (pr.is_draft) return false;
      if (me && pr.requested_reviewers.some((r) => sameLogin(r, me))) return true;
      if (!me) return pr.requested_reviewers.length > 0 || pr.review_decision === "REVIEW_REQUIRED";
      return false;
    case "authored":
      return me ? sameLogin(pr.author, me) : false;
    case "assigned":
      return me ? pr.assignees.some((a) => sameLogin(a, me)) : pr.assignees.length > 0;
    case "mentions":
      return pr.mentions_me;
    case "drafts":
      return pr.is_draft;
  }
}

/** Counts open pull requests per personal inbox queue. */
export function inboxQueueCounts(
  pullRequests: readonly InboxPullRequest[],
  viewerLogin: string,
): Record<InboxQueue, number> {
  const counts: Record<InboxQueue, number> = {
    review: 0,
    authored: 0,
    assigned: 0,
    mentions: 0,
    drafts: 0,
  };
  for (const pr of pullRequests) {
    for (const queue of INBOX_QUEUES) {
      if (prInInboxQueue(pr, queue, viewerLogin)) {
        counts[queue] += 1;
      }
    }
  }
  return counts;
}

/** Filters pull requests by queue and search query (title, #number, author, branch, repo). */
export function filterInboxPullRequests(
  pullRequests: readonly InboxPullRequest[],
  queue: InboxQueue,
  viewerLogin: string,
  query: string,
): InboxPullRequest[] {
  const needle = query.trim().toLowerCase();
  return pullRequests.filter((pr) => {
    if (!prInInboxQueue(pr, queue, viewerLogin)) return false;
    if (!needle) return true;
    const haystack = `#${pr.number} ${pr.title} @${pr.author} ${pr.head_ref} ${pr.base_ref} ${pr.repo_slug}`.toLowerCase();
    return haystack.includes(needle);
  });
}

/**
 * Groups visible inbox pull requests by repository and reconstructs interactive stack chains
 * using both PR `base_ref -> head_ref` edges and persisted SQLite `stack_links` so that a
 * squash-merged parent stays visible at position `1/N` and highlights its drifted child PRs.
 */
export function buildInboxRepoGroups(
  visiblePrs: readonly InboxPullRequest[],
  allPrs: readonly InboxPullRequest[],
  stackLinks: readonly PersistedStackLink[],
): InboxRepoGroup[] {
  const visibleByRepo = new Map<string, InboxPullRequest[]>();
  for (const pr of visiblePrs) {
    const list = visibleByRepo.get(pr.repo_path) ?? [];
    list.push(pr);
    visibleByRepo.set(pr.repo_path, list);
  }

  const allByRepo = new Map<string, InboxPullRequest[]>();
  for (const pr of allPrs) {
    const list = allByRepo.get(pr.repo_path) ?? [];
    list.push(pr);
    allByRepo.set(pr.repo_path, list);
  }

  const linksByRepo = new Map<string, Map<string, PersistedStackLink>>();
  for (const link of stackLinks) {
    let repoMap = linksByRepo.get(link.repo_path);
    if (!repoMap) {
      repoMap = new Map();
      linksByRepo.set(link.repo_path, repoMap);
    }
    repoMap.set(link.branch, link);
  }

  const groups: InboxRepoGroup[] = [];

  for (const [repoPath, repoVisible] of visibleByRepo.entries()) {
    const repoAll = allByRepo.get(repoPath) ?? repoVisible;
    const repoLinks = linksByRepo.get(repoPath) ?? new Map<string, PersistedStackLink>();
    const prByHead = new Map<string, InboxPullRequest>();
    for (const pr of repoAll) {
      const existing = prByHead.get(pr.head_ref);
      if (!existing || (isOpenPr(pr) && !isOpenPr(existing))) {
        prByHead.set(pr.head_ref, pr);
      }
    }

    const parentOf = (pr: InboxPullRequest): string =>
      repoLinks.get(pr.head_ref)?.parent_branch || pr.base_ref;

    // Build parent -> child edges among PRs in this repo.
    const childrenByHead = new Map<string, InboxPullRequest[]>();
    const visibleNumbers = new Set(repoVisible.map((p) => p.number));
    for (const pr of repoAll) {
      if (!isOpenPr(pr)) continue;
      const parent = parentOf(pr);
      if (prByHead.has(parent)) {
        const list = childrenByHead.get(parent) ?? [];
        list.push(pr);
        childrenByHead.set(parent, list);
      }
    }

    // Find stack roots (PRs that have children in this repo and whose own parent is not another PR).
    const usedNumbers = new Set<number>();
    const stackedRows: InboxStackRow[] = [];

    for (const pr of repoAll) {
      const parent = parentOf(pr);
      const hasChildren = (childrenByHead.get(pr.head_ref)?.length ?? 0) > 0;
      const parentIsPr = prByHead.has(parent);
      if (!hasChildren || parentIsPr) continue;

      // Collect the full chain starting at this root via DFS.
      const chain: InboxPullRequest[] = [];
      const stack: InboxPullRequest[] = [pr];
      const visited = new Set<string>();
      while (stack.length > 0) {
        const cur = stack.shift()!;
        if (visited.has(cur.head_ref)) continue;
        visited.add(cur.head_ref);
        chain.push(cur);
        const kids = (childrenByHead.get(cur.head_ref) ?? []).sort((a, b) => a.number - b.number);
        for (const kid of kids) {
          stack.push(kid);
        }
      }

      // Only include this stack if at least one open PR in the chain is in the visible queue.
      const intersectsVisible = chain.some((item) => visibleNumbers.has(item.number));
      if (!intersectsVisible || chain.length < 2) continue;

      const rootMerged = isMergedPr(chain[0]);
      const openDescendants = chain.slice(1).filter((item) => isOpenPr(item));

      chain.forEach((item, idx) => {
        usedNumbers.add(item.number);
        const pBranch = parentOf(item);
        const parentPr = prByHead.get(pBranch);
        const directParentMerged = Boolean(parentPr && isMergedPr(parentPr));
        const ancestorMerged = rootMerged && idx > 0;
        stackedRows.push({
          pr: item,
          stackIndex: idx + 1,
          stackTotal: chain.length,
          isMergedParent: isMergedPr(item),
          parentSquashed: isOpenPr(item) && (directParentMerged || ancestorMerged),
          mergedParentBranch: rootMerged ? chain[0].head_ref : directParentMerged ? pBranch : null,
          mergedParentPr: rootMerged ? chain[0].number : directParentMerged ? (parentPr?.number ?? null) : null,
          affectedChildCount: rootMerged ? openDescendants.length : directParentMerged ? 1 : 0,
        });
      });
    }

    // Standalone (non-stacked) visible PRs.
    const flatRows: InboxStackRow[] = repoVisible
      .filter((pr) => !usedNumbers.has(pr.number))
      .map((pr) => ({
        pr,
        stackIndex: null,
        stackTotal: null,
        isMergedParent: false,
        parentSquashed: false,
        mergedParentBranch: null,
        mergedParentPr: null,
        affectedChildCount: 0,
      }));

    const rows = [...stackedRows, ...flatRows];
    groups.push({
      repoPath,
      repoSlug: repoVisible[0]?.repo_slug || repoPath,
      stackedCount: stackedRows.length,
      openCount: repoVisible.length,
      rows,
    });
  }

  // Sort repo groups: repos with stacks first, then alphabetically by slug.
  groups.sort((a, b) => {
    if ((b.stackedCount > 0 ? 1 : 0) !== (a.stackedCount > 0 ? 1 : 0)) {
      return (b.stackedCount > 0 ? 1 : 0) - (a.stackedCount > 0 ? 1 : 0);
    }
    return a.repoSlug.localeCompare(b.repoSlug);
  });

  return groups;
}
