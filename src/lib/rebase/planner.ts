import type { VisualCommitRow } from "../canvas/GraphRenderer";
import type { RepoOperation } from "../repos/operation";

export type PlannerAction = "Pick" | "Squash" | "Fixup" | "Drop" | "Reword" | "Edit" | "Exec";

export interface RebaseStep {
  commit_id: string;
  action:
    | "Pick"
    | { Squash: string | null }
    | "Fixup"
    | "Drop"
    | { Reword: string }
    | "Edit"
    | { Exec: string };
}

/** Mirrors the Rust `RebaseOutcomeStatus` under `rename_all = "lowercase"`. */
export type RebaseOutcomeStatus = "completed" | "paused";

/** Wire shape of `cmd_rebase_interactive`'s output payload. */
export interface RebaseOutcome {
  status: RebaseOutcomeStatus;
  operation?: RepoOperation;
}

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
  squashMessage?: string;
}

export interface SquashGroupInfo {
  /** True when this row is the last `Squash` row in its squash group. */
  isGroupTail: boolean;
  /** Number of commits combined in this group (base kept commit + squashes/fixups). */
  commitCount: number;
  /** Default combined message joining the kept commit and squashed commits. */
  defaultMessage: string;
}

/**
 * Computes squash group metadata for a `Squash` row at `index`: finds the
 * nearest kept commit (`Pick`, `Reword`, `Edit`) before it and all consecutive
 * `Squash`/`Fixup` steps folding into that commit (ignoring intervening `Drop`
 * or `Exec` rows).
 */
export function squashGroupInfo(
  items: ReadonlyArray<Pick<PlannerItem, "action" | "summary">>,
  index: number,
): SquashGroupInfo | null {
  const item = items[index];
  if (!item || item.action !== "Squash") return null;

  let baseIdx = -1;
  for (let i = index - 1; i >= 0; i -= 1) {
    const a = items[i]?.action;
    if (a === "Pick" || a === "Reword" || a === "Edit") {
      baseIdx = i;
      break;
    }
  }
  if (baseIdx === -1) return null;

  let lastSquashIdx = index;
  let commitCount = 1;
  const parts: string[] = [];
  const baseSummary = items[baseIdx]?.summary.trim();
  if (baseSummary) parts.push(baseSummary);

  for (let i = baseIdx + 1; i < items.length; i -= -1) {
    const cur = items[i];
    if (!cur) break;
    if (cur.action === "Pick" || cur.action === "Reword" || cur.action === "Edit") {
      break;
    }
    if (cur.action === "Squash") {
      lastSquashIdx = i;
      commitCount += 1;
      const s = cur.summary.trim();
      if (s) parts.push(s);
    } else if (cur.action === "Fixup") {
      commitCount += 1;
    }
  }

  return {
    isGroupTail: lastSquashIdx === index,
    commitCount,
    defaultMessage: parts.join("\n\n"),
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
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit is not one. With only drops
 * ahead of it there is nothing to fold into but the onto commit itself, which
 * git refuses ("cannot 'squash' without a previous commit") and which the
 * backend rejects with the same rule, so the dialog stops it first. Pick,
 * reword, and edit keep a commit; exec commands must be non-empty.
 */
export function rebasePlanProblem(
  items: ReadonlyArray<Pick<PlannerItem, "id" | "action"> & { summary?: string }>,
): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword" || item.action === "Edit") {
      hasKeptCommit = true;
    } else if ((item.action === "Squash" || item.action === "Fixup") && !hasKeptCommit) {
      return `Can't ${item.action.toLowerCase()} ${item.id.slice(0, 8)}: no kept commit before it to combine into.`;
    } else if (item.action === "Exec") {
      const cmd = item.summary ?? "";
      if (cmd.trim().length === 0) {
        return "Exec command cannot be empty.";
      }
      if (/[\r\n\0]/.test(cmd)) {
        return "Exec command must be a single line.";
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
