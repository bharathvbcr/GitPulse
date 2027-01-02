// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What became of the branches stacked on one that landed. */

import type { AutoResolvedFile } from "../branches/types";
import type { PostLandRestackMode } from "../tools/externalTools";

export type RestackStatus =
  | "planned"
  | "rewriting"
  | "restacked"
  | "suggested"
  | "skipped"
  | "kept"
  | "refused"
  | "conflict"
  | "failed";

export interface PostLandRestackStep {
  branch: string;
  onto: string;
  fork_point: string;
  old_tip: string;
  new_tip: string | null;
  status: RestackStatus;
  note: string | null;
  /** Every file on `new_tip` that a rule settled. `note` names the first ones. */
  settled?: AutoResolvedFile[];
}

/** One restack, kept so it can be undone. */
export interface RestackRecord {
  id: string;
  created_at_ms: number;
  target_branch: string;
  snapshot_ref: string;
  finished: boolean;
  undone: boolean;
  /** Started with the Restack button, and not after a landing. */
  by_hand: boolean;
  /** An undo was tried last, and a branch had to stay. */
  undo_held: boolean;
  /** What the person has to look at after the undo, though the branches are back. */
  undo_left: string[];
  /** Not finished, and the process that ran it is gone. */
  interrupted: boolean;
  steps: PostLandRestackStep[];
}

export interface MovedBranch {
  branch: string;
  old_tip: string;
  new_tip: string;
  /** Every file on `new_tip` that a rule settled. The note of the restack names the first ones. */
  settled?: AutoResolvedFile[];
}

/** A branch that points into the restacked commits and stays where it is. */
export interface LeftOutBranch {
  branch: string;
  why: string;
}

/** What one restack by hand did. */
export interface StackRestack {
  branch: string;
  onto: string;
  moved: MovedBranch[];
  left_out: LeftOutBranch[];
  /** The {@link RestackRecord} that can undo it, when branches moved. */
  record_id: string | null;
  /** The snapshot that keeps the old commits, when branches moved. */
  backup: string | null;
  /** What did not work out although the branches moved. */
  note: string | null;
}

export interface PlannedMove {
  branch: string;
  old_tip: string;
}

/** What the person agreed to. The backend refuses when any of it is different now. */
export interface AgreedRestack {
  base: string;
  onto_tip: string;
  moves: PlannedMove[];
}

/** What a restack would do. Nothing has changed yet. */
export interface StackRestackPlan {
  branch: string;
  onto: string;
  onto_tip: string;
  base: string;
  moves: PlannedMove[];
  left_out: LeftOutBranch[];
  /** What is lost or stays behind, a sentence each. */
  warnings: string[];
}

/**
 * Characters that show nothing, look like a plain space, or change the order of the
 * text around them. With them one branch name can look like another.
 */
const UNSEEN = /(?! )[\p{Cc}\p{Cf}\p{Z}\p{Default_Ignorable_Code_Point}\u2800]/gu;

/** `text` with every such character written out, except line breaks. */
export function withUnseenShown(text: string): string {
  return text.replace(UNSEEN, (one) => (one === "\n" ? one : `\\u{${one.codePointAt(0)!.toString(16)}}`));
}

/** The first entry for each key. */
function distinct<T>(entries: readonly T[], key: (entry: T) => string): T[] {
  return entries.filter((entry, at) => entries.findIndex((other) => key(other) === key(entry)) === at);
}

/** The branches of `plans` that stay where they are, or null when there are none. */
export function describeStaying(plans: readonly StackRestackPlan[]): string | null {
  return describeLeftOut(distinct(plans.flatMap((plan) => plan.left_out), (left) => left.branch));
}

/** Whether the only branch that moves has no commits of its own, so nothing is rewritten. */
function onlyMovesAlong(plan: StackRestackPlan): boolean {
  return plan.moves.length === 1 && plan.moves[0].old_tip === plan.base;
}

