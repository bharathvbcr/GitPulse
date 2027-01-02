// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { planForcePush } from "../branches/forcePush";
import type { BranchInfo } from "../branches/types";
import type { GitHubContext, PrAction, PullRequestDetail, PullRequestInfo } from "../github/types";
import { pullRequestsByHead } from "../github/pullRequestMatch";
import type { PushDestination } from "../repos/remotes";
import { formatError } from "../ui/formatError";
import type { StackedBranchNode } from "./types";

export type StackPrSyncAction = "create" | "update_base" | "in_sync";

export interface StackPrPlanItem {
  readonly branch: string;
  readonly baseBranch: string;
  readonly depth: number;
  readonly commitCountAhead: number;
  readonly existingPr: PullRequestInfo | null;
  readonly action: StackPrSyncAction;
  readonly needsPush: boolean;
  /**
   * The remote branch a push replaces and how many of its commits the local
   * branch no longer has, as after a restack; null when a plain push is enough.
   */
  readonly rewrites: { readonly remote: string; readonly dropped: number } | null;
  readonly suggestedTitle: string;
}

export interface StackPrPlan {
  readonly rootBranch: string;
  readonly items: readonly StackPrPlanItem[];
}

export const STACK_NAV_START = "<!-- waylode:stack -->";
export const STACK_NAV_END = "<!-- /waylode:stack -->";
export const LEGACY_STACK_NAV_START = "<!-- waylode:stack-nav:start -->";
export const LEGACY_STACK_NAV_END = "<!-- waylode:stack-nav:end -->";

const STACK_NAV_MARKER_PAIRS: readonly (readonly [string, string])[] = [
  [STACK_NAV_START, STACK_NAV_END],
  [LEGACY_STACK_NAV_START, LEGACY_STACK_NAV_END],
];

function findStackNavBlock(
  text: string,
): { start: number; end: number; endMarkerLength: number } | null {
  for (const [startMarker, endMarker] of STACK_NAV_MARKER_PAIRS) {
    const start = text.indexOf(startMarker);
    if (start < 0) continue;
    const end = text.indexOf(endMarker, start + startMarker.length);
    if (end > start) {
      return { start, end, endMarkerLength: endMarker.length };
    }
  }
  return null;
}

function humanizeBranchTitle(branch: string): string {
  const leaf = branch.split("/").pop() ?? branch;
  const spaced = leaf.replace(/[-_]+/g, " ").trim();
  return spaced ? spaced.charAt(0).toUpperCase() + spaced.slice(1) : branch;
}

/**
 * Computes a deterministic ordered branch chain (`base <- b1 <- b2 <- b3`) for
 * `Submit / Sync Stack` from `nodes`, matching existing open PRs and tracking
 * ahead status.
 */
export function planStackPrChain(
  nodes: readonly StackedBranchNode[],
  defaultBranch: string,
  branches: readonly BranchInfo[],
  existingPrs: readonly PullRequestInfo[],
  targetBranch?: string | null,
): StackPrPlan {
  const byName = new Map(nodes.map((n) => [n.branch_name, n]));
  const branchInfoByName = new Map(branches.map((b) => [b.name, b]));
  // A fork's branch of the same name is not this stack's: matched, it would
  // report "in sync" or be retargeted, and leave the branch with no pull request.
  const prByHead = pullRequestsByHead(existingPrs);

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
    const needsPush = !info?.upstream || info.is_gone || info.ahead_count > 0;
    // Asked of the same plan as every other force push, which leaves alone a
    // branch that tracks one of another name (its base, often).
    const forced = needsPush ? planForcePush(info) : null;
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
      rewrites: forced?.ok ? { remote: forced.remote, dropped: info?.behind_count ?? 0 } : null,
      suggestedTitle: existingPr?.title ?? humanizeBranchTitle(node.branch_name),
    };
  });

  return { rootBranch, items };
}

