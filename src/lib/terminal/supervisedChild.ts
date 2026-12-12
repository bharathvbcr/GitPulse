/**
 * The two things the Agents lens can do to an orchestrated child shell that
 * has no tab of its own: interrupt it, and stop it.
 *
 * A child with a tab is closed through that tab, whose `TerminalSession`
 * owns the PTY protocol. A supervised child hydrated from the supervision
 * replay buffer has no such owner, so its two calls live here rather than in
 * the tab strip, which decides which sessions exist and never how one talks
 * to its shell.
 */
import { invoke } from "../ipc/invoke";
import { settleKill, type KillOutcome } from "./killOrigin";

/** Sends Ctrl-C to the child's shell. Rejects when the host refuses the write. */
export async function interruptSupervisedSession(sessionId: string): Promise<void> {
  await invoke("cmd_terminal_write", { sessionId, data: "\x03" });
}

/**
 * Stops a tabless child the way closing its tab would. Throws `ProtectedSkip`
 * (see `settleKill`) when the host spared a protected session.
 */
export async function stopSupervisedSession(sessionId: string): Promise<void> {
  settleKill(sessionId, await invoke<KillOutcome>("cmd_terminal_kill", { sessionId, origin: "tab_close" }));
}
