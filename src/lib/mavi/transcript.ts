// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A thread's timeline as bounded plain text, for an agent or a summarizer to
 * read: a conversation's opening request and newest turns for a work summary or
 * a share, and its newest turns for the agent that takes a thread over.
 */
import { SHARED_CONTEXT_MAX_CHARS, splitSharedContext } from "./sharedContext";
import type { ThreadState, TimelineItem, ToolItem } from "./types";

const MAX_CLIENT_TRANSCRIPT_CHARS = 24_000;
const MAX_OPENING_PROMPT_CHARS = 2_000;
const OMITTED_TURNS_MARKER = "[earlier turns omitted]";
const MAX_ITEM_CHARS = 2000;
const MAX_RECAP_FILES = 60;
const MAX_RECAP_SUMMARY_CHARS = 6000;

function toolPrimaryArg(tool: ToolItem): string | null {
  const input = tool.input;
  for (const key of ["file_path", "notebook_path", "path", "command", "pattern", "description", "url", "query"]) {
    const value = input[key];
    if (typeof value === "string" && value.trim()) {
      const compact = value.trim().replace(/\s+/g, " ");
      return compact.length > 240 ? `${compact.slice(0, 239)}…` : compact;
    }
  }
  return null;
}

function clip(text: string, max = MAX_ITEM_CHARS): string {
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

/** One item as a line, or null when it says nothing to another reader. */
function transcriptLine(item: TimelineItem): string | null {
  if (item.kind === "user") {
    // Context shared in from another thread is that thread's, not this one's:
    // naming it keeps a share back from nesting one transcript in another.
    const { contexts, body } = splitSharedContext(item.text);
    const sharedNote = contexts.map((c) => `[shared context from “${c.fromTitle}”]`).join(" ");
    const text = [sharedNote, body.trim()].filter(Boolean).join(" ");
    const attNames = item.attachments?.map((a) => a.name).filter(Boolean) ?? [];
    const attNote = attNames.length > 0 ? `[attached: ${attNames.join(", ")}]` : "";
    if (text) return attNote ? `User: ${clip(text)} ${attNote}` : `User: ${clip(text)}`;
    return attNote ? `User: ${attNote}` : null;
  }
  if (item.kind === "delegation_results") {
    const text = item.text.trim();
    return text ? `Results from delegated threads (other agents' output): ${clip(text)}` : null;
  }
  if (item.kind === "assistant") {
    const text = item.text.trim();
    return text ? `Assistant: ${clip(text)}` : null;
  }
  if (item.kind === "tool") {
    const arg = toolPrimaryArg(item);
    return arg ? `Tool ${item.name} (${item.status}): ${arg}` : `Tool ${item.name} (${item.status})`;
  }
  if (item.kind === "turn_end") {
    if (item.summary?.detail || item.summary?.needsAction) {
      const parts = [`Turn summary [${item.summary.category || (item.ok ? "ok" : "failed")}]`];
      if (item.summary.detail) parts.push(item.summary.detail.trim());
      if (item.summary.needsAction) parts.push(`(needs action: ${item.summary.needsAction.trim()})`);
      return parts.join(": ");
    }
    return item.ok ? null : `Turn ${item.turn} ended (${item.subtype})`;
  }
  if (item.kind === "notice" && item.tone === "error") return `Notice: ${item.text.trim()}`;
  return null;
}

/**
 * Extracts a concise, bounded transcript from a thread's loaded timeline.
 * Uses tail-first budgeting past `MAX_CLIENT_TRANSCRIPT_CHARS`: reserves up to
 * 2,000 characters for the opening user prompt, inserts `[earlier turns omitted]`,
 * and fills the remaining budget backward from the newest item in chronological order.
 */
export function buildClientTranscript(timeline: ThreadState | null | undefined): string {
  if (!timeline?.items.length) return "";
  const entries: { line: string; isUser: boolean }[] = [];
  for (const item of timeline.items) {
    const line = transcriptLine(item);
    if (line) entries.push({ line, isUser: item.kind === "user" });
  }
  if (entries.length === 0) return "";
  let fullLength = entries.length - 1;
  for (const entry of entries) fullLength += entry.line.length;
  if (fullLength <= MAX_CLIENT_TRANSCRIPT_CHARS) {
    return entries.map((e) => e.line).join("\n");
  }

  const firstUserIdx = entries.findIndex((e) => e.isUser);
  const prefix: string[] = [];
  if (firstUserIdx >= 0) {
    const opening = entries[firstUserIdx]!.line;
    prefix.push(
      opening.length > MAX_OPENING_PROMPT_CHARS ? `${opening.slice(0, MAX_OPENING_PROMPT_CHARS - 1)}…` : opening,
    );
  }
  prefix.push(OMITTED_TURNS_MARKER);
  const prefixText = prefix.join("\n");
  const budget = MAX_CLIENT_TRANSCRIPT_CHARS - prefixText.length - 1;
  if (budget <= 0) return prefixText.slice(0, MAX_CLIENT_TRANSCRIPT_CHARS);

  const tail: string[] = [];
  let tailChars = 0;
  for (let i = entries.length - 1; i > firstUserIdx; i--) {
    const line = entries[i]!.line;
    const added = tail.length > 0 ? line.length + 1 : line.length;
    if (tailChars + added <= budget) {
      tail.push(line);
      tailChars += added;
    } else {
      if (tail.length === 0 && budget > 1) {
        tail.push(`${line.slice(0, budget - 1)}…`);
      }
      break;
    }
  }
  tail.reverse();
  return tail.length > 0 ? `${prefixText}\n${tail.join("\n")}` : prefixText;
}

export interface RecapFacts {
  /** The agent that worked on it until now, by name. */
  readonly fromAgent: string;
  readonly worktree: string;
  /** Null when it could not be read. */
  readonly branch: string | null;
  readonly files: readonly string[];
  readonly summary?: string | null;
}

/** Whether a thread has anything for another agent to pick up from. */
export function hasConversation(timeline: ThreadState | null | undefined): boolean {
  return !!timeline?.items.some((item) => (item.kind === "user" || item.kind === "assistant") && item.text.trim().length > 0);
}

/**
 * What an agent that takes a thread over is told: where it is, what changed,
 * and the conversation so far. When the conversation does not fit, its newest
 * turns are kept, because what was decided last is what the next message is
 * about. It says it is context, so it is not read as a new request.
 */
export function buildHandoffRecap(timeline: ThreadState | null | undefined, facts: RecapFacts, max = SHARED_CONTEXT_MAX_CHARS): string {
  const files = facts.files.slice(0, MAX_RECAP_FILES);
  const more = facts.files.length - files.length;
  const head = [
    `Background from an earlier thread with ${facts.fromAgent}, which you are taking over. It is a record of what happened, not a new request; what to do next is in the message after it.`,
    "",
    `Worktree: ${facts.worktree}`,
    `Branch: ${facts.branch ?? "unknown (Waylode had no answer from git)"}`,
    files.length > 0
      ? `Changed files: ${files.join(", ")}${more > 0 ? `, and ${more} more` : ""}`
      : "Changed files: none recorded by that thread. Check git before relying on this.",
    ...(facts.summary?.trim() ? ["", "Work summary:", clip(facts.summary.trim(), MAX_RECAP_SUMMARY_CHARS)] : []),
  ].join("\n");
  const lines = (timeline?.items ?? []).map(transcriptLine).filter((line): line is string => line !== null);
  if (lines.length === 0) return clip(head, max);
  const whole = "\n\nConversation:\n";
  const partial = "\n\nConversation (its newest part; earlier turns are left out):\n";
  let room = max - head.length - partial.length;
  let from = lines.length;
  while (from > 0 && lines[from - 1]!.length + 1 <= room) {
    from -= 1;
    room -= lines[from]!.length + 1;
  }
  if (from === lines.length) return clip(head, max);
  return `${clip(head, max)}${from === 0 ? whole : partial}${lines.slice(from).join("\n")}`;
}
