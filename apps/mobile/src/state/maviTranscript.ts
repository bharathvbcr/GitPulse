// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Reads the desktop's Mavi timeline lines for the chat screen.
 *
 * A line is what the agent printed (Claude Code's `stream-json`, or the same
 * shapes the desktop writes for other agents), shortened and redacted by the
 * desktop, or one of the desktop's own `mavi_*` lines. It is for reading only:
 * what a person signs comes from the host's approval ticket.
 */

import type { ApprovalTicket, MaviWireEntry } from "../protocol/types";

export interface MaviLine {
  readonly kind: "user" | "assistant" | "tool" | "permission" | "system";
  readonly title: string;
  readonly body: string;
  readonly permissionRequestId?: string;
}

type Json = Readonly<Record<string, unknown>>;

function record(value: unknown): Json | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Json)
    : null;
}

function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function parse(line: string): Json | null {
  try {
    return record(JSON.parse(line));
  } catch {
    return null;
  }
}

/** The text of a tool result: a string, or a list of text blocks. */
function resultText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .map((block) => text(record(block)?.text))
    .filter(Boolean)
    .join("\n");
}

function message(value: unknown, role: "user" | "assistant"): MaviLine | null {
  const content = record(value)?.content;
  const own: MaviLine =
    role === "user"
      ? { kind: "user", title: "You", body: "" }
      : { kind: "assistant", title: "Manvi", body: "" };
  if (typeof content === "string") return content ? { ...own, body: content } : null;
  if (!Array.isArray(content)) return null;
  const said: string[] = [];
  const tools: { title: string; body: string }[] = [];
  for (const item of content) {
    const block = record(item);
    if (block?.type === "text" && text(block.text)) said.push(text(block.text));
    if (block?.type === "tool_use") {
      tools.push({
        title: text(block.name) || "Tool",
        body: JSON.stringify(block.input ?? {}, null, 2),
      });
    }
    if (block?.type === "tool_result") {
      tools.push({ title: "Tool result", body: resultText(block.content) || "(no text)" });
    }
  }
  if (tools.length === 0) return said.length > 0 ? { ...own, body: said.join("\n\n") } : null;
  if (said.length === 0 && tools.length === 1) return { kind: "tool", ...tools[0]! };
  return {
    ...(said.length > 0 ? own : { kind: "tool" as const, title: "Tools" }),
    body: [...said, ...tools.map((t) => `${t.title}\n${t.body}`)].join("\n\n"),
  };
}

/** One entry as the screen shows it, or `null` for one with nothing to show. */
export function parseMaviLine(entry: MaviWireEntry): MaviLine | null {
  const line = parse(entry.line);
  if (!line) {
    const plain = entry.line.trim();
    return plain ? { kind: "system", title: "Output", body: plain } : null;
  }
  const type = text(line.type);
  switch (type) {
    case "mavi_user":
      return { kind: "user", title: "You", body: text(line.text) };
    case "user":
    case "assistant":
      return message(line.message, type);
    case "control_request": {
      const request = record(line.request);
      if (request?.subtype !== "can_use_tool") return null;
      const id = text(line.request_id);
      return {
        kind: "permission",
        title: `Permission needed: ${text(request.tool_name) || "Tool"}`,
        body: JSON.stringify(request.input ?? {}, null, 2),
        ...(id ? { permissionRequestId: id } : {}),
      };
    }
    case "mavi_answered":
      return { kind: "system", title: "Answered", body: text(line.decision) };
    case "mavi_truncated":
      return { kind: "system", title: "Too long for the phone", body: "Read it on the desktop." };
    case "mavi_redacted":
      return { kind: "system", title: "Hidden", body: "This line held something secret." };
    case "result":
      return line.is_error === true
        ? { kind: "system", title: "Turn failed", body: text(line.result) || text(line.subtype) }
        : null;
    default: {
      // Bookkeeping lines carry no words for a person.
      const words = text(line.text) || text(line.message);
      return words ? { kind: "system", title: type || "event", body: words } : null;
    }
  }
}

/** The permission requests the transcript already shows an answer to. */
export function answeredRequests(entries: readonly MaviWireEntry[]): ReadonlySet<string> {
  const answered = new Set<string>();
  for (const entry of entries) {
    if (!entry.line.includes("mavi_answered")) continue;
    const line = parse(entry.line);
    if (line?.type === "mavi_answered") answered.add(text(line.request_id));
  }
  return answered;
}

/** The open ticket this host raised for a permission line: what can be signed. */
export function maviPermissionTicket(
  line: MaviLine,
  tickets: readonly ApprovalTicket[],
  hostId: string | null,
): ApprovalTicket | undefined {
  if (!line.permissionRequestId || hostId === null) return undefined;
  return tickets.find(
    (t) => t.ticket_id === line.permissionRequestId && t.host_id === hostId,
  );
}
