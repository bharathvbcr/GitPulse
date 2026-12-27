// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** "Ask agent to edit this": the lines, where they are, and an unfinished request to complete. */

import { composeSelectionContent, type SelectionContent, type SelectionContentInput } from "../../terminal/selectionContent";
import { safeText } from "../../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../../workbench/sendToAgent";

const bytes = (text: string) => new TextEncoder().encode(text).length;

/**
 * Like `composeSelectionContent`, and held to the same bound with the request
 * included. It ends mid-sentence on purpose: it is inserted and not submitted,
 * and the person finishes it.
 */
export function composeEditRequest(input: SelectionContentInput): SelectionContent {
  const total = input.lines.length;
  if (total === 0) return { text: "", omittedLines: 0 };
  const last = input.startLine + total - 1;
  const where = total === 1 ? `line ${last}` : `lines ${input.startLine}-${last}`;
  const unsaved = input.unsaved
    ? " These lines are an unsaved buffer and may differ from the file on disk: ask me to save it first if that matters."
    : "";
  const stub = `\n\nEdit ${where} of this file and leave the rest of it as it is.${unsaved}\nThe change I want: `;
  const left = (count: number) =>
    count === total
      ? ""
      : `\n[Waylode: ${total - count} of the ${total} selected lines are not included; read them from the file]`;
  const compose = (count: number): string | null => {
    const content = composeSelectionContent({ ...input, lines: input.lines.slice(0, count) });
    const text = content.text + left(count) + stub;
    return content.omittedLines === 0 && bytes(text) <= AGENT_MESSAGE_MAX_BYTES ? text : null;
  };

  const whole = compose(total);
  if (whole !== null) return { text: whole, omittedLines: 0 };
  // The most leading lines that fit beside the request.
  let low = 0;
  let high = total - 1;
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (compose(middle) !== null) low = middle;
    else high = middle - 1;
  }
  const header = low > 0 ? null : `File: ${safeText(input.path).slice(0, 512)}, ${where}`;
  return { text: header === null ? compose(low)! : header + left(0) + stub, omittedLines: total - low };
}
