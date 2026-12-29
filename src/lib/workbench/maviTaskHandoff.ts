// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Hands one saved task to a new Mavi thread: its brief, as the first message
 * of Mavi's new-thread form, for the person to read and send.
 *
 * The form starts a thread in the active repository tab, so the checkout the
 * task was to run in is opened first; a brief placed over another repository
 * would send its agent to the wrong checkout.
 */
import { composeMaviThread } from "../mavi/navigate";
import { getTaskBrief } from "./client";
import { bounded } from "./taskActions";
import { wrapSavedBriefForAgent } from "./taskCompose";
import { openAttemptCheckout } from "./taskTerminal";

/** What the button that does this says on hover. */
export const MAVI_HINT = "Opens a new Manvi thread in this checkout with the saved task as its first message. Nothing is sent until you send it, and it is not listed as a run here.";

/**
 * True once Mavi is open with the task. False when `wanted` says the person
 * left before that, and nothing was opened. Throws, opening nothing in Mavi,
 * when the saved revision can't be read or its checkout does not open.
 */
export async function sendTaskToMavi(
  task: { id: string; revision: number },
  checkout: string,
  options: { newWorktree?: boolean; wanted?: () => boolean } = {},
): Promise<boolean> {
  const brief = await bounded(getTaskBrief(task.id, task.revision));
  const packet = wrapSavedBriefForAgent(brief.markdown);
  if (!packet) throw new Error("This task's saved brief is empty.");
  // Opening the checkout takes the person off the board, so this is the last moment they can have changed their mind.
  if (options.wanted && !options.wanted()) return false;
  if (!(await openAttemptCheckout({ cwd: checkout }))) {
    throw new Error(`${checkout} did not open. If its repository tab shows an error, that is why; otherwise try again.`);
  }
  // The title first: Mavi names the thread, and any new worktree, after the opening words.
  composeMaviThread(`${brief.task.title}\n\n${packet}`, { newWorktree: options.newWorktree === true });
  return true;
}
