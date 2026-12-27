// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The command input bar screen reader mode shows under a terminal
 * (`AccessibleTerminalInput.svelte`): which sessions get it, when it waits,
 * and what it remembers.
 *
 * It sends a line and Return as they are, so it belongs to shells only. An
 * agent's field is the prompt box (`agentComposer.ts`).
 */
import { composerHold } from "./agentComposer";
import { isShellProgram } from "./sessionContext";
import type { LauncherKind } from "./tabs";

/** Most commands the bar remembers, for one pane, in memory only. */
export const COMMAND_BAR_HISTORY = 100;

export interface SessionProgram {
  launcher: LauncherKind;
  /** The session runs a saved launcher's program instead of the login shell. */
  customLauncher: boolean;
  /** Taken over from Sessions, where a saved launcher's tab says only `shell`. */
  attached: boolean;
  /** The program the host reports, "" until it has answered. */
  program: string;
}

/** Whether the session's own process is a shell, and not an agent or a saved launcher's program. */
export function isPlainShell(session: SessionProgram): boolean {
  if (session.launcher !== "shell" || session.customLauncher) return false;
  return !session.attached || isShellProgram(session.program);
}

/**
 * Why Run must wait, or null: an agent started by hand inside the shell is
 * asking something, and a command sent now would be typed into its question.
 */
export function commandBarHold(facts: { blocking: boolean; oscBlocked: boolean }): string | null {
  return composerHold("An agent in this shell", facts);
}

/**
 * The history after `command` ran. Blank lines and repeats are not kept, and
 * neither is a line that starts with a space, as shells do for a private one.
 */
export function rememberCommand(history: readonly string[], command: string): string[] {
  if (command.trim() === "" || command.startsWith(" ") || history.at(-1) === command) return [...history];
  return [...history, command].slice(-COMMAND_BAR_HISTORY);
}
