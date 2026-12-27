// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Words for what people wrote on a pull request: where a thread is, who is speaking, why a comment is hidden. */

import type { PullRequestReviewThread } from "./types";

/** Lines of a diff hunk shown above a thread: GitHub ends the hunk on the line it is about. */
const HUNK_LINES = 6;

export interface HunkLine {
  readonly text: string;
  readonly kind: "add" | "del" | "context";
}

/** The end of a thread's diff hunk, without its `@@` header. */
export function hunkTail(hunk: string, max = HUNK_LINES): HunkLine[] {
  const lines = hunk.replace(/\r?\n$/, "").split(/\r?\n/);
  if (lines[0]?.startsWith("@@") || lines[0] === "") lines.shift();
  return lines.slice(-max).map((text) => ({
    text,
    kind: text.startsWith("+") ? "add" : text.startsWith("-") ? "del" : "context",
  }));
}

/**
 * The line a thread is on, or the one it was written on once the diff has moved
 * past it. The start of a range belongs to the current diff only.
 */
export function threadPlace(thread: Pick<PullRequestReviewThread, "line" | "original_line" | "start_line">): string {
  const line = thread.line ?? thread.original_line;
  if (line === null) return "Whole file";
  if (thread.line !== null && thread.start_line !== null && thread.start_line < line) {
    return `Lines ${thread.start_line}–${line}`;
  }
  return `Line ${line}`;
}

const ASSOCIATIONS: Readonly<Record<string, string>> = {
  OWNER: "Owner",
  MEMBER: "Member",
  COLLABORATOR: "Collaborator",
  CONTRIBUTOR: "Contributor",
  FIRST_TIME_CONTRIBUTOR: "First-time contributor",
  FIRST_TIMER: "First-time contributor",
};

/** How the author relates to the repository; empty when GitHub names no relation. */
export function associationLabel(association: string): string {
  return ASSOCIATIONS[association.trim().toUpperCase()] ?? "";
}

/** "Hidden on GitHub as off topic". */
export function hiddenLabel(reason: string): string {
  const words = reason.trim().toLowerCase().replace(/[_-]+/g, " ");
  return words && words !== "hidden" ? `Hidden on GitHub as ${words}` : "Hidden on GitHub";
}
