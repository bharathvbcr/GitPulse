import type { WorktreeScriptOutputEvent } from "../branches/types";

export const MAX_UI_SCRIPT_LOG_LINES = 200;

export function appendScriptLogLine(
  existing: WorktreeScriptOutputEvent[],
  next: WorktreeScriptOutputEvent,
  cap = MAX_UI_SCRIPT_LOG_LINES,
): WorktreeScriptOutputEvent[] {
  const combined = [...existing, next];
  if (combined.length <= cap) return combined;
  return combined.slice(combined.length - cap);
}
