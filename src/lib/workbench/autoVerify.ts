// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";

/**
 * Whether finished tasks may be checked automatically, as the host decides it
 * (`workbench/auto_verify.rs`). `busy` is a model that could not be asked for
 * under load.
 */
export interface AutoVerifyView {
  /** The person's stored answer; `null` until they give one. */
  answer: boolean | null;
  state: "send" | "off" | "ask" | "unreadable" | "busy";
  /** Whether no model is chosen, so that turning checks on is a yes to Claude; `null` when unread. */
  ask: boolean | null;
}

/** The one question asked before Manvi's default model is used for a check. */
export const AUTO_VERIFY_QUESTION = {
  title: "Check finished tasks with Claude?",
  body: "Manvi has no model chosen, so it would use its default, Claude. The task's title and acceptance criteria, the changed paths, up to 32 KB of the diff, the results of local checks and the names of related tests would be sent, and Claude can read other files in that worktree while it checks.",
  allow: "Allow, and check finished tasks automatically",
  keepOff: "Keep off",
  note: "This also turns on automatic checks. You can turn them off in Settings → Agents.",
} as const;

export function autoVerifyStatus(): Promise<AutoVerifyView> {
  return invoke<AutoVerifyView>("cmd_auto_verify_status");
}

export function saveAutoVerify(enabled: boolean): Promise<AutoVerifyView> {
  return invoke<AutoVerifyView>("cmd_auto_verify_save", { enabled });
}

/** What moving the switch to `next` does; `reread` asks the host again. */
export async function switchStep(
  next: boolean,
  view: AutoVerifyView,
  reread: () => Promise<AutoVerifyView | null>,
): Promise<"save" | "ask" | "unreadable" | "none"> {
  if (!next || view.answer === true) return "save";
  // Not knowing whether there is a question is asked about again first.
  const known = view.ask === null ? await reread() : view;
  if (!known) return "none";
  // Turning it on must not stand for an answer to a question not shown.
  if (known.ask === null) return "unreadable";
  return known.ask ? "ask" : "save";
}

/**
 * Whether an answer given to a press starts the check. "Keep off" runs
 * nothing, and a card that waits is started by the host: a second start would
 * collide with it.
 */
export function startsAfterAnswer(pressed: boolean, allowed: boolean, waiting: string | undefined): boolean {
  return pressed && allowed && !waiting;
}
