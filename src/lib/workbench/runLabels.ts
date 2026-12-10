import { describeFailure } from "../ui/copy/describeFailure";

/**
 * What a run whose process never started is called: the house headline
 * ("Couldn't start the run.") without its stop, because it fills a status chip
 * whose siblings are "Running" and "Exited". The reason is shown beside it.
 */
export const RUN_START_FAILED_LABEL: string = describeFailure({ verb: "start", object: "the run" }, "").headline.replace(/\.$/, "");

export function runStateLabel(state: string): string {
  switch (state) {
    case "prepared": return "Prepared";
    case "starting": return "Starting";
    case "running": return "Running";
    case "exited": return "Exited";
    case "failed": return RUN_START_FAILED_LABEL;
    case "cancelled": return "Canceled";
    case "unresolved": return "Unresolved";
    default: return state;
  }
}

export function runExpired(run: { state: string; expires_at: number }, now: number = Date.now()): boolean {
  if (run.state !== "prepared") return false;
  return !(Number(run.expires_at) * 1000 > now);
}

/** States in which an attempt holds its checkout whatever the clock says. */
export const HOLDING_STATES: readonly string[] = ["starting", "running", "unresolved"];

/**
 * Whether the store still counts this attempt against its checkout.
 */
export function runHoldsCheckout(run: { state: string; expires_at: number }, now: number = Date.now()): boolean {
  if (HOLDING_STATES.includes(run.state)) return true;
  return run.state === "prepared" && !runExpired(run, now);
}
