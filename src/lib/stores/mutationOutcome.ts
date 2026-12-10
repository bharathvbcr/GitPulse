import type { MutationOutcome } from "../repos/storeTypes";
import { failureLine } from "../ui/copy/describeFailure";
import { toastStore, type ToastAction } from "./toastStore";

/**
 * Says a mutation's failure when nobody else has.
 *
 * `runMutating` files a failure on the session it ran against, and the app
 * shows the active session's error as a toast. A refusal (the target changed)
 * and a failure in a background tab never reach that toast, so they are named
 * here — once: a failure that was already surfaced is left to the app's own
 * toast rather than doubled.
 *
 * Returns whether the mutation succeeded, so a caller reads
 * `if (!reportFailure(outcome, "Couldn't …")) return;` before its own success
 * message. The toast reads `Couldn't <verb> <object>. <Reason>.`
 *
 * When an inline recovery `action` is supplied, `duration` is forced to `0` so
 * the actionable error toast stays sticky until dismissed or acted on.
 */
export function reportFailure(
  outcome: MutationOutcome,
  what: string,
  action?: ToastAction,
): boolean {
  if (outcome.ok) return true;
  if (!outcome.surfaced) toastStore.error(failureLine(what, outcome.error), action, 0);
  return false;
}
