import type { BranchInfo, StaleBranchInfo } from "../branches/types";
import type { PullRequestInfo } from "../github/types";
import { descendantsOf, type RestackStep } from "./tree";
import type { StackedBranchNode } from "./types";

export type StackPrSyncAction = "create" | "update_base" | "in_sync";
export type StackPushMode = "none" | "push" | "force_with_lease";

export interface StackPrPlanItem {
  readonly branch: string;
  readonly baseBranch: string;
  readonly depth: number;
  readonly commitCountAhead: number;
  readonly existingPr: PullRequestInfo | null;
  readonly action: StackPrSyncAction;
  readonly needsPush: boolean;
  readonly pushMode: StackPushMode;
  readonly suggestedTitle: string;
}

export interface StackPrPlan {
  readonly rootBranch: string;
  readonly items: readonly StackPrPlanItem[];
}

export interface PostMergeRetargetItem {
  readonly branch: string;
  readonly prNumber: number;
  readonly fromBase: string;
  readonly toBase: string;
}

export interface PostMergeSyncPlan {
  readonly defaultBranch: string;
  readonly mergedBranches: readonly string[];
  readonly restackSteps: readonly RestackStep[];
  readonly retargetPrs: readonly PostMergeRetargetItem[];
}

export const STACK_NAV_START = "<!-- waylode:stack-nav:start -->";
export const STACK_NAV_END = "<!-- waylode:stack-nav:end -->";

/**
 * Classifies how a stacked branch should be pushed before PR creation/sync.
 *
 * A branch that still tracks its upstream (`!is_gone`) and has both ahead and
 * behind commits has diverged (e.g. after `cmd_restack` rewrote commits), so
 * it requires `--force-with-lease --force-if-includes` (`force: true` in
 * `repoStore.push`).
 */
export function classifyBranchPushMode(info: BranchInfo | undefined): StackPushMode {
  if (!info || !info.upstream || info.is_gone) return "push";
  if (info.ahead_count > 0 && info.behind_count > 0) return "force_with_lease";
  if (info.ahead_count > 0) return "push";
  return "none";
}

function humanizeBranchTitle(branch: string): string {
  const leaf = branch.split("/").pop() ?? branch;
  const spaced = leaf.replace(/[-_]+/g, " ").trim();
  return spaced ? spaced.charAt(0).toUpperCase() + spaced.slice(1) : branch;
}

/**
 * Computes a deterministic ordered branch chain (`base <- b1 <- b2 <- b3`) for
 * `Submit / Sync Stack` from `nodes`, matching existing open PRs and tracking
 * ahead/diverged push mode.
 */
