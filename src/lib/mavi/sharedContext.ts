// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Context one Mavi thread shares with another, so two conversations running
 * side by side can build on each other without the reader copying text
 * between them.
 *
 * Sharing is explicit and one-shot: the reader picks a source thread, its
 * work summary or a bounded transcript is held beside the receiving thread's
 * composer where it can be read and removed, and it rides along with the next
 * message that is actually delivered (a queued message takes it when the
 * queue flushes). Nothing is sent by itself.
 *
 * On the wire a share is a tagged block ahead of the message. The same tag
 * lets the timeline fold the block away in the receiving thread, and lets a
 * transcript of that thread leave it out, so sharing back and forth never
 * nests one transcript inside another.
 */

/** A shared summary or transcript, bounded like the transcript the summarizer reads. */
export const SHARED_CONTEXT_MAX_CHARS = 24_000;
/** How many shares may wait beside one composer. */
export const MAX_SHARED_CONTEXTS = 3;
/**
 * What the shares waiting for one message may add up to, in UTF-8 bytes. The
 * host refuses a message over 256 KiB (`wire::MAX_TEXT_BYTES`); this leaves the
 * reader's own words most of the rest.
 */
export const MAX_SHARED_BYTES = 160 * 1024;

export type SharedContextKind = "summary" | "transcript";

export interface SharedContext {
  readonly id: string;
  /** The thread it came from; the text is a snapshot, so the source may be gone since. */
  readonly fromKey: string;
  readonly fromTitle: string;
  readonly kind: SharedContextKind;
  readonly text: string;
  readonly createdAt: number;
}

export interface ParsedSharedContext {
  readonly fromTitle: string;
  readonly kind: SharedContextKind;
  readonly text: string;
}

const TAG = "shared-context";
const BLOCK = new RegExp(`^\\s*<${TAG} from="([^"\\n]*)" kind="(summary|transcript)">\\n([\\s\\S]*?)\\n</${TAG}>`);

/** A title as an attribute value: one line, no quote or angle bracket, bounded. */
function attribute(value: string): string {
  const clean = value.replace(/["<>\r\n\t]+/g, " ").replace(/\s+/g, " ").trim();
  return (clean || "Untitled thread").slice(0, 200);
}

/** A body that cannot close (or open) the block it sits in. */
function body(value: string): string {
  return value.replace(new RegExp(`<(/?)${TAG}`, "gi"), "<$1shared_context");
}

const SHARED_CONTEXT_HEAD_CHARS = 2_000;
const SHARED_CONTEXT_OMITTED_MARKER = "\n[earlier turns omitted]\n";

/**
 * Bounds `text` to the share limit using tail-first budgeting: preserves up to
 * 2,000 characters of the opening prompt, inserts an omission marker, and fills
 * the remaining budget from the newest tail so conclusions survive truncation.
 */
export function clipSharedText(text: string): string {
  const trimmed = text.trim();
  if (trimmed.length <= SHARED_CONTEXT_MAX_CHARS) return trimmed;
  let headEnd = Math.min(SHARED_CONTEXT_HEAD_CHARS, Math.floor(SHARED_CONTEXT_MAX_CHARS / 4));
  const firstBreak = trimmed.indexOf("\n");
  if (firstBreak > 0 && firstBreak <= headEnd) headEnd = firstBreak;
  const head = trimmed.slice(0, headEnd).trimEnd();
  const tailBudget = SHARED_CONTEXT_MAX_CHARS - head.length - SHARED_CONTEXT_OMITTED_MARKER.length;
  if (tailBudget <= 0) return trimmed.slice(0, SHARED_CONTEXT_MAX_CHARS);
  let tailStart = trimmed.length - tailBudget;
  const nextBreak = trimmed.indexOf("\n", tailStart);
  if (nextBreak !== -1 && nextBreak < trimmed.length - 1 && nextBreak - tailStart < 200) {
    tailStart = nextBreak + 1;
  }
  const tail = trimmed.slice(tailStart).trimStart();
  return `${head}${SHARED_CONTEXT_OMITTED_MARKER}${tail}`.slice(0, SHARED_CONTEXT_MAX_CHARS);
}

export function formatSharedContext(context: Pick<SharedContext, "fromTitle" | "kind" | "text">): string {
  return `<${TAG} from="${attribute(context.fromTitle)}" kind="${context.kind}">\n${body(clipSharedText(context.text))}\n</${TAG}>`;
}

/** The message the agent receives: each share's block, then what the reader wrote. */
export function composeWithSharedContext(text: string, contexts: readonly SharedContext[]): string {
  if (contexts.length === 0) return text;
  const blocks = contexts.map(formatSharedContext).join("\n\n");
  const message = text.trim();
  return message ? `${blocks}\n\n${message}` : blocks;
}

/**
 * Splits a delivered message back into the shares it led with and what the
 * reader wrote. Text that does not start with a block comes back unchanged.
 */
export function splitSharedContext(text: string): { contexts: ParsedSharedContext[]; body: string } {
  const contexts: ParsedSharedContext[] = [];
  let rest = text;
  for (let match = BLOCK.exec(rest); match; match = BLOCK.exec(rest)) {
    contexts.push({ fromTitle: match[1]!, kind: match[2] as SharedContextKind, text: match[3]! });
    rest = rest.slice(match[0].length);
  }
  return contexts.length === 0 ? { contexts, body: text } : { contexts, body: rest.replace(/^\s+/, "") };
}

/** The UTF-8 size the shares add to a message, as the host measures it. */
export function sharedContextBytes(contexts: readonly SharedContext[]): number {
  return new TextEncoder().encode(composeWithSharedContext("", contexts)).length;
}

export function sharedContextLabel(kind: SharedContextKind): string {
  return kind === "summary" ? "work summary" : "conversation";
}
