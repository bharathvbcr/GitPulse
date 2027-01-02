// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { RepoOperation } from "../repos/operation";

export type PlannerAction = "Pick" | "Squash" | "Fixup" | "FixupAmend" | "Drop" | "Reword" | "Edit";

export interface RebaseRangeCommit {
  id: string;
  summary: string;
}

export interface RebaseStep {
  commit_id: string;
  action: "Pick" | "Squash" | "Fixup" | "FixupAmend" | "Drop" | "Edit" | { Reword: string };
}

/** Mirrors the Rust `RebaseOutcomeStatus` under `rename_all = "lowercase"`. */
export type RebaseOutcomeStatus = "completed" | "paused";

/**
 * Mirrors the Rust `RebaseOutcome`: the `output` of `cmd_rebase_interactive`.
 * A paused rebase is a success of the command; the banner takes over from it.
 */
export interface RebaseOutcome {
  status: RebaseOutcomeStatus;
  operation: RepoOperation | null;
  /** What git said when it stopped for neither a conflict nor an `edit` step. */
  detail: string | null;
}

export interface PlannerItem {
  id: string;
  action: PlannerAction;
  summary: string;
}

/**
 * Seeds the interactive rebase plan from the exact `onto..HEAD` range returned
 * by the backend: already ordered oldest-first, with no artificial row cap.
 */
export function seedRebasePlan(commits: readonly RebaseRangeCommit[]): PlannerItem[] {
  return commits.map((c) => ({ id: c.id, action: "Pick", summary: c.summary }));
}

interface ParsedAutosquashPrefix {
  action: "Fixup" | "FixupAmend" | "Squash";
  /** Candidate target texts from most-stripped (base subject) to immediate remainder. */
  targets: string[];
}

const AUTOSQUASH_PREFIX_RE = /^\s*(fixup|squash|amend)!\s+/i;
const HEX_OID_PREFIX_RE = /^[0-9a-f]{4,40}$/i;

function parseAutosquashPrefix(summary: string): ParsedAutosquashPrefix | null {
  const firstMatch = AUTOSQUASH_PREFIX_RE.exec(summary);
  if (!firstMatch) return null;

  const keyword = firstMatch[1].toLowerCase();
  const action: "Fixup" | "FixupAmend" | "Squash" =
    keyword === "fixup" ? "Fixup" : keyword === "amend" ? "FixupAmend" : "Squash";

  const remainders: string[] = [];
  let rest = summary.slice(firstMatch[0].length);
  while (rest.length > 0) {
    const trimmed = rest.trimStart();
    if (!trimmed) break;
    remainders.push(trimmed);
    const nested = AUTOSQUASH_PREFIX_RE.exec(trimmed);
    if (!nested) break;
    rest = trimmed.slice(nested[0].length);
  }

  if (remainders.length === 0) return null;
  // Prefer the most-stripped target (base subject) first, falling back to
  // intermediate chained remainders if an earlier unmatched prefixed commit is the target.
  remainders.reverse();
  return { action, targets: remainders };
}

function matchesTarget(candidate: PlannerItem, target: string): boolean {
  if (candidate.summary === target || candidate.summary.startsWith(target)) {
    return true;
  }
  if (HEX_OID_PREFIX_RE.test(target) && candidate.id.toLowerCase().startsWith(target.toLowerCase())) {
    return true;
  }
  return false;
}

/**
 * Reorders `fixup!`, `amend!`, and `squash!` commits directly after their
 * matching target commit (and any earlier folded commits for that target) and
 * marks their action as `Fixup`, `FixupAmend`, or `Squash`. Supports chained
 * prefixes (e.g. `fixup! fixup! subject` or `amend! fixup! subject`) and OID
 * prefix targets. Unmatched prefixed commits remain in place as `Pick` so
 * `rebasePlanProblem` stays valid.
 */
export function autosquashRebasePlan(items: readonly PlannerItem[]): PlannerItem[] {
  const roots: PlannerItem[] = [];
  const foldedByRoot = new Map<string, PlannerItem[]>();

  for (const item of items) {
    const parsed = parseAutosquashPrefix(item.summary);
    if (!parsed) {
      roots.push({ ...item });
      continue;
    }

    let matchedRoot: PlannerItem | undefined;
    for (const target of parsed.targets) {
      for (let i = 0; i < roots.length; i++) {
        if (matchesTarget(roots[i], target)) {
          matchedRoot = roots[i];
          break;
        }
      }
      if (matchedRoot) break;
    }

    if (!matchedRoot) {
      roots.push({ ...item, action: "Pick" });
      continue;
    }

    let bucket = foldedByRoot.get(matchedRoot.id);
    if (!bucket) {
      bucket = [];
      foldedByRoot.set(matchedRoot.id, bucket);
    }
    bucket.push({ ...item, action: parsed.action });
  }

  const result: PlannerItem[] = [];
  for (const root of roots) {
    result.push(root);
    const folded = foldedByRoot.get(root.id);
    if (folded) {
      for (const child of folded) {
        result.push(child);
      }
    }
  }

  return result;
}

/**
 * Why a plan cannot run, or null when it can. A squash or fixup folds into the
 * nearest kept commit before it; a dropped commit is not one. With only drops
 * ahead of it there is nothing to fold into but the onto commit itself, which
 * git refuses ("cannot 'squash' without a previous commit") and which the
 * backend rejects with the same rule, so the dialog stops it first. Pick,
 * reword and edit keep a commit.
 */
export function rebasePlanProblem(items: ReadonlyArray<Pick<PlannerItem, "id" | "action">>): string | null {
  let hasKeptCommit = false;
  for (const item of items) {
    if (item.action === "Pick" || item.action === "Reword" || item.action === "Edit") {
      hasKeptCommit = true;
    } else if (
      (item.action === "Squash" || item.action === "Fixup" || item.action === "FixupAmend") &&
      !hasKeptCommit
    ) {
      const verb = item.action === "FixupAmend" ? "fixup" : item.action.toLowerCase();
      return `Can't ${verb} ${item.id.slice(0, 8)}: no kept commit before it to combine into.`;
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
