/**
 * Checks whether a Claude Code conversation is currently active in a local
 * terminal tab. Extracted from `handoff.ts` so `store.svelte.ts` can enforce
 * the one-process-per-conversation rule during auto-resume without a circular
 * import.
 */
import { get } from "svelte/store";
import { terminalSessions, runningAgents, type TerminalSessionRecord } from "../terminal/sessionRegistry";
import { hostedClaude } from "../terminal/hostedAgent";

/** The terminal tab running `conversationId`, if one is live. */
export function terminalHolding(
  conversationId: string,
  records: readonly TerminalSessionRecord[] = get(terminalSessions),
  byTerminal: (ptyId: string) => { sessionId: string } | undefined = (id) => hostedClaude.byTerminal(id),
): TerminalSessionRecord | null {
  const id = conversationId.toLowerCase();
  for (const record of runningAgents(records)) {
    if (record.launcher !== "claude" || !record.sessionId) continue;
    // An ended tab keeps its record (and session id) until it is closed.
    if (record.status === "exited" || record.status === "error") continue;
    if (byTerminal(record.sessionId)?.sessionId?.toLowerCase() === id) return record;
  }
  return null;
}
