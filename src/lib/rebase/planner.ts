export type PlannerAction = "Pick" | "Squash" | "Fixup" | "Drop" | "Reword";

export interface RebaseStep {
  commit_id: string;
  action: "Pick" | "Squash" | "Fixup" | "Drop" | { Reword: string };
}

export interface RebaseRangeCommit {
  id: string;
  summary: string;
}

export interface RebaseRange {
  commits: RebaseRangeCommit[];
  total_count: number;
  max_replay_commits: number;
  exceeds_limit: boolean;
  merge_commit_oid: string | null;
}

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
}

/**
 * Seeds the interactive rebase plan from the backend `onto..HEAD` range.
 * Preserves the full oldest-first execution order without slicing, so the
 * submitted plan covers the exact range `require_plan_covers_range` expects.
 */
export function seedRebasePlan(commits: ReadonlyArray<RebaseRangeCommit>): PlannerItem[] {
  return commits.map((c) => ({ id: c.id, action: "Pick", summary: c.summary }));
}

/**
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit is not one. With only drops
 * ahead of it there is nothing to fold into but the onto commit itself, which
 * git refuses ("cannot 'squash' without a previous commit") and which the
 * backend rejects with the same rule, so the dialog stops it first. Pick and
 * reword keep a commit.
 */
export function rebasePlanProblem(items: ReadonlyArray<Pick<PlannerItem, "id" | "action">>): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword") {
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
