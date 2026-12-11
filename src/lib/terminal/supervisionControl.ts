import { invoke } from "../ipc/invoke";
import { settleKill, type KillOrigin, type KillOutcome } from "./killOrigin";

/**
 * Send Ctrl+C (`\x03`) to a detached/headless orchestrated child PTY that does
 * not currently have an open `TerminalSession` mounted in `TerminalPanel`.
 * Keeping PTY endpoints outside `TerminalPanel.svelte` preserves the panel's
 * contract that it owns tab/tree state rather than talking to PTY endpoints.
 */
export async function interruptDetachedSession(sessionId: string): Promise<void> {
  await invoke("cmd_terminal_write", { sessionId, data: "\x03" });
}

/**
 * Stop a detached/headless orchestrated child PTY and settle its kill outcome.
 */
export async function killDetachedSession(
  sessionId: string,
  origin: KillOrigin = "tab_close",
): Promise<KillOutcome> {
  const outcome = await invoke<KillOutcome>("cmd_terminal_kill", { sessionId, origin });
  settleKill(sessionId, outcome);
  return outcome;
}
