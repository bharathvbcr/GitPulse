// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { PASTE_START, stripPasteMarkers } from "./pasteGuard";

/** One line break at the end: `planPaste` does not count it as a second line. */
const CLOSING_NEWLINE = /(?:\r\n|\r|\n)$/;

/**
 * Which panes of a split a broadcast keystroke is copied to.
 *
 * A pane waiting for an answer (an agent's permission prompt or question) is
 * left out both ways: typing meant for the other panes, Enter included, would
 * answer it, and the answer typed into it is not input for the others. Input
 * from a pane that is not a member reaches none of them.
 */
export function broadcastRecipients(
  members: readonly string[],
  waiting: ReadonlySet<string>,
  sourceId: string,
): string[] {
  if (!members.includes(sourceId) || waiting.has(sourceId)) return [];
  return members.filter((id) => id !== sourceId && !waiting.has(id));
}

/**
 * The input as the receiving pane takes it. A paste carries the markers the
 * pane it was made in asked for; a program that did not turn bracketed paste
 * on would show them as stray characters. There its closing newline goes too:
 * the pane it was pasted into waits for Enter, so this one must not run the
 * line. Typed input is left as it is.
 */
export function adaptBroadcastInput(data: string, bracketedPaste: boolean): string {
  if (bracketedPaste) return data;
  if (!data.includes(PASTE_START)) return stripPasteMarkers(data);
  return stripPasteMarkers(data).replace(CLOSING_NEWLINE, "");
}

/**
 * Whether a pane gets none of this input: a pasted block of several lines goes
 * in only as one bracketed paste (`planInsert`), since without it each line
 * would run as it arrives. One closing newline is not a second line
 * (`planPaste`). Both terminal engines send a paste as one piece, so the whole
 * block is here to decide on.
 */
export function broadcastLeavesOut(data: string, bracketedPaste: boolean): boolean {
  if (bracketedPaste || !data.includes(PASTE_START)) return false;
  return /[\r\n]/.test(stripPasteMarkers(data).replace(CLOSING_NEWLINE, ""));
}

/** What the person is told about the panes a paste was not copied into. */
export function leftOutNote(panes: readonly string[]): string {
  const they = panes.length === 1 ? "it does" : "they do";
  return `Not pasted into ${panes.join(", ")}: ${they} not take a block of lines as one paste.`;
}
