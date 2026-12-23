// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What became of the branches stacked on one that landed. */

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
}

/** One automatic restack, kept so it can be undone. */
export interface RestackRecord {
  id: string;
  created_at_ms: number;
  target_branch: string;
  snapshot_ref: string;
  finished: boolean;
  undone: boolean;
  /** Not finished, and the process that ran it is gone. */
  interrupted: boolean;
  steps: PostLandRestackStep[];
}

export interface MovedBranch {
  branch: string;
  old_tip: string;
  new_tip: string;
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
}

export interface PlannedMove {
  branch: string;
  old_tip: string;
}

/** One restack to ask about. Without `fork_point`, the backend works it out. */
export interface RestackRequest {
  branch: string;
  onto: string;
  fork_point: string | null;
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

/** The first entry for each key. */
function distinct<T>(entries: readonly T[], key: (entry: T) => string): T[] {
  return entries.filter((entry, at) => entries.findIndex((other) => key(other) === key(entry)) === at);
}

/** The question before branches are rewritten: every branch that moves, and what is lost. */
export function describePlans(plans: readonly StackRestackPlan[]): string {
  const lines = plans
    .filter((plan) => plan.moves.length > 0)
    .map((plan) => `${plan.moves.map((move) => move.branch).join(", ")} onto ${plan.onto}`);
  const leftOut = describeLeftOut(distinct(plans.flatMap((plan) => plan.left_out), (left) => left.branch));
  return [
    `This rewrites the commits of ${lines.join("; ")}.`,
    leftOut,
    ...distinct(plans.flatMap((plan) => plan.warnings), (warning) => warning),
    "None of these branches has been pushed, as far as this clone knows.",
  ]
    .filter((line) => line !== null)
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
  plan: (requests: readonly RestackRequest[]) => Promise<StackRestackPlan[]>;
  /** Asks the person. Only `true` lets anything happen. */
  confirm: (message: string, branches: number) => Promise<boolean>;
  /** Restacks one request if exactly `agreed` would move. Throws when it is refused. */
  restack: (request: RestackRequest, agreed: PlannedMove[]) => Promise<StackRestack>;
  /** Told after each finished restack. `false` stops before the next one. */
  finished?: (done: StackRestack) => boolean;
}

/**
 * The only way a panel restacks: it plans all of it, shows the person that plan,
 * and then does what was shown. A plan that is refused throws before the
 * question, so nothing is half-done.
 */
export async function askAndRestack(
  requests: readonly RestackRequest[],
  steps: RestackSteps,
): Promise<AskedRestack> {
  const plans = await steps.plan(requests);
  if (plans.length !== requests.length) throw new Error("The restack plan is incomplete.");
  const branches = new Set(plans.flatMap((plan) => plan.moves.map((move) => move.branch)));
  if (branches.size > 0 && !(await steps.confirm(describePlans(plans), branches.size))) {
    return { done: [], declined: true };
  }
  const done: StackRestack[] = [];
  for (const [index, request] of requests.entries()) {
    const one = await steps.restack(request, plans[index].moves);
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

/** The branches left where they were, or null when there are none. */
export function describeLeftOut(leftOut: readonly LeftOutBranch[]): string | null {
  if (leftOut.length === 0) return null;
  return `Left where they were: ${leftOut.map((b) => `${b.branch} (${b.why})`).join("; ")}.`;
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

/**
 * The restacks worth showing on their own: every interrupted one, and the latest
 * if it can still be undone and is not the one `shownId` already offers.
 */
export function restacksToShow(
  records: readonly RestackRecord[],
  shownId: string | null,
): RestackRecord[] {
  return records.filter(
    (record, index) =>
      record.interrupted ||
      (index === 0 &&
        record.finished &&
        !record.undone &&
        record.id !== shownId &&
        record.steps.some((step) => step.new_tip !== null && step.new_tip !== step.old_tip)),
  );
}

export const RESTACK_MODE_EXPLAINED: Record<PostLandRestackMode, string> = {
  off: "Stacked branches are not looked at after a landing.",
  suggest: "Lists the branches stacked on a landed one. Nothing is rewritten until you press Restack.",
  auto:
    "Rewrites the branches stacked on a landed one, without asking each time. Branches that are in use, " +
    "changed, already pushed, or contain a merge or signed commits are left alone, and each restack can be undone.",
};
