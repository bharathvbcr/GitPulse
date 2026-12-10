import type { VisualCommitRow } from "../canvas/GraphRenderer";

export type PlannerAction = "Pick" | "Squash" | "Fixup" | "Drop" | "Reword" | "Edit";

export interface RebaseStep {
  commit_id: string;
  action: "Pick" | "Squash" | "Fixup" | "Drop" | "Edit" | { Reword: string };
}

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
}

export interface RebasePlanCommit {
  id: string;
  summary: string;
  is_merge: boolean;
}

export interface RebasePlanRange {
  commits: RebasePlanCommit[];
  truncated: boolean;
  has_merge_commits: boolean;
  max_commits: number;
}

export type RebaseOutcome =
  | { status: "Completed" }
  | {
      status: "PausedForConflict";
      current_step: number | null;
      total_steps: number | null;
      conflicted_total: number;
    }
  | {
      status: "PausedForEdit";
      current_step: number | null;
      total_steps: number | null;
      stopped_commit: string | null;
    };

export interface RebaseLaunchRequest {
  /** Base commit or branch ref (`onto`) for the interactive rebase. */
  onto: string;
  /** Optional human-readable label for `onto` when it is a raw commit SHA. */
  ontoLabel?: string;
  /** Optional single-commit action to pre-seed once `onto..HEAD` loads. */
  preseed?: {
    commitId: string;
    action: PlannerAction;
  };
}

/**
 * Seeds the interactive rebase plan from the loaded history: newest first in
 * the graph, oldest first in the plan, capped at the modal's window.
 */
export function seedRebasePlan(commits: VisualCommitRow[], window = 12): PlannerItem[] {
  const newestFirst = commits.slice(0, window);
  const oldestFirst = [...newestFirst].reverse();
  return oldestFirst.map((c) => ({ id: c.id, action: "Pick", summary: c.summary }));
}

/**
 * Builds the interactive rebase plan directly from the backend's `onto..HEAD`
 * range (already oldest-first) and applies an optional pre-seeded commit action.
 */
export function seedRebasePlanFromRange(
  commits: ReadonlyArray<Pick<RebasePlanCommit, "id" | "summary">>,
  preseed?: { commitId: string; action: PlannerAction } | null,
): PlannerItem[] {
  return commits.map((c) => ({
    id: c.id,
    action: preseed && c.id === preseed.commitId ? preseed.action : "Pick",
    summary: c.summary,
  }));
}

/**
 * Computes the set of loaded commit IDs reachable from `headCommitId` via
 * commit parent links. Commits in this set are on the current `HEAD` lineage
 * and eligible for interactive rebase entry points.
 */
export function computeHeadLineage(
  commits: ReadonlyArray<Pick<VisualCommitRow, "id" | "parent_ids">>,
  headCommitId: string | null,
): Set<string> {
  const lineage = new Set<string>();
  if (!headCommitId) return lineage;
  const byId = new Map<string, readonly string[]>();
  for (const commit of commits) {
    byId.set(commit.id, commit.parent_ids);
  }
  const stack: string[] = [headCommitId];
  while (stack.length > 0) {
    const id = stack.pop()!;
    if (lineage.has(id)) continue;
    lineage.add(id);
    const parents = byId.get(id);
    if (!parents) continue;
    for (const parent of parents) {
      if (!lineage.has(parent)) {
        stack.push(parent);
      }
    }
  }
  return lineage;
}

export type QuickRebaseAction = "Interactive" | "Reword" | "Edit" | "Squash" | "Fixup" | "Drop";

/**
 * Builds a `RebaseLaunchRequest` for a commit-row context-menu action.
 *
 * - `Interactive`: rebases `row.id..HEAD` onto `row.id` (requires `row.id !== headCommitId`).
 * - `Reword` / `Edit` / `Drop`: rebases `parent..HEAD` with `row.id` pre-seeded.
 * - `Squash` / `Fixup`: rebases `grandparent..HEAD` so `parent` is kept as `Pick`
 *   and `row.id` folds into it.
 */
export function buildQuickRebaseRequest(
  row: Pick<VisualCommitRow, "id" | "summary" | "parent_ids">,
  action: QuickRebaseAction,
  commitsById: ReadonlyMap<string, Pick<VisualCommitRow, "id" | "summary" | "parent_ids">>,
  headCommitId: string | null,
): RebaseLaunchRequest | null {
  if (action === "Interactive") {
    if (!headCommitId || row.id === headCommitId) return null;
    return {
      onto: row.id,
      ontoLabel: `${row.id.slice(0, 8)} — ${row.summary}`,
    };
  }
  const parentId = row.parent_ids[0];
  if (!parentId) return null;
  const parentRow = commitsById.get(parentId);
  if (action === "Squash" || action === "Fixup") {
    const grandparentId = parentRow?.parent_ids[0];
    if (!grandparentId) return null;
    const grandparentRow = commitsById.get(grandparentId);
    return {
      onto: grandparentId,
      ontoLabel: grandparentRow
        ? `${grandparentId.slice(0, 8)} — ${grandparentRow.summary}`
        : grandparentId.slice(0, 8),
      preseed: { commitId: row.id, action },
    };
  }
  return {
    onto: parentId,
    ontoLabel: parentRow
      ? `${parentId.slice(0, 8)} — ${parentRow.summary}`
      : parentId.slice(0, 8),
    preseed: { commitId: row.id, action },
  };
}

/**
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit is not one. With only drops
 * ahead of it there is nothing to fold into but the onto commit itself, which
 * git refuses ("cannot 'squash' without a previous commit") and which the
 * backend rejects with the same rule, so the dialog stops it first. Pick,
 * reword, and edit keep a commit.
 */
export function rebasePlanProblem(items: ReadonlyArray<Pick<PlannerItem, "id" | "action">>): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword" || item.action === "Edit") {
      hasKeptCommit = true;
    } else if ((item.action === "Squash" || item.action === "Fixup") && !hasKeptCommit) {
      return `Can't ${item.action.toLowerCase()} ${item.id.slice(0, 8)}: no kept commit before it to combine into.`;
    }
  }
  return null;
}

/**
 * True only on the closed→open transition. The dialog must seed its plan
 * once per opening; a background refresh (watcher event, filter keystroke)
 * while the dialog is open updates the commit list but must NOT rebuild the
 * user's half-edited plan out from under them.
 */
export function shouldSeed(isOpen: boolean, wasOpen: boolean): boolean {
  return isOpen && !wasOpen;
}

/**
 * Whether the dialog should (re)build its plan right now. Three cases:
 * - opening: always seed;
 * - still pristine (user touched nothing) and the underlying history
 *   changed: follow it, so a dialog opened before the graph loaded or
 *   refreshed by a watcher event shows real commits;
 * - user-edited: never reseed — their edits win over any refresh.
 */
export function shouldReseed(args: {
  isOpen: boolean;
  wasOpen: boolean;
  dirty: boolean;
  currentSignature: string;
  seededSignature: string;
}): boolean {
  if (!args.isOpen) return false;
  if (shouldSeed(args.isOpen, args.wasOpen)) return true;
  return !args.dirty && args.currentSignature !== args.seededSignature;
}

/** Moves an item one slot up (-1) or down (+1) in a rebase plan, returning a new array. */
export function moveRebaseItem<T>(items: readonly T[], index: number, delta: -1 | 1): T[] {
  const target = index + delta;
  if (index < 0 || index >= items.length || target < 0 || target >= items.length) {
    return items as T[];
  }
  const next = [...items];
  const [item] = next.splice(index, 1);
  next.splice(target, 0, item);
  return next;
}