/** The question before branches are rewritten: every branch that moves, and what is lost. */
export function describePlans(plans: readonly StackRestackPlan[]): string {
  const lines = plans
    .filter((plan) => plan.moves.length > 0 && !onlyMovesAlong(plan))
    .map((plan) => `${plan.moves.map((move) => move.branch).join(", ")} onto ${plan.onto}`);
  return [
    lines.length > 0 ? `This rewrites the commits of ${lines.join("; ")}.` : null,
    ...plans
      .filter(onlyMovesAlong)
      .map(
        ({ branch, onto }) =>
          `'${branch}' has nothing of its own and would become the same as '${onto}'. If it is your backup, press Cancel: afterwards it no longer keeps the old version.`,
      ),
    describeStaying(plans),
    ...distinct(plans.flatMap((plan) => plan.warnings), (warning) => warning),
    "None of these branches has been pushed, as far as this clone knows.",
  ]
    .filter((line) => line !== null)
    .map(withUnseenShown)
    .join("\n\n");
}

/** How a restack that a person asked for came out. */
export interface AskedRestack {
  /** What each finished restack did, in order. */
  done: StackRestack[];
  /** The person said no, or the panel moved on to another repository. */
  declined: boolean;
}

/** What {@link askAndRestack} needs from its panel. */
export interface RestackSteps {
  plan: () => Promise<StackRestackPlan[]>;
  /** Asks the person. Only `true` lets anything happen. */
  confirm: (message: string, branches: number) => Promise<boolean>;
  /** Does one plan if it is still what `agreed` says. Throws when it is refused. */
  restack: (plan: StackRestackPlan, agreed: AgreedRestack) => Promise<StackRestack>;
  /** Told after each finished restack. `false` stops before the next one. */
  finished?: (done: StackRestack) => boolean;
}

/**
 * The only way a panel restacks: the backend plans all of it, the person is shown
 * that plan, and then what was shown is done. A plan that is refused throws before
 * the question, so nothing is half-done.
 */
export async function askAndRestack(steps: RestackSteps): Promise<AskedRestack> {
  const plans = await steps.plan();
  const branches = new Set(plans.flatMap((plan) => plan.moves.map((move) => move.branch)));
  if (branches.size > 0 && !(await steps.confirm(describePlans(plans), branches.size))) {
    return { done: [], declined: true };
  }
  const done: StackRestack[] = [];
  for (const plan of plans) {
    // A branch that one of the steps before has moved is where that step put it.
    const moved = done.flatMap((one) => one.moved).find((move) => move.branch === plan.onto);
    const { base, moves } = plan;
    const one = await steps.restack(plan, { base, onto_tip: moved?.new_tip ?? plan.onto_tip, moves });
    done.push(one);
    if (steps.finished && !steps.finished(one)) break;
  }
  return { done, declined: false };
}

/** Which branches moved, or that none had to. */
export function describeMoved(done: StackRestack): string {
  if (done.moved.length === 0) return `${done.branch} is already on ${done.onto}.`;
  return `Restacked ${done.moved.map((m) => m.branch).join(", ")} onto ${done.onto}.`;
}

/**
 * What became of a restack in several steps: what moved, how to take that back, what
 * was not done, and what went wrong. `failure` is the backend's own account of the step
 * after `done`, and says itself whether that one moved anything.
 */
export function describeRestacks(
  plans: readonly StackRestackPlan[],
  done: readonly StackRestack[],
  failure: string | null,
): string {
  const backups = done.flatMap((one) => (one.backup ? [one.backup] : []));
  const rest = plans.slice(done.length + (failure === null ? 0 : 1)).map((plan) => plan.branch);
  return [
    failure,
    ...done.map(describeMoved),
    backups.length > 0
      ? `"Undo restack" in the Worktrees panel puts them back; the old commits are kept in ${backups.join(", ")}.`
      : null,
    ...done.map((one) => one.note),
    rest.length > 0 ? `Still on their old base: ${rest.join(", ")}.` : null,
  ]
    .filter((line) => line !== null)
    .map(withUnseenShown)
    .join(" ");
}

/** What {@link parseProposal} read. */
export interface RestackProposal {
  branch: string;
  onto: string;
  /** The last commit that is not the branch's own, or null to work it out. */
  forkPoint: string | null;
}

/** Two names of 1,024 bytes, which is the longest the backend takes, a commit, and the words. */
const LONGEST_PROPOSAL = 2200;

