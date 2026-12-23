// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The prompt box under an agent terminal: a real text field whose text goes
 * into the agent the way the person's own typing does.
 *
 * Why it exists: macOS writing tools (dictation, proofreading, DevType's voice
 * and AI actions) edit a text field through Accessibility or the clipboard.
 * xterm's input is a hidden helper textarea that mirrors nothing the agent
 * holds, so those tools cannot read or replace a prompt typed into the
 * terminal. Here they edit an ordinary field, and Send hands the result to the
 * session.
 *
 * Delivery is the session's own input path (`TerminalSession.insertChecked`:
 * single lines typed, blocks as one bracketed paste with the markers stripped),
 * then Return after the same settle the orchestrator's `terminal_send` uses, so
 * the agent reads the paste and the submit as two events.
 */

/**
 * Settle between the pasted body and the Return that submits it. The same value
 * as `DEFAULT_PASTE_SETTLE_MS` in `src-tauri/src/terminal/orchestrate.rs`;
 * `agentComposer.contract.test.ts` holds the two together.
 */
export const COMPOSER_PASTE_SETTLE_MS = 40;

/**
 * Largest prompt the box sends, in UTF-8 bytes. The same ceiling as
 * `MAX_SEND_BYTES` in `orchestrate.rs` for an agent-to-agent send.
 */
export const COMPOSER_MAX_BYTES = 16 * 1024;

/**
 * The field's accessible name. It must not contain a word DevType reads as a
 * terminal ("terminal", "console", "shell", …): DevType then keeps its direct
 * text-field path here, while xterm's own textarea ("Terminal input") takes
 * the clipboard path a terminal needs.
 */
export function composerLabel(agentLabel: string): string {
  return `Prompt for ${agentLabel}`;
}

/** CR and CRLF become LF; trailing line breaks are dropped (Send is the submit). */
export function normalizeComposed(raw: string): string {
  return raw.replace(/\r\n?/g, "\n").replace(/\n+$/, "");
}

function utf8Length(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** Why this text cannot be sent, or null. */
export function composerProblem(raw: string): string | null {
  const text = normalizeComposed(raw);
  if (text.trim() === "") return "Write a prompt first.";
  const bytes = utf8Length(text);
  if (bytes > COMPOSER_MAX_BYTES) {
    return `The prompt is ${bytes.toLocaleString("en-US")} bytes; the limit is ${COMPOSER_MAX_BYTES.toLocaleString("en-US")}.`;
  }
  return null;
}

export interface ComposerKeyEvent {
  key: string;
  shiftKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
  ctrlKey?: boolean;
  isComposing?: boolean;
  keyCode?: number;
}

/**
 * Return sends; Shift+Return and Option/Alt+Return keep the default newline;
 * ⌘/Ctrl+Return also sends; Escape goes back to the terminal. Nothing happens
 * while an input method is composing (Return there commits the composition).
 */
export function composerKeyAction(event: ComposerKeyEvent): "send" | "leave" | null {
  if (event.isComposing || event.keyCode === 229) return null;
  if (event.key === "Escape") return "leave";
  if (event.key !== "Enter") return null;
  if (event.shiftKey || event.altKey) return null;
  return "send";
}

/**
 * Why Send must wait, or null. An agent showing a permission request or a
 * question reads keystrokes as answers: a digit picks an option and Return
 * confirms it. Text typed into that dialog could approve something the person
 * never saw, so the box holds its prompt until the dialog is answered in the
 * terminal. `blocking` is the session's standing attention (a hook's
 * `permission_prompt`, `elicitation_dialog`, `agent_needs_input`); `oscBlocked`
 * is an OSC 7501 "blocked" status from agents that report that way. Waiting at
 * the ordinary prompt (`idle_prompt`) is not blocking.
 */
export function composerHold(agentLabel: string, facts: { blocking: boolean; oscBlocked: boolean }): string | null {
  if (!facts.blocking && !facts.oscBlocked) return null;
  return `${agentLabel} is waiting for an answer in the terminal. Answer it there first: a prompt sent now would be typed into that question.`;
}

export interface ComposerDeps {
  /** Why Send must wait right now (`composerHold`), read before typing and again before Return. */
  hold(): string | null;
  /** `insertChecked`: null when the text went in, the reason otherwise. */
  insert(text: string): string | null;
  /** Resolves once the text's way into the session is known: null when it went, the reason otherwise. */
  inserted?(): Promise<string | null>;
  /** Sends Return: null when it went, the reason otherwise. */
  submit(): string | null;
  wait(ms: number): Promise<void>;
}

export type ComposerOutcome =
  | { ok: true }
  /** `inserted`: the text reached the session but was not submitted. */
  | { ok: false; inserted: boolean; reason: string };

export async function submitComposedPrompt(raw: string, deps: ComposerDeps): Promise<ComposerOutcome> {
  const problem = composerProblem(raw);
  if (problem) return { ok: false, inserted: false, reason: problem };
  const heldBefore = deps.hold();
  if (heldBefore !== null) return { ok: false, inserted: false, reason: heldBefore };
  const refused = deps.insert(normalizeComposed(raw));
  if (refused !== null) return { ok: false, inserted: false, reason: refused };
  await deps.wait(COMPOSER_PASTE_SETTLE_MS);
  const missing = (await deps.inserted?.()) ?? null;
  if (missing !== null) return { ok: false, inserted: false, reason: missing };
  const heldAfter = deps.hold();
  if (heldAfter !== null) {
    return { ok: false, inserted: true, reason: `The prompt is in the session but was not submitted: ${heldAfter}` };
  }
  const unsent = deps.submit();
  if (unsent !== null) {
    return { ok: false, inserted: true, reason: `The prompt is in the session but was not submitted: ${unsent}` };
  }
  return { ok: true };
}
