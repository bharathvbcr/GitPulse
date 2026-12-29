// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a paste sends, and when to ask first.
 *
 * xterm 6.0.0's `paste()` wraps text in the bracketed-paste markers but never
 * removes a marker already inside it, so clipboard text carrying `ESC[201~`
 * ends the bracket early and everything after it runs as typed — the
 * copy-from-a-web-page injection. The markers are removed here, always.
 *
 * Two pastes earn a question. One whose shell is not in bracketed-paste mode
 * and that spans several lines: each line runs the moment it arrives. And one
 * carrying control characters (escape sequences, ^C, ^D), which drive the
 * shell rather than type into it.
 */

export const PASTE_START = "\x1b[200~";
export const PASTE_END = "\x1b[201~";

/** C0 controls and DEL, minus tab and the line endings a paste legitimately carries. */
const CONTROL = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

export interface PastePlan {
  /** What to hand to `term.paste`. */
  text: string;
  question: { title: string; message: string } | null;
}

/**
 * Removes every bracketed-paste marker, including one the removal itself
 * joins together ("\x1b[20" + marker + "1~"). Each pass shortens the text,
 * so this ends.
 */
export function stripPasteMarkers(text: string): string {
  let current = text;
  for (;;) {
    const next = current.split(PASTE_START).join("").split(PASTE_END).join("");
    if (next === current) return current;
    current = next;
  }
}

function plural(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`;
}

/** `broadcasting`: split broadcast is on for this pane, so a paste reaches the others too. */
export function planPaste(raw: string, bracketed: boolean, broadcasting = false): PastePlan {
  const text = stripPasteMarkers(raw);
  const injected = text !== raw;
  const controls = text.match(CONTROL)?.length ?? 0;
  // One trailing newline is "paste and run this command"; that is one line.
  const body = text.replace(/(?:\r\n|\r|\n)$/, "");
  const lines = body === "" ? 0 : body.split(/\r\n|\r|\n/).length;
  if (injected || controls > 0) {
    const parts: string[] = [];
    if (injected) parts.push("It contained a sequence that ends a paste early, which would make the rest run as typed commands; that sequence was removed.");
    if (controls > 0) parts.push(`It holds ${plural(controls, "control character", "control characters")}, which act on the shell rather than type into it.`);
    return {
      text,
      question: { title: "Paste text with control characters?", message: `${parts.join(" ")} Paste only if you trust where this came from.${broadcasting ? " Broadcast is on, so the other panes get this too." : ""}` },
    };
  }
  if (!bracketed && lines > 1) {
    // Sent without paste markers, so every pane takes each line as typed.
    const others = broadcasting ? " Broadcast is on, so the other panes get these lines too, each one submitted." : "";
    return {
      text,
      question: {
        title: `Paste ${plural(lines, "line", "lines")}?`,
        message: `This shell is not in bracketed-paste mode, so each line runs as a command the moment it arrives.${others}`,
      },
    };
  }
  return { text, question: null };
}

export type InsertPlan =
  | { kind: "input" | "paste"; text: string }
  | { kind: "refuse"; reason: string };

/**
 * How text GitPulse itself inserts (a reference, a code block) reaches a
 * session without a person typing it. A single line is typed as before. A
 * block with line breaks must arrive as one bracketed paste, because typed it
 * would submit at its first break: a shell would run each line, an agent would
 * send a half-written message. A session that has not asked for bracketed
 * paste gets nothing, and the reason, instead.
 */
export function planInsert(raw: string, session: { bracketed: boolean; shell: boolean }): InsertPlan {
  const text = stripPasteMarkers(raw);
  // First, whatever the shape: a dropped file's name can hold ESC or Ctrl+C.
  if (text.match(CONTROL)) {
    return { kind: "refuse", reason: "The text holds control characters, which would act on the session instead of being typed into it." };
  }
  if (!/[\r\n]/.test(text)) {
    return { kind: session.shell && session.bracketed ? "paste" : "input", text };
  }
  if (!session.bracketed) {
    return {
      kind: "refuse",
      reason: "This session is not in bracketed-paste mode, so a block of several lines would be submitted line by line. Nothing was inserted.",
    };
  }
  return { kind: "paste", text };
}
