export type PlannerAction = "Pick" | "Squash" | "Fixup" | "Drop" | "Reword" | "Edit" | "Exec";

export interface RebaseCommitEntry {
  id: string;
  summary: string;
}

export interface RebaseStep {
  commit_id: string;
  action:
    | "Pick"
    | "Fixup"
    | "Drop"
    | "Edit"
    | { Squash: string | null }
    | { Reword: string }
    | { Exec: string };
}

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
  /** Original commit subject before user edits, used to distinguish custom squash messages. */
  originalSummary?: string;
}

/**
 * Seeds the interactive rebase plan from the exact `onto..HEAD` range returned
 * oldest-first by `cmd_list_rebase_commits` with no commit cap.
 */
export function seedRebasePlanFromRange(commits: ReadonlyArray<RebaseCommitEntry>): PlannerItem[] {
  return commits.map((c) => ({
    id: c.id,
    action: "Pick",
    summary: c.summary,
    originalSummary: c.summary,
  }));
}

/**
 * Seeds the interactive rebase plan from newest-first history, reversing it to
 * oldest-first. When `window` is omitted, all commits are included without a
 * 12-commit cap.
 */
export function seedRebasePlan(
  commits: ReadonlyArray<Pick<RebaseCommitEntry, "id" | "summary">>,
  window?: number,
): PlannerItem[] {
  const newestFirst = window === undefined ? commits : commits.slice(0, window);
  const oldestFirst = [...newestFirst].reverse();
  return oldestFirst.map((c) => ({
    id: c.id,
    action: "Pick",
    summary: c.summary,
    originalSummary: c.summary,
  }));
}

/**
 * Converts editable UI planner rows into backend `RebaseStep` wire payloads.
 */
export function buildRebaseSteps(items: ReadonlyArray<PlannerItem>): RebaseStep[] {
  return items.map((it) => {
    if (it.action === "Exec") {
      return {
        commit_id: "",
        action: { Exec: it.summary.trim() },
      };
    }
    if (it.action === "Reword") {
      return {
        commit_id: it.id,
        action: { Reword: it.summary },
      };
    }
    if (it.action === "Squash") {
      const trimmed = it.summary.trim();
      const unchanged =
        it.originalSummary !== undefined && trimmed === it.originalSummary.trim();
      const customMessage = trimmed.length > 0 && !unchanged ? it.summary : null;
      return {
        commit_id: it.id,
        action: { Squash: customMessage },
      };
    }
    return {
      commit_id: it.id,
      action: it.action,
    };
  });
}

/**
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit or exec step is not one.
 * Pick, reword, and edit keep a commit. Exec steps must have a non-empty command.
 */
export function rebasePlanProblem(
  items: ReadonlyArray<Pick<PlannerItem, "id" | "action"> & { summary?: string }>,
): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword" || item.action === "Edit") {
      hasKeptCommit = true;
    } else if (item.action === "Exec") {
      if (!item.summary || item.summary.trim().length === 0) {
        return "Exec step command must not be empty.";
      }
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