export function planStackPrChain(
  nodes: readonly StackedBranchNode[],
  defaultBranch: string,
  branches: readonly BranchInfo[],
  existingPrs: readonly PullRequestInfo[],
  targetBranch?: string | null,
): StackPrPlan {
  const byName = new Map(nodes.map((n) => [n.branch_name, n]));
  const branchInfoByName = new Map(
    branches.filter((b) => !b.is_remote).map((b) => [b.name, b]),
  );
  const prByHead = new Map(
    existingPrs
      .filter((pr) => pr.state.toUpperCase() === "OPEN")
      .map((pr) => [pr.head_ref, pr]),
  );

  // Determine the ordered chain from root downward.
  const orderedNodes: StackedBranchNode[] = [];
  if (targetBranch && byName.has(targetBranch)) {
    const chain: StackedBranchNode[] = [];
    const seen = new Set<string>();
    let cur: StackedBranchNode | undefined = byName.get(targetBranch);
    while (cur && !seen.has(cur.branch_name)) {
      seen.add(cur.branch_name);
      if (cur.parent_branch_name !== null || cur.branch_name !== defaultBranch) {
        chain.push(cur);
      }
      cur = cur.parent_branch_name ? byName.get(cur.parent_branch_name) : undefined;
    }
    chain.reverse();
    orderedNodes.push(...chain);
  } else {
    // Topological BFS from roots so parent branches always precede children.
    const roots = nodes.filter((n) => !n.parent_branch_name || !byName.has(n.parent_branch_name));
    const visited = new Set<string>();
    const queue = [...roots];
    while (queue.length > 0) {
      const node = queue.shift()!;
      if (visited.has(node.branch_name)) continue;
      visited.add(node.branch_name);
      if (node.parent_branch_name !== null || node.branch_name !== defaultBranch) {
        orderedNodes.push(node);
      }
      for (const childName of node.child_branch_names) {
        const child = byName.get(childName);
        if (child && !visited.has(child.branch_name)) queue.push(child);
      }
    }
  }

  const rootBranch =
    orderedNodes[0]?.parent_branch_name || defaultBranch || "main";

  const items: StackPrPlanItem[] = orderedNodes.map((node, index) => {
    const baseBranch = node.parent_branch_name || rootBranch;
    const existingPr = prByHead.get(node.branch_name) ?? null;
    const info = branchInfoByName.get(node.branch_name);
    const pushMode = classifyBranchPushMode(info);
    const needsPush = pushMode !== "none";
    const action: StackPrSyncAction = !existingPr
      ? "create"
      : existingPr.base_ref !== baseBranch
        ? "update_base"
        : "in_sync";
    return {
      branch: node.branch_name,
      baseBranch,
      depth: index + 1,
      commitCountAhead: node.commit_count_ahead_of_parent,
      existingPr,
      action,
      needsPush,
      pushMode,
      suggestedTitle: existingPr?.title ?? humanizeBranchTitle(node.branch_name),
    };
  });

  return { rootBranch, items };
}

/** Builds a Markdown stack navigation table for PR/MR bodies. */
export function buildStackNavigationTable(
  plan: StackPrPlan,
  currentBranch: string,
  prLinksByBranch: ReadonlyMap<string, { number?: number; url?: string }> = new Map(),
  prLabel: string = "PR",
): string {
  const lines = [
    STACK_NAV_START,
    `**Stack** (base: \`${plan.rootBranch}\`):`,
    "",
    `| # | Branch | Base | ${prLabel} |`,
    "| --- | --- | --- | --- |",
  ];
  for (const item of plan.items) {
    const marker = item.branch === currentBranch ? "**→** " : "";
    const linked = prLinksByBranch.get(item.branch) ?? item.existingPr ?? undefined;
    const prCell = linked?.number
      ? linked.url
        ? `[#${linked.number}](${linked.url})`
        : `#${linked.number}`
      : item.branch === currentBranch
        ? `_this ${prLabel}_`
        : "_pending_";
    lines.push(
      `| ${item.depth} | ${marker}\`${item.branch}\` | \`${item.baseBranch}\` | ${prCell} |`,
    );
  }
  lines.push(STACK_NAV_END);
  return lines.join("\n");
}

/** Inserts or updates the stack navigation block inside an existing PR description. */
export function upsertStackNavigationBody(existingBody: string, navBlock: string): string {
  const trimmed = existingBody.trim();
  const startIdx = trimmed.indexOf(STACK_NAV_START);
  const endIdx = trimmed.indexOf(STACK_NAV_END);
  if (startIdx >= 0 && endIdx > startIdx) {
    const before = trimmed.slice(0, startIdx).trimEnd();
    const after = trimmed.slice(endIdx + STACK_NAV_END.length).trimStart();
    return [before, navBlock, after].filter(Boolean).join("\n\n");
  }
  return trimmed ? `${trimmed}\n\n${navBlock}` : navBlock;
}