/**
 * What the preview must say about the GitHub read its plan rests on, or null
 * when every open pull request was read. A failed read comes back as a
 * resolved context with an empty list, which plans every branch as "create".
 */
export function stackReadNote(
  context: Pick<GitHubContext, "available" | "error" | "prs_error" | "prs_truncated" | "pull_requests"> | null,
  failure = "",
): string | null {
  const doubt = 'A branch marked "create PR" may already have one.';
  const reason = (context ? context.error || context.prs_error : failure)?.trim().replace(/[.\s]+$/, "");
  if (!context || !context.available || reason) {
    return `Couldn't read this repository's open pull requests${reason ? `: ${reason}` : ""}. ${doubt}`;
  }
  if (context.prs_truncated) {
    return `Only ${context.pull_requests.length} open pull requests were read, and there are more. ${doubt}`;
  }
  return null;
}

/** Builds a Markdown stack navigation table for PR bodies. */
export function buildStackNavigationTable(
  plan: StackPrPlan,
  currentBranch: string,
  prLinksByBranch: ReadonlyMap<string, { number?: number; url?: string }> = new Map(),
): string {
  const lines = [
    STACK_NAV_START,
    `**Stack** (base: \`${plan.rootBranch}\`):`,
    "",
    "| # | Branch | Base | PR |",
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
        ? "_this PR_"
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
  const block = findStackNavBlock(trimmed);
  if (block) {
    const before = trimmed.slice(0, block.start).trimEnd();
    const after = trimmed.slice(block.end + block.endMarkerLength).trimStart();
    return [before, navBlock, after].filter(Boolean).join("\n\n");
  }
  return trimmed ? `${trimmed}\n\n${navBlock}` : navBlock;
}

/** The branches a description's stack table lists, bottom first. */
function listedBranches(body: string): string[] {
  const block = findStackNavBlock(body);
  if (!block) return [];
  const table = body.slice(block.start, block.end);
  // The branch is the first name in backticks of its row; the heading rows have none.
  const rows = table.split("\n").filter((line) => line.startsWith("| "));
  return rows.flatMap((line) => /`([^`]+)`/.exec(line)?.[1] ?? []);
}

/** The pull request `gh pr create` reported, read from the URL it prints; null when it printed none. */
export function createdPullRequest(output: string): { number: number; url: string } | null {
  const match = /https:\/\/\S+\/pull\/(\d+)/.exec(output);
  return match ? { number: Number(match[1]), url: match[0] } : null;
}

/**
 * Brings the stack table in each pull request of `plan` up to date, once every
 * number is known: a pull request opened early in a stack has "_pending_" for
 * the ones above it. Only a description that already holds a table is changed.
 * One too long to have been read whole is left alone, and so is a table that
 * goes past the top of `plan`: a sync from the middle of a stack knows only the
 * branches below it. A pull request that
 * can't be updated does not stop the others.
 */
export async function fillStackTables(
  plan: StackPrPlan,
  created: ReadonlyMap<string, { number: number; url: string }>,
  io: {
    read: (number: number) => Promise<Pick<PullRequestDetail, "body" | "body_truncated">>;
    edit: (action: Extract<PrAction, { kind: "edit" }>) => Promise<unknown>;
  },
): Promise<{ updated: number; failed: string[] }> {
  let updated = 0;
  const failed: string[] = [];
  const branches = new Set(plan.items.map((item) => item.branch));
  for (const item of plan.items) {
    const number = created.get(item.branch)?.number ?? item.existingPr?.number;
    if (!number) continue;
    try {
      const { body, body_truncated } = await io.read(number);
      if (body_truncated || !findStackNavBlock(body)) continue;
      const top = listedBranches(body).at(-1);
      if (top !== undefined && !branches.has(top)) continue;
      const next = upsertStackNavigationBody(body, buildStackNavigationTable(plan, item.branch, created));
      if (next === body.trim()) continue;
      await io.edit({ kind: "edit", number, body: next, expected_body: body });
      updated += 1;
    } catch (error) {
      failed.push(`#${number}: ${formatError(error)}`);
    }
  }
  return { updated, failed };
}

