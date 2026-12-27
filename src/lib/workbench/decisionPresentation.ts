// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A short reading of a permission request, shown above its raw payload.
 *
 * The payload stays the thing being approved, so this must never read as more
 * than it is: a shape it does not recognize gets no summary, command text is
 * passed through untouched, and every field it left out is named in `unshown`.
 */
import { hunksFromInput } from "../mavi/changes";
import { isEditTool, shortPath } from "../mavi/rows";
import type { MaviHunk } from "../mavi/types";
import type { AgentDecision } from "./client";

export interface DecisionSummary {
  readonly headline: string;
  /** The exact command, address or search text, when the request carries one. */
  readonly subject: string | null;
  /** What the agent said about the request, in its own words. */
  readonly why: string | null;
  /** Where it would run, when that is not the run's own checkout. */
  readonly cwd: string | null;
  readonly hunks: readonly MaviHunk[];
  /** Fields of the request this summary does not cover. */
  readonly unshown: readonly string[];
}

type JsonRecord = Record<string, unknown>;

/**
 * Codex's ids and copies, which say nothing about what the request would do.
 * Only its own requests: a tool's `itemId` may be the thing it deletes.
 */
const CODEX_PLUMBING = new Set(["threadId", "turnId", "itemId", "approvalId", "startedAtMs", "commandActions"]);
const CODEX_ENVELOPE = new Set(["jsonrpc", "id", "method", "params"]);
const CLAUDE_ENVELOPE = new Set(["type", "request_id", "request"]);
// `permission_suggestions` are standing rules the provider offers; Allow once applies none of them.
const TOOL_ENVELOPE = new Set(["subtype", "tool_name", "tool_use_id", "input", "permission_suggestions"]);

function asRecord(value: unknown): JsonRecord | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as JsonRecord) : null;
}

function textOf(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value : null;
}

/** A command as the agent sent it. An argument list stays a list: joining it with spaces would hide its quoting. */
function commandOf(value: unknown): string | null {
  if (Array.isArray(value)) return value.length ? JSON.stringify(value) : null;
  return textOf(value);
}

function missingFrom(source: JsonRecord, known: ReadonlySet<string>): string[] {
  return Object.keys(source).filter((key) => !known.has(key) && source[key] !== null);
}

function countKeys(value: unknown): number {
  if (!value || typeof value !== "object") return 0;
  const own = Array.isArray(value) ? 0 : Object.keys(value).length;
  return Object.values(value).reduce<number>((sum, child) => sum + countKeys(child), own);
}

/**
 * Whether valid JSON names a field twice. Parsing keeps only the last one, so
 * a summary would show one command where the payload carries two.
 */
function repeatsAKey(json: string, parsed: unknown): boolean {
  const strings = json.match(/"[^"\\]*(?:\\.[^"\\]*)*"\s*:?/g) ?? [];
  return strings.filter((literal) => literal.endsWith(":")).length !== countKeys(parsed);
}

export function isDecisionExpired(item: Pick<AgentDecision, "expires_at">, nowMs: number): boolean {
  return nowMs >= item.expires_at * 1000;
}

/** The summary of a permission request, or null when its payload is not one this knows how to read. */
export function summarizeDecision(item: Pick<AgentDecision, "kind" | "payload" | "cwd">): DecisionSummary | null {
  if (item.kind !== "permission") return null;
  let parsed: JsonRecord | null;
  try {
    parsed = asRecord(JSON.parse(item.payload));
    // Inside the try: nesting too deep to walk is a payload this cannot read.
    if (!parsed || repeatsAKey(item.payload, parsed)) return null;
  } catch {
    return null;
  }

  const request = asRecord(parsed.request);
  const toolInput = asRecord(request?.input);
  const toolName = textOf(request?.tool_name);
  if (request && toolInput && toolName) {
    return describe(toolName, toolInput, item.cwd, [
      ...missingFrom(parsed, CLAUDE_ENVELOPE),
      ...missingFrom(request, TOOL_ENVELOPE),
    ]);
  }

  const params = asRecord(parsed.params);
  if (params) {
    const outer = missingFrom(parsed, CODEX_ENVELOPE);
    if (parsed.method === "item/commandExecution/requestApproval") return describe("Bash", params, item.cwd, outer, CODEX_PLUMBING);
    // The provider names no files here, only that it wants to change some.
    if (parsed.method === "item/fileChange/requestApproval") return describe("Edit", params, item.cwd, outer, CODEX_PLUMBING);
    return null;
  }
  return commandOf(parsed.command) ? describe("Bash", parsed, item.cwd, []) : null;
}

/** The fields each edit tool's drawn change is built from. */
const DRAWN_FIELDS: Readonly<Record<string, readonly string[]>> = {
  Edit: ["old_string", "new_string"],
  Write: ["content"],
  NotebookEdit: ["new_source"],
};

function describe(
  name: string,
  input: JsonRecord,
  checkout: string,
  outer: readonly string[],
  plumbing: ReadonlySet<string> = new Set(),
): DecisionSummary {
  const shown = new Set(plumbing);
  const take = <T>(key: string, value: T | null): T | null => {
    if (value !== null) shown.add(key);
    return value;
  };
  const firstOf = (...keys: string[]): string | null => {
    for (const key of keys) {
      const value = take(key, textOf(input[key]));
      if (value !== null) return value;
    }
    return null;
  };

  let headline: string;
  let subject: string | null = null;
  let hunks: MaviHunk[] = [];
  if (name === "Bash") {
    subject = take("command", commandOf(input.command));
    headline = subject ? "Run a command?" : "Run a command? The request does not say which.";
  } else if (isEditTool(name)) {
    const path = firstOf("file_path", "notebook_path", "path");
    headline = `${name === "Write" ? "Write" : "Edit"} ${path ? shortPath(path, checkout) : "files"}?`;
    hunks = hunksFromInput({ name, input });
    if (hunks.length) {
      for (const key of DRAWN_FIELDS[name] ?? []) if (typeof input[key] === "string") shown.add(key);
      // Each edit in a list can carry more than its two texts, and a malformed one draws no change.
      const plain = (edit: unknown) => {
        const record = asRecord(edit);
        return !!record && Object.entries(record).every(([key, text]) => (key === "old_string" || key === "new_string") && typeof text === "string");
      };
      if (Array.isArray(input.edits) && hunks.length === input.edits.length && input.edits.every(plain)) shown.add("edits");
    }
  } else {
    headline = `Use ${name}?`;
    subject = firstOf("url", "query", "pattern");
  }
  // Another tool's `description` is what it would write (an issue's text), not the agent's reason.
  const why = name === "Bash" || isEditTool(name) ? firstOf("description", "reason") : null;
  const cwd = take("cwd", textOf(input.cwd));
  return {
    headline,
    subject,
    why,
    cwd: cwd === checkout ? null : cwd,
    hunks,
    unshown: [...outer, ...missingFrom(input, shown)],
  };
}
