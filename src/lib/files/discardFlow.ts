// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";
import type { ToastInput } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { describeError } from "../ui/copy/describeFailure";
import {
  formatDiscardConfirm,
  formatDiscarded,
  formatUnsavedDiscardConfirm,
  leftLines,
  type AgentEditInfo,
  type DiscardConfirmDialog,
  type Discarded,
  type DiscardPlan,
} from "./discardPreview";

interface UndoStore {
  undoDiscard: (stashOid: string, target: MutationTarget) => Promise<MutationOutcome>;
}

export interface DiscardFlow {
  store: UndoStore & {
    captureTarget: () => MutationTarget | null;
    previewDiscard: (newOnly: boolean, target: MutationTarget) => Promise<DiscardPlan>;
    discardShown: (
      shown: DiscardPlan["files"],
      target: MutationTarget,
    ) => Promise<MutationOutcome<Discarded>>;
    setError: (message: string) => void;
  };
  ask: (dialog: DiscardConfirmDialog) => Promise<boolean>;
  say: (toast: ToastInput) => unknown;
  /** The checkout whose changes the view is showing. */
  shownPath: string | null;
  /** Delete only the files that are not in Git. */
  newOnly: boolean;
  agentByPath?: () => Promise<ReadonlyMap<string, AgentEditInfo>>;
}

/**
 * Lists what a discard would take, asks, and discards exactly that list in the
 * checkout it was listed in. Nothing runs when the view shows another checkout
 * than the one in front.
 */
export async function runBatchDiscard(flow: DiscardFlow): Promise<void> {
  const { store, ask, say, shownPath, newOnly } = flow;
  const target = store.captureTarget();
  if (!target || target.path !== shownPath) {
    say({ kind: "warning", message: "Nothing was discarded: these files are not the open checkout's." });
    return;
  }

  let plan: DiscardPlan;
  let agents: ReadonlyMap<string, AgentEditInfo> | undefined;
  try {
    plan = await store.previewDiscard(newOnly, target);
    // Agents that cannot be read stop the discard instead of leaving the warning out.
    agents = await flow.agentByPath?.();
  } catch (err) {
    store.setError(describeError(err, "repo"));
    return;
  }
  if (plan.files.length === 0) {
    const why = plan.left.length > 0 ? `\n${leftLines(plan.left).join("\n")}` : "";
    say({ kind: "info", message: `Nothing to discard.${why}` });
    return;
  }
  if (!(await ask(formatDiscardConfirm(plan, agents)))) return;

  const outcome = await store.discardShown(plan.files, target);
  if (!reportFailure(outcome, "Couldn't discard the changes") || !outcome.output) return;
  const done = outcome.output;
  sayDiscarded(done, target, flow, 0);
}

export interface FileDiscardFlow {
  store: UndoStore & {
    captureTarget: () => MutationTarget | null;
    previewDiscard: (
      newOnly: boolean,
      target: MutationTarget,
      filePath: string,
    ) => Promise<DiscardPlan>;
    discardChangesBatch: (
      shown: DiscardPlan["files"],
      target: MutationTarget,
    ) => Promise<MutationOutcome<Discarded>>;
    /** Discards one path without saving it first. */
    discardChanges: (filePath: string, target: MutationTarget) => Promise<MutationOutcome>;
    setError: (message: string) => void;
  };
  ask: (dialog: DiscardConfirmDialog) => Promise<boolean>;
  say: (toast: ToastInput) => unknown;
  report?: (outcome: MutationOutcome, what: string) => boolean;
  path: string;
  /** The Mavi thread that last touched the path. */
  agent?: AgentEditInfo;
}

/**
 * Discards one path into a stash entry and offers Undo. A path Git cannot stash
 * can still be discarded, after a question that says why there is no way back.
 */
export async function runFileDiscard(flow: FileDiscardFlow): Promise<void> {
  const { store, ask, say, path, agent, report = reportFailure } = flow;
  // The repository the path belongs to, held across the question.
  const target = store.captureTarget();
  if (!target) {
    say({ kind: "warning", message: "Nothing was discarded: no repository is open." });
    return;
  }
  let plan: DiscardPlan;
  try {
    plan = await store.previewDiscard(false, target, path);
  } catch (err) {
    store.setError(describeError(err, "repo"));
    return;
  }
  if (plan.files.length === 0) {
    if (plan.left.length === 0) {
      say({ kind: "info", message: `Nothing to discard in ${path}.` });
      return;
    }
    if (!(await ask(formatUnsavedDiscardConfirm(path, plan.left, agent)))) return;
    report(await store.discardChanges(path, target), "Couldn't discard the changes");
    return;
  }
  const agents = agent && new Map(plan.files.map((file) => [file.path, agent]));
  if (!(await ask(formatDiscardConfirm(plan, agents)))) return;

  const outcome = await store.discardChangesBatch(plan.files, target);
  if (!report(outcome, "Couldn't discard the changes") || !outcome.output) return;
  sayDiscarded(outcome.output, target, flow);
}

/** Says what was discarded, with Undo where the stash entry is known. */
function sayDiscarded(
  done: Discarded,
  target: MutationTarget,
  flow: Pick<FileDiscardFlow, "say" | "report"> & { store: UndoStore },
  duration?: number,
): void {
  const { store, say, report = reportFailure } = flow;
  const oid = done.stash_oid;
  say({
    kind: "success",
    message: formatDiscarded(done),
    ...(oid && {
      action: {
        label: "Undo",
        onClick: async () => report(await store.undoDiscard(oid, target), "Couldn't undo the discard"),
      },
    }),
    // Without Undo, the message is the only pointer to the entry.
    duration: oid ? duration : 0,
  });
  if (done.remaining === null) {
    say({ kind: "warning", message: "Couldn't ask Git whether every file is back to its saved state." });
  } else if (done.remaining.length > 0) {
    say({
      kind: "warning",
      message: `Git still lists as changed: ${done.remaining.join(", ")}`,
    });
  }
}
