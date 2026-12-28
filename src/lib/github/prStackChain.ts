// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { isForkPr } from "../provenance/pullRequests";
import { isOpenPullRequest } from "./pullRequestMatch";
import type { PullRequestInfo } from "./types";

/** Stack navigation metadata for one pull request belonging to a stacked chain. */
export interface PrStackContext {
  /** Ordered pull requests in this stack (root first, depth-first). */
  readonly chain: readonly PullRequestInfo[];
  /** 1-based position of this pull request within `chain`. */
  readonly position: number;
  /** Total number of pull requests in `chain`. */
  readonly total: number;
  /** Immediate parent PR (whose `head_ref === this.base_ref`), or null for the root PR. */
  readonly parent: PullRequestInfo | null;
  /** Immediate child PRs (whose `base_ref === this.head_ref`). */
  readonly children: readonly PullRequestInfo[];
  /** Base branch beneath the root PR of this stack (e.g. `main`). */
  readonly rootBaseRef: string;
}

/** Precomputed stack lookup across a repository's open pull requests. */
export interface PrStackIndex {
  /** Context for every pull request that belongs to a stack of 2+ PRs. */
  readonly byNumber: ReadonlyMap<number, PrStackContext>;
  /** Root pull requests that have at least one stacked child PR. */
  readonly roots: readonly PullRequestInfo[];
}

/** One row in a stack-grouped pull request list. */
export interface GroupedPullRequestRow {
  readonly pr: PullRequestInfo;
  /** 0 for standalone or stack-root PRs, 1+ for child PRs indented beneath their parent. */
  readonly depth: number;
  /** Immediate visible parent PR number when indented, or null at top level. */
  readonly parentNumber: number | null;
  /** 1-based position inside the visible stack group (1 for standalone PRs). */
  readonly stackPosition: number;
  /** Total visible PRs in this stack group (1 for standalone PRs). */
  readonly stackSize: number;
}

interface StackGraph {
  readonly parentByNumber: ReadonlyMap<number, PullRequestInfo>;
  readonly childrenByNumber: ReadonlyMap<number, readonly PullRequestInfo[]>;
}

/**
 * Builds cycle-free parent/child links among local (non-fork) open pull requests
 * by matching each PR's `base_ref` against another PR's `head_ref`.
 *
 * Cross-repository fork PRs are excluded so a contributor's branch with the same
 * name as a local branch is never mislinked into a stack. Any PR involved in or
 * descending from a `base_ref`/`head_ref` cycle is detached so callers degrade
 * cleanly to flat rows without infinite loops.
 */
function buildStackGraph(prs: readonly PullRequestInfo[]): StackGraph {
  const byHead = new Map<string, PullRequestInfo>();
  const eligible: PullRequestInfo[] = [];
  for (const pr of prs) {
    if (!pr.head_ref || !pr.base_ref || isForkPr(pr) || !isOpenPullRequest(pr)) continue;
    eligible.push(pr);
    if (!byHead.has(pr.head_ref)) byHead.set(pr.head_ref, pr);
  }

  const rawParent = new Map<number, PullRequestInfo>();
  for (const pr of eligible) {
    if (pr.base_ref === pr.head_ref) continue;
    const parent = byHead.get(pr.base_ref);
    if (parent && parent.number !== pr.number) {
      rawParent.set(pr.number, parent);
    }
  }

  // Detect any PR whose ancestor chain loops so cyclic PRs degrade to flat rows.
  const cyclic = new Set<number>();
  for (const pr of eligible) {
    const seen = new Set<number>([pr.number]);
    let cur = rawParent.get(pr.number);
    while (cur) {
      if (seen.has(cur.number)) {
        for (const num of seen) cyclic.add(num);
        break;
      }
      seen.add(cur.number);
      cur = rawParent.get(cur.number);
    }
  }

  const parentByNumber = new Map<number, PullRequestInfo>();
  const childrenByNumber = new Map<number, PullRequestInfo[]>();
  for (const pr of eligible) {
    if (cyclic.has(pr.number)) continue;
    const parent = rawParent.get(pr.number);
    if (!parent || cyclic.has(parent.number)) continue;
    parentByNumber.set(pr.number, parent);
    const list = childrenByNumber.get(parent.number);
    if (list) list.push(pr);
    else childrenByNumber.set(parent.number, [pr]);
  }

  return { parentByNumber, childrenByNumber };
}

/**
 * Indexes stacked pull requests by PR number for O(1) lookup in detail views.
 * Standalone PRs (stack length < 2) are omitted from `byNumber`.
 */
export function buildPrStackIndex(prs: readonly PullRequestInfo[]): PrStackIndex {
  const { parentByNumber, childrenByNumber } = buildStackGraph(prs);
  const byNumber = new Map<number, PrStackContext>();
  const roots: PullRequestInfo[] = [];

  for (const pr of prs) {
    if (parentByNumber.has(pr.number)) continue;
    const directChildren = childrenByNumber.get(pr.number);
    if (!directChildren || directChildren.length === 0) continue;

    roots.push(pr);
    const chain: PullRequestInfo[] = [];
    const visited = new Set<number>();
    const visit = (node: PullRequestInfo) => {
      if (visited.has(node.number)) return;
      visited.add(node.number);
      chain.push(node);
      for (const child of childrenByNumber.get(node.number) ?? []) {
        visit(child);
      }
    };
    visit(pr);

    const total = chain.length;
    const rootBaseRef = pr.base_ref;
    for (let index = 0; index < chain.length; index += 1) {
      const node = chain[index];
      byNumber.set(node.number, {
        chain,
        position: index + 1,
        total,
        parent: parentByNumber.get(node.number) ?? null,
        children: childrenByNumber.get(node.number) ?? [],
        rootBaseRef,
      });
    }
  }

  return { byNumber, roots };
}

/**
 * Orders and indents `prs` into parent-child stack groups while preserving the
 * relative order of root and standalone PRs (respecting active sort and filters).
 *
 * When a parent PR is absent from `prs` (for example, hidden by a filter or
 * truncated pagination), its visible child degrades cleanly to a top-level row.
 */
export function groupPullRequestsByStack(
  prs: readonly PullRequestInfo[],
): readonly GroupedPullRequestRow[] {
  if (prs.length === 0) return [];
  const { parentByNumber, childrenByNumber } = buildStackGraph(prs);
  const rows: GroupedPullRequestRow[] = [];
  const emitted = new Set<number>();

  for (const pr of prs) {
    if (emitted.has(pr.number) || parentByNumber.has(pr.number)) continue;

    const subtree: { pr: PullRequestInfo; depth: number; parentNumber: number | null }[] = [];
    const visit = (node: PullRequestInfo, depth: number, parentNumber: number | null) => {
      if (emitted.has(node.number)) return;
      emitted.add(node.number);
      subtree.push({ pr: node, depth, parentNumber });
      for (const child of childrenByNumber.get(node.number) ?? []) {
        visit(child, depth + 1, node.number);
      }
    };
    visit(pr, 0, null);

    const stackSize = subtree.length;
    for (let i = 0; i < subtree.length; i += 1) {
      const entry = subtree[i];
      rows.push({
        pr: entry.pr,
        depth: entry.depth,
        parentNumber: entry.parentNumber,
        stackPosition: i + 1,
        stackSize,
      });
    }
  }

  // Defensive fallback: ensure no input PR is ever dropped.
  for (const pr of prs) {
    if (!emitted.has(pr.number)) {
      rows.push({ pr, depth: 0, parentNumber: null, stackPosition: 1, stackSize: 1 });
    }
  }

  return rows;
}
