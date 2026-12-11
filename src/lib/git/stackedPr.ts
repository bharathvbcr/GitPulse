/**
 * Stacked PR calculation, deterministic Markdown stack table generation (`<!-- waylode:stack -->`),
 * `--force-with-lease` push planning, and parent-merge retargeting.
 * Mirrors `src-tauri/src/engine/stacked_pr.rs`.
 */
import { invoke } from "../ipc/invoke";

export const STACK_MARKER_START = "<!-- waylode:stack -->";
export const STACK_MARKER_END = "<!-- /waylode:stack -->";

export type StackPrState = "not_created" | "draft" | "open" | "merged" | "closed";

export interface StackBranchEntry {
  branch: string;
  parent_branch: string;
  tip_oid: string;
  commits_ahead: number;
  pr_number: number | null;
  pr_url: string | null;
  pr_state: StackPrState;
  title: string;
}

export interface ForceLeasePushStep {
  remote: string;
  branch: string;
  expected_remote_oid: string | null;
  git_args: string[];
}

export interface StackRetargetAction {
  pr_number: number | null;
  branch: string;
  old_base: string;
  new_base: string;
  reason: string;
}

export interface BranchStackPlan {
  base_branch: string;
  tip_branch: string;
  remote: string;
  entries: StackBranchEntry[];
  push_plan: ForceLeasePushStep[];
  markdown_table: string;
}

function sanitizeCell(value: string): string {
  return value.replaceAll("|", "\\|").replace(/[\r\n]+/g, " ");
}

function stateBadge(state: StackPrState): string {
  switch (state) {
    case "not_created":
      return "pending";
    case "draft":
      return "draft";
    case "open":
      return "open";
    case "merged":
      return "merged";
    case "closed":
      return "closed";
  }
}

/** Chains `parent_branch` sequentially from `baseBranch` across ordered entries (base -> tip). */
export function chainStackBases(
  baseBranch: string,
  entries: readonly StackBranchEntry[],
): StackBranchEntry[] {
  let parent = baseBranch;
  return entries.map((entry) => {
    const chained: StackBranchEntry = { ...entry, parent_branch: parent };
    parent = entry.branch;
    return chained;
  });
}

/** Renders a deterministic Markdown stack table wrapped in `<!-- waylode:stack -->` markers. */
export function renderStackMarkdownTable(
  entries: readonly StackBranchEntry[],
  currentBranch?: string | null,
): string {
  if (entries.length === 0) {
    return `${STACK_MARKER_START}\n_Empty stack_\n${STACK_MARKER_END}`;
  }

  const lines: string[] = [
    STACK_MARKER_START,
    "### Stacked Pull Requests",
    "",
    "| # | Branch | Base | PR | Status |",
    "| --- | --- | --- | --- | --- |",
  ];

  const total = entries.length;
  for (let i = 0; i < total; i += 1) {
    const entry = entries[i];
    const isCurrent = Boolean(currentBranch && currentBranch === entry.branch);
    const branchCell = isCurrent
      ? `→ **\`${sanitizeCell(entry.branch)}\`**`
      : `\`${sanitizeCell(entry.branch)}\``;
    const prCell =
      entry.pr_number !== null && entry.pr_url
        ? `[#${entry.pr_number}](${entry.pr_url})`
        : entry.pr_number !== null
          ? `#${entry.pr_number}`
          : "—";
    lines.push(
      `| ${i + 1}/${total} | ${branchCell} | \`${sanitizeCell(entry.parent_branch)}\` | ${prCell} | ${stateBadge(entry.pr_state)} |`,
    );
  }

  lines.push(STACK_MARKER_END);
  return lines.join("\n");
}

/** Idempotently replaces or appends the Waylode stack table inside a PR body. */
export function upsertStackTableInBody(existingBody: string, renderedTable: string): string {
  const start = existingBody.indexOf(STACK_MARKER_START);
  if (start >= 0) {
    const end = existingBody.indexOf(STACK_MARKER_END, start);
    if (end >= 0) {
      return (
        existingBody.slice(0, start) +
        renderedTable +
        existingBody.slice(end + STACK_MARKER_END.length)
      );
    }
  }
  const trimmed = existingBody.trimEnd();
  return trimmed ? `${trimmed}\n\n${renderedTable}\n` : renderedTable;
}

/** Builds safe `--force-with-lease` push commands (never bare `--force`). */
export function buildForceWithLeasePushPlan(
  remote: string,
  entries: readonly StackBranchEntry[],
  remoteOids: Readonly<Record<string, string>> = {},
): ForceLeasePushStep[] {
  return entries.map((entry) => {
    const expected = remoteOids[entry.branch] ?? null;
    const leaseFlag = expected
      ? `--force-with-lease=refs/heads/${entry.branch}:${expected}`
      : `--force-with-lease=refs/heads/${entry.branch}:`;
    return {
      remote,
      branch: entry.branch,
      expected_remote_oid: expected,
      git_args: [
        "push",
        leaseFlag,
        "--set-upstream",
        remote,
        `refs/heads/${entry.branch}:refs/heads/${entry.branch}`,
      ],
    };
  });
}

/** Computes child PR retargeting actions when `mergedBranch` merges into its parent. */
export function planRetargetOnParentMerge(
  entries: readonly StackBranchEntry[],
  mergedBranch: string,
  stackRootBase: string,
): StackRetargetAction[] {
  const merged = entries.find((e) => e.branch === mergedBranch);
  const newBase = merged?.parent_branch ?? stackRootBase;

  return entries
    .filter(
      (entry) =>
        entry.branch !== mergedBranch &&
        entry.parent_branch === mergedBranch &&
        entry.pr_state !== "merged" &&
        entry.pr_state !== "closed",
    )
    .map((entry) => ({
      pr_number: entry.pr_number,
      branch: entry.branch,
      old_base: entry.parent_branch,
      new_base: newBase,
      reason: `Parent branch '${mergedBranch}' merged into '${newBase}'`,
    }));
}

export function computeBranchStack(
  repoPath: string,
  baseBranch: string,
  tipBranch: string,
  remote = "origin",
): Promise<BranchStackPlan> {
  return invoke<BranchStackPlan>("cmd_compute_branch_stack", {
    repoPath,
    baseBranch,
    tipBranch,
    remote,
  });
}
