// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";
import type { ToastInput } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { describeError } from "../ui/copy/describeFailure";
import {
  formatDiscardConfirm,
  formatDiscarded,
  leftLines,
  type AgentEditInfo,
  type DiscardConfirmDialog,
  type Discarded,
  type DiscardPlan,
} from "./discardPreview";

export interface DiscardFlow {
  store: {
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
  say({ kind: "success", message: formatDiscarded(done), duration: 0 });
  if (done.remaining === null) {
    say({ kind: "warning", message: "Couldn't ask Git whether every file is back to its saved state." });
  } else if (done.remaining.length > 0) {
    say({
      kind: "warning",
      message: `Git still lists as changed: ${done.remaining.join(", ")}`,
    });
  }
}