/** The line an agent hands over: `branch onto target`, with `after commit` or without. */
export function parseProposal(text: string): RestackProposal | null {
  if (text.length > LONGEST_PROPOSAL || text.trim().search(UNSEEN) !== -1) return null;
  const words = text.trim().replace(/^`+|[`.]+$/g, "").split(/\s+/);
  const [branch, onto, target, after, commit] = words;
  if (onto?.toLowerCase() !== "onto" || !branch || !target) return null;
  if (words.length === 3) return { branch, onto: target, forkPoint: null };
  const isCommit = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i.test(commit ?? "");
  if (words.length !== 5 || after.toLowerCase() !== "after" || !isCommit) return null;
  return { branch, onto: target, forkPoint: commit.toLowerCase() };
}

/** The branches left where they were, or null when there are none. */
export function describeLeftOut(leftOut: readonly LeftOutBranch[]): string | null {
  if (leftOut.length === 0) return null;
  return withUnseenShown(`Left where they were: ${leftOut.map((b) => `${b.branch} (${b.why})`).join("; ")}.`);
}

const STATUS_LABEL: Record<RestackStatus, string> = {
  planned: "not done",
  rewriting: "unclear",
  restacked: "restacked",
  suggested: "to restack",
  skipped: "left alone",
  kept: "never restacked",
  refused: "refused by policy",
  conflict: "conflict",
  failed: "failed",
};

export function restackStatusLabel(status: RestackStatus): string {
  return STATUS_LABEL[status];
}

export function restackStatusTone(status: RestackStatus): "ok" | "muted" | "warn" | "danger" {
  if (status === "restacked") return "ok";
  if (status === "suggested" || status === "kept") return "muted";
  return status === "refused" || status === "failed" ? "danger" : "warn";
}

/**
 * Whether `step` can be restacked by hand now. One that belongs on another step
 * has to wait for it, or it would be put onto the old commits.
 */
export function canRestack(step: PostLandRestackStep, steps: readonly PostLandRestackStep[]): boolean {
  if (step.status === "restacked" || step.status === "kept") return false;
  const below = steps.find((other) => other.branch === step.onto);
  return below === undefined || below.status === "restacked";
}

/** `steps` after `branch` was restacked by hand. */
export function withRestacked(steps: readonly PostLandRestackStep[], branch: string): PostLandRestackStep[] {
  return steps.map((step) =>
    step.branch === branch ? { ...step, status: "restacked", new_tip: null, note: null } : step,
  );
}

/** What an undo did, and whether there is something for the person to look at. */
export function describeUndo(record: RestackRecord | null | undefined): { text: string; look: boolean } {
  const did = record?.undone ? "The restack was undone." : "Some branches were not put back; each one says why.";
  const left = record?.undo_left ?? [];
  return { text: [did, ...left].map(withUnseenShown).join(" "), look: !record?.undone || left.length > 0 };
}

/**
 * Whether the record says where a branch went, so that an undo has something to put back.
 * One that an earlier version left in the repository never does.
 */
export function hasNewTip(record: RestackRecord): boolean {
  return record.steps.some((step) => step.new_tip !== null);
}

/**
 * The restacks worth showing on their own: every interrupted one, and the latest that
 * can still be undone, if it is not the one `shownId` already offers. When that one is
 * undone, or an undo of it was held back, the one before it follows: a stack restacked by
 * hand has one for each step.
 */
export function restacksToShow(
  records: readonly RestackRecord[],
  shownId: string | null,
): RestackRecord[] {
  const undoable = records.filter(
    (record) =>
      record.finished &&
      !record.undone &&
      record.steps.some((step) => step.new_tip !== null && step.new_tip !== step.old_tip),
  );
  const next = undoable.findIndex((record) => !record.undo_held);
  const offered = new Set(undoable.slice(0, next === -1 ? undefined : next + 1));
  return records.filter((record) => record.interrupted || (offered.has(record) && record.id !== shownId));
}

export const RESTACK_MODE_EXPLAINED: Record<PostLandRestackMode, string> = {
  off: "Stacked branches are not looked at after a landing.",
  suggest: "Lists the branches stacked on a landed one. Nothing is rewritten until you press Restack.",
  auto:
    "Rewrites the branches stacked on a landed one, without asking each time. Branches that are in use, " +
    "changed, already pushed, or contain a merge or signed commits are left alone, and each restack can be undone.",
};