/** Why the plan can't be run with these choices, or null. Asked before anything is pushed. */
export function stackSyncRefusal(plan: StackPrPlan, choices: { push: boolean; force: boolean }): string | null {
  if (!choices.push || choices.force) return null;
  const rewritten = plan.items.filter((item) => item.rewrites).map((item) => item.branch);
  if (rewritten.length === 0) return null;
  return `Nothing was pushed or changed: ${rewritten.join(", ")} no longer contain${rewritten.length === 1 ? "s" : ""} what is on the remote, so only a force push can update ${rewritten.length === 1 ? "it" : "them"}. Turn on the force push, or turn off pushing.`;
}

/**
 * Where each branch of the plan is pushed to, by branch, asked before the
 * first push; the pushes are then held to it. A force push names the remote it rewrites, and is asked about too.
 * `destination` rejects for a branch the host would not push; those refusals are
 * told together, so that one round of settings answers them all.
 */
export async function stackPushDestinations(
  plan: StackPrPlan,
  destination: (branch: string, remote?: string) => Promise<PushDestination>,
): Promise<Map<string, PushDestination>> {
  const destinations = new Map<string, PushDestination>();
  const refused = new Map<string, unknown>();
  for (const { branch, needsPush, rewrites } of plan.items) {
    if (!needsPush) continue;
    try {
      destinations.set(branch, await destination(branch, rewrites?.remote));
    } catch (error) {
      refused.set(formatError(error, "stack"), error);
    }
  }
  if (refused.size === 1) throw [...refused.values()][0];
  if (refused.size > 1) throw new Error([...refused.keys()].join("\n\n"));
  return destinations;
}

/**
 * The pull request a "create" item of the plan opens. `pushedTo` is the remote
 * the sync pushes its branch to; the host then refuses one GitHub can't use.
 */
export function stackCreateAction(
  plan: StackPrPlan,
  item: StackPrPlanItem,
  created: ReadonlyMap<string, { number: number; url: string }>,
  choices: { title?: string; draft: boolean; pushedTo?: string },
): Extract<PrAction, { kind: "create" }> {
  return {
    kind: "create",
    title: (choices.title ?? item.suggestedTitle).trim() || item.branch,
    body: upsertStackNavigationBody("", buildStackNavigationTable(plan, item.branch, created)),
    base: item.baseBranch,
    head: item.branch,
    ...(choices.pushedTo ? { head_remote: choices.pushedTo } : {}),
    draft: choices.draft,
  };
}

/** The edit that moves an item's open pull request to its new base, or null when it stays. */
export function stackRetargetAction(item: StackPrPlanItem): Extract<PrAction, { kind: "edit" }> | null {
  if (item.action !== "update_base" || !item.existingPr) return null;
  return { kind: "edit", number: item.existingPr.number, base: item.baseBranch };
}

/** The confirmation for the plan's force pushes, or null when it has none. */
export function describeStackForcePush(
  plan: StackPrPlan,
): { title: string; message: string; confirmLabel: string; destructive: true } | null {
  const rows = plan.items.flatMap(({ branch, rewrites }) =>
    rewrites
      ? [`${rewrites.remote}/${branch}: ${rewrites.dropped} commit${rewrites.dropped === 1 ? "" : "s"} there will be dropped`]
      : [],
  );
  if (rows.length === 0) return null;
  const count = rows.length === 1 ? "1 branch" : `${rows.length} branches`;
  return {
    title: `Force push ${count}?`,
    message: [
      "This replaces these remote branches with your local ones:",
      rows.join("\n"),
      "Git refuses a push if the remote branch has work you have not fetched and seen (--force-with-lease --force-if-includes).",
    ].join("\n\n"),
    confirmLabel: "Force push and sync",
    destructive: true,
  };
}