/**
 * Plans a post-merge stack sync after one or more stacked branches have merged
 * on the forge:
 * 1. Detects merged local stack branches via deadbranch scan (`is_merged` /
 *    `merged_by_tree`), ancestry (`commits_ahead_of_base === 0 &&
 *    commits_behind_base > 0`), or gone upstream with no open PR.
 * 2. Builds an ordered `RestackStep[]` cascade that replays surviving children
 *    onto the updated base ref (`rebaseOntoRef`) using their merged parent's
 *    tip as `forkPoint`, then cascades descendants above them.
 * 3. Identifies open PRs/MRs on surviving children whose base still points to a
 *    merged branch so they can be retargeted to `defaultBranch`.
 */
export function planPostMergeSync(
  nodes: readonly StackedBranchNode[],
  defaultBranch: string,
  branches: readonly BranchInfo[],
  staleBranches: readonly StaleBranchInfo[],
  openPrs: readonly PullRequestInfo[],
  options: { rebaseOntoRef?: string; openPrsKnown?: boolean } = {},
): PostMergeSyncPlan {
  const byName = new Map(nodes.map((n) => [n.branch_name, n]));
  const localBranches = new Map(
    branches.filter((b) => !b.is_remote).map((b) => [b.name, b]),
  );
  const staleByName = new Map(
    staleBranches.filter((b) => !b.is_remote).map((b) => [b.short_name || b.name, b]),
  );
  const openPrByHead = new Map(
    openPrs
      .filter((pr) => pr.state.toUpperCase() === "OPEN")
      .map((pr) => [pr.head_ref, pr]),
  );

  const mergedSet = new Set<string>();
  const mergedBranches: string[] = [];
  for (const node of nodes) {
    if (node.branch_name === defaultBranch || node.parent_branch_name === null) continue;
    const stale = staleByName.get(node.branch_name);
    const info = localBranches.get(node.branch_name);
    const ancestryMerged = Boolean(
      info && info.commits_ahead_of_base === 0 && info.commits_behind_base > 0,
    );
    const scanMerged = Boolean(stale && (stale.is_merged || stale.merged_by_tree));
    const goneWithoutOpenPr = Boolean(
      info?.is_gone && options.openPrsKnown && !openPrByHead.has(node.branch_name),
    );
    if (scanMerged || ancestryMerged || goneWithoutOpenPr) {
      mergedSet.add(node.branch_name);
      mergedBranches.push(node.branch_name);
    }
  }

  const rebaseTarget = options.rebaseOntoRef || defaultBranch;
  const restackSteps: RestackStep[] = [];
  const scheduled = new Set<string>();
  const retargetPrs: PostMergeRetargetItem[] = [];

  for (const node of nodes) {
    if (mergedSet.has(node.branch_name)) continue;
    const parentName = node.parent_branch_name;
    if (!parentName || !mergedSet.has(parentName)) continue;

    const mergedParent = byName.get(parentName);
    if (!scheduled.has(node.branch_name)) {
      scheduled.add(node.branch_name);
      restackSteps.push({
        branch: node.branch_name,
        onto: rebaseTarget,
        forkPoint: mergedParent?.tip_commit_id ?? null,
      });
    }

    const openPr = openPrByHead.get(node.branch_name);
    if (openPr && openPr.base_ref !== defaultBranch) {
      retargetPrs.push({
        branch: node.branch_name,
        prNumber: openPr.number,
        fromBase: openPr.base_ref,
        toBase: defaultBranch,
      });
    }

    for (const desc of descendantsOf(nodes, node.branch_name)) {
      if (mergedSet.has(desc.branch_name) || scheduled.has(desc.branch_name)) continue;
      const descParent = desc.parent_branch_name
        ? byName.get(desc.parent_branch_name)
        : undefined;
      if (!descParent) continue;
      scheduled.add(desc.branch_name);
      restackSteps.push({
        branch: desc.branch_name,
        onto: descParent.branch_name,
        forkPoint: descParent.tip_commit_id,
      });
    }
  }

  return {
    defaultBranch,
    mergedBranches,
    restackSteps,
    retargetPrs,
  };
}
