// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { stripPasteMarkers } from "./pasteGuard";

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
 * on would show them as stray characters.
 */
export function adaptBroadcastInput(data: string, bracketedPaste: boolean): string {
  return bracketedPaste ? data : stripPasteMarkers(data);
}
