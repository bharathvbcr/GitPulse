import type { VisualCommitRow } from "../canvas/GraphRenderer";

export type PlannerAction = "Pick" | "Edit" | "Squash" | "Fixup" | "Drop" | "Reword" | "Exec";

export type RebaseStepAction =
  | "Pick"
  | "Edit"
  | "Fixup"
  | "Drop"
  | { Squash: string | null }
  | { Reword: string }
  | { Exec: string };

export interface RebaseStep {
  commit_id: string;
  action: RebaseStepAction;
}

/** Wire shape of `cmd_list_rebase_commits`: linear commits in `onto..HEAD`, oldest first. */
export interface RebaseCommitSummary {
  id: string;
  summary: string;
}

/** Mirrors Rust `RebaseOutcome`: whether `git rebase -i` finished or parked in `.git/rebase-merge/`. */
export type RebaseOutcome = "Completed" | "Paused";

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
  /** Custom combined commit message when `action === "Squash"`. */
  squashMessage?: string;
  /** Shell command to run when `action === "Exec"`. */
  command?: string;
}

/**
 * Seeds the interactive rebase plan from newest-first graph commits, reversing
 * them into oldest-first execution order. Uncapped by default; callers may
 * pass an explicit `window` when slicing a preview.
 */
export function seedRebasePlan(
  commits: ReadonlyArray<Pick<VisualCommitRow, "id" | "summary">>,
  window?: number,
): PlannerItem[] {
  const newestFirst = window === undefined ? commits : commits.slice(0, window);
  const oldestFirst = [...newestFirst].reverse();
  return oldestFirst.map((c) => ({ id: c.id, action: "Pick", summary: c.summary }));
}

/**
 * Seeds the interactive rebase plan directly from `cmd_list_rebase_commits`,
 * which already returns every linear commit in `onto..HEAD` oldest-first.
 */
export function seedRebasePlanFromRange(commits: ReadonlyArray<RebaseCommitSummary>): PlannerItem[] {
  return commits.map((c) => ({ id: c.id, action: "Pick", summary: c.summary }));
}

/**
 * Serializes UI planner rows into the wire `RebaseStep[]` expected by
 * `cmd_rebase_interactive`.
 */
export function planToSteps(items: readonly PlannerItem[]): RebaseStep[] {
  return items.map((it) => {
    switch (it.action) {
      case "Reword":
        return { commit_id: it.id, action: { Reword: it.summary } };
      case "Squash": {
        const trimmed = it.squashMessage?.trim() ?? "";
        return { commit_id: it.id, action: { Squash: trimmed.length > 0 ? trimmed : null } };
      }
      case "Exec":
        return { commit_id: "", action: { Exec: (it.command ?? "").trim() } };
      case "Pick":
      case "Edit":
      case "Fixup":
      case "Drop":
        return { commit_id: it.id, action: it.action };
    }
  });
}

/**
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit or exec row is not one. Pick,
 * edit, and reword keep a commit. Exec rows require a non-empty single-line
 * shell command.
 */
export function rebasePlanProblem(
  items: ReadonlyArray<Pick<PlannerItem, "id" | "action"> & { command?: string }>,
): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword" || item.action === "Edit") {
      hasKeptCommit = true;
    } else if ((item.action === "Squash" || item.action === "Fixup") && !hasKeptCommit) {
      return `Can't ${item.action.toLowerCase()} ${item.id.slice(0, 8)}: no kept commit before it to combine into.`;
    } else if (item.action === "Exec") {
      const cmd = item.command ?? "";
      if (cmd.trim().length === 0) {
        return "Exec step requires a non-empty shell command.";
      }
      if (/[\r\n]/.test(cmd)) {
        return "Exec step command must be a single line.";
      }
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
