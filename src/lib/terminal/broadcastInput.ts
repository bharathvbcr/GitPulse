// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which panes of a split a broadcast keystroke is copied to.
 *
 * A pane waiting for an answer (an agent's permission prompt or question) is
 * left out both ways: typing meant for the other panes, Enter included, would
 * answer it, and the answer typed into it is not input for the others.
 */
export function broadcastRecipients(
  members: readonly string[],
  waiting: ReadonlySet<string>,
  sourceId: string,
): string[] {
  if (waiting.has(sourceId)) return [];
  return members.filter((id) => id !== sourceId && !waiting.has(id));
}
