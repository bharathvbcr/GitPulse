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
import { isEditTool, relativeTo, shortPath } from "../mavi/rows";
import type { MaviHunk, ToolItem } from "../mavi/types";
import { unseenNotice, withoutLineEnd } from "../text/unseenCharacters";
import type { AgentDecision, DecisionQuestion } from "./client";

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

/** One line about the characters of a request that nobody can see, or null when it holds none. */
export function decisionNotice(
  item: Pick<AgentDecision, "kind" | "payload" | "cwd" | "reason" | "answer">,
  questions: readonly DecisionQuestion[],
): string | null {
  const texts = [item.cwd, item.reason, item.answer ?? "", item.payload, ...stringsIn(questions)];
  const summary = summarizeDecision(item);
  if (summary) {
    const { hunks, ...said } = summary;
    texts.push(...stringsIn(said), ...hunks.flatMap((hunk) => hunk.lines.map(withoutLineEnd)));
  }
  return unseenNotice(texts);
}

/** Every text in `value`, the names of its fields included. */
function stringsIn(value: unknown): string[] {
  const texts: string[] = [];
  const left = [value];
  while (left.length) {
    const next = left.pop();
    if (typeof next === "string") texts.push(next);
    else if (next && typeof next === "object") {
      for (const [key, child] of Object.entries(next)) {
        if (!Array.isArray(next)) texts.push(key);
        left.push(child);
      }
    }
  }
  return texts;
}

/** The same line for the approval card: over the whole request, and what else the card says of it. */
export function requestNotice(tool: Pick<ToolItem, "name" | "input" | "approval">): string | null {
  const approval = tool.approval;
  // A carriage return belongs to the line ending of a file, not of a command.
  const asked = stringsIn(tool.input).map((text) => (isEditTool(tool.name) ? text.replace(/\r(?=\n|$)/g, "") : text));
  return unseenNotice([tool.name, ...stringsIn([approval?.reason, approval?.beside, approval?.policy?.text, approval?.rulePreview]), ...asked]);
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

/** One field of a request that the card draws by name and value. */
export interface RequestField {
  readonly name: string;
  /** What the field does, in words, when Waylode knows it. */
  readonly label: string | null;
  /** Its value, no longer than the card draws at once. */
  readonly text: string;
  /** Characters in the whole value, when `text` is only its start. */
  readonly cutFrom: number | null;
  /** What the person should know about it before answering. */
  readonly caution: string | null;
  /** The request asks for more access through it. */
  readonly widens: boolean;
}

/** One file of a change that lists several. */
export interface RequestFile {
  readonly path: string;
  readonly action: "Add" | "Edit" | "Delete";
  readonly movedTo: string | null;
  readonly outside: boolean;
  readonly hunks: readonly MaviHunk[];
}

/** What the approval card draws of a request, with nothing left out unsaid. */
export interface RequestReading {
  readonly headline: string;
  readonly command: string | null;
  readonly why: string | null;
  readonly hunks: readonly MaviHunk[];
  readonly files: readonly RequestFile[];
  readonly fields: readonly RequestField[];
  /** Fields past the ones drawn. */
  readonly moreFields: number;
  /** Fields that only identify the request. */
  readonly ids: readonly string[];
  /** Neither a command nor a change could be drawn, so the raw input must be. */
  readonly raw: boolean;
  /** An edit that names no file, so what it changes is not known. */
  readonly filesUnknown: boolean;
}

const FIELD_CHARS = 400;
const MAX_FIELDS = 40;
const OUTSIDE = "Outside this thread's folder.";
const UNKNOWN_FIELD = "Waylode does not know this field. It may change what the request can do.";

/** The fields Waylode knows beside a command or an edit; the second text is why one widens the request. */
const KNOWN_FIELDS = new Map<string, readonly [label: string, widens?: string]>([
  ["dangerouslyDisableSandbox", ["Switches the sandbox off", "Runs without the sandbox."]],
  ["grantRoot", ["Folder it asks to write in", "Asks to write anywhere in this folder."]],
  ["additionalPermissions", ["Extra permissions", "Asks for permissions the thread does not have."]],
  ["networkApprovalContext", ["Network access", "Asks to use the network."]],
  ["proposedNetworkPolicyAmendments", ["Network rules", "Asks to use the network."]],
  ["run_in_background", ["Keeps running in the background"]],
  ["timeout", ["Time limit in milliseconds"]],
  ["blocked_path", ["Path it was held back from", "Asks to reach this path."]],
  ["cwd", ["Runs in"]],
  ["reason", ["Reason"]],
  ["decision_reason", ["Why it asks"]],
  ["agent_id", ["Asked by"]],
  ["description", ["Description"]],
  ["collision_warning", ["Other agents' work"]],
  ["replace_all", ["Replaces every match"]],
  ["edit_mode", ["Change to the cell"]],
  ["cell_id", ["Cell"]],
  ["cell_type", ["Kind of cell"]],
  ["summary", ["Summary"]],
  ["title", ["Title"]],
  ["kind", ["Kind"]],
  ["options", ["Answers the agent offers"]],
  ["locations", ["Places it names"]],
  ["raw_input", ["Input as the agent sent it"]],
  ["method", ["Method"]],
  ["thread_id", ["Thread"]],
  ["turn_id", ["Turn"]],
  ["input_sha256", ["Checksum"]],
]);

/** The host's names for a Codex request. Only values shaped like an id are taken for one. */
const ID_FIELDS = new Set(["method", "thread_id", "turn_id", "input_sha256"]);
const ID_VALUE = /^[A-Za-z0-9_./:-]{0,128}$/;

/** `value` as JSON to read; says so when it is nested too deep to write out. */
export function jsonText(value: unknown): string {
  try {
    return JSON.stringify(value, null, 2) ?? "";
  } catch {
    return "Nested too deep to show.";
  }
}

/** More lines than this may not fit in a box of a request. */
const LINES_IN_VIEW = 10;

/**
 * What to say below a scrolling box that holds `text`, or null when it is
 * short. Empty lines count. `cut` says that the box holds only the start.
 */
export function scrollNote(text: string, cut = false): string | null {
  // A line break at the very end starts no line that a box draws.
  const lines = text.replace(/\n$/, "").split("\n").length;
  if (lines <= LINES_IN_VIEW) return null;
  const count = lines.toLocaleString();
  return cut ? `The part shown has ${count} lines. Scroll to read all of them.` : `${count} lines. Scroll to read all of them.`;
}

/** Whether `path` leaves `root`. A relative path stays inside unless it climbs. */
function leaves(root: string | null, path: string): boolean {
  if (path.split(/[\\/]/).includes("..")) return true;
  if (!root || !/^(?:[A-Za-z]:|[\\/]|~(?:[\\/]|$))/.test(path)) return false;
  return relativeTo(path, root) === null && relativeTo(`${path}/.`, root) === null;
}

function requestField(name: string, value: unknown, outside = false, limit = FIELD_CHARS): RequestField {
  const known = KNOWN_FIELDS.get(name);
  const says = value !== null && value !== false;
  const widening = outside ? OUTSIDE : says ? (known?.[1] ?? null) : null;
  const whole = typeof value === "string" && value.trim() ? value : jsonText(value);
  // A cut never leaves half of a character.
  const text = whole.length > limit ? whole.slice(0, limit).replace(/[\ud800-\udbff]$/, "") : whole;
  return {
    name,
    label: known?.[0] ?? null,
    text,
    cutFrom: text.length < whole.length ? whole.length : null,
    caution: widening ?? (known || !says ? null : UNKNOWN_FIELD),
    widens: widening !== null,
  };
}

/** What widens the request comes first, so that no number of others hides it. */
function widestFirst(fields: readonly RequestField[]): RequestField[] {
  return [...fields.filter((field) => field.widens), ...fields.filter((field) => !field.widens)];
}

const ACTIONS = new Map<string, RequestFile["action"]>([
  ["add", "Add"],
  ["create", "Add"],
  ["delete", "Delete"],
  ["update", "Edit"],
  ["modify", "Edit"],
]);
const FILE_FIELDS = new Set(["path", "file_path", "filePath", "kind", "type", "move_path", "diff", "unified_diff", "content"]);

/** One listed change, or null when any part of it is not understood. */
function listedFile(path: unknown, change: JsonRecord | null, root: string | null): RequestFile | null {
  if (typeof path !== "string" || !path.trim() || !change) return null;
  if (missingFrom(change, FILE_FIELDS).length) return null;
  const kind = asRecord(change.kind);
  if (kind && missingFrom(kind, new Set(["type", "move_path"])).length) return null;
  // One fact said twice, in ways that may differ, is not understood either.
  const given = (...values: unknown[]) => values.filter((value) => value !== undefined && value !== null);
  if (given(change.path, change.file_path, change.filePath).some((named) => named !== path)) return null;
  if (given(change.kind, change.type).length > 1 || given(kind?.move_path, change.move_path).length > 1) return null;
  const type = kind ? kind.type : (change.kind ?? change.type ?? "update");
  const action = typeof type === "string" ? ACTIONS.get(type) : undefined;
  const move = kind?.move_path ?? change.move_path ?? null;
  const texts = given(change.diff, change.unified_diff, change.content);
  const text = texts[0] ?? "";
  if (!action || (move !== null && typeof move !== "string") || texts.length > 1 || typeof text !== "string") return null;
  const lines = text.split("\n");
  if (lines[lines.length - 1] === "") lines.pop();
  // A new or deleted file comes as its text; any other change as a diff, whose
  // own headers are drawn too so that no line of it goes missing.
  const whole = action !== "Edit" && !/^@@ /m.test(text) ? (action === "Add" ? "+" : "-") : null;
  const drawn = lines.map((line) => (whole ? whole + line : /^[-+ ]/.test(line) ? line : ` ${line}`));
  return {
    path,
    action,
    movedTo: move,
    outside: leaves(root, path) || (move !== null && leaves(root, move)),
    hunks: drawn.length ? [{ oldStart: 0, oldLines: 0, newStart: 0, newLines: 0, lines: drawn }] : [],
  };
}

/** The files of a request that lists its changes, or null unless each one is understood. */
function listedFiles(changes: unknown, root: string | null): RequestFile[] | null {
  const entries: (readonly [unknown, unknown])[] = Array.isArray(changes)
    ? changes.map((change) => {
        const entry = asRecord(change);
        return [entry?.path ?? entry?.file_path ?? entry?.filePath, change] as const;
      })
    : Object.entries(asRecord(changes) ?? {});
  const files: RequestFile[] = [];
  for (const [path, change] of entries) {
    const file = listedFile(path, asRecord(change), root);
    if (!file) return null;
    files.push(file);
  }
  // A file outside the folder comes first, so that a long list cannot hide it.
  return files.length ? [...files.filter((file) => file.outside), ...files.filter((file) => !file.outside)] : null;
}

/**
 * What the approval card draws of a request. Every field of a command or an
 * edit is drawn, listed in `fields` or `ids`, or counted in `moreFields`; any
 * other tool's input is shown raw, as its arguments are its own. What the
 * request says beside its input is listed in full for every tool: the whole
 * request that the card offers is the input alone.
 */
export function readRequest(tool: Pick<ToolItem, "name" | "input" | "approval">, root: string | null): RequestReading {
  const { name, input } = tool;
  const beside = Object.entries(tool.approval?.beside ?? {}).map(([key, value]) => requestField(key, value, false, Infinity));
  if (name !== "Bash" && !isEditTool(name)) {
    return { headline: `Use ${name}?`, command: null, why: null, hunks: [], files: [], fields: widestFirst(beside), moreFields: 0, ids: [], raw: true, filesUnknown: false };
  }
  const summary = describe(name, input, root ?? "", []);
  const files = listedFiles(input.changes, root) ?? [];
  const drawnPaths = new Set<unknown>(files.map((file) => file.path));
  const drawnHunks = summary.hunks.some((hunk) => hunk.lines.length);
  const raw = summary.subject === null && !drawnHunks && !files.length;

  const fields: RequestField[] = [];
  const ids: string[] = [];
  const path = isEditTool(name) ? (textOf(input.file_path) ?? textOf(input.notebook_path) ?? textOf(input.path)) : null;
  if (path && leaves(root, path)) fields.push({ ...requestField("file_path", path, true), label: "File" });
  if (summary.cwd) fields.push(requestField("cwd", summary.cwd, leaves(root, summary.cwd)));

  const passedOn = asRecord(input.unread_fields);
  /** One the host itself did not read, so it is never passed off as an ordinary one. */
  const unread = (key: string, value: unknown) => {
    const field = requestField(key, value);
    fields.push({ ...field, caution: field.caution ?? UNKNOWN_FIELD });
  };
  const isDrawn = (key: string, value: unknown): boolean => {
    if (key === "changes") return files.length > 0;
    if (key === "files") return Array.isArray(value) && value.every((file) => drawnPaths.has(file));
    // The host repeats the command, the reason or the method here.
    if (key === "summary") return value === summary.subject || value === summary.why || value === input.method;
    return false;
  };
  for (const key of summary.unshown) {
    const value = input[key];
    if (isDrawn(key, value)) continue;
    if (ID_FIELDS.has(key) && typeof value === "string" && ID_VALUE.test(value)) {
      ids.push(key);
    } else if (key === "unread_fields" && passedOn) {
      for (const [inner, innerValue] of Object.entries(passedOn)) unread(inner, innerValue);
    } else if (key === "unread" && Array.isArray(value) && value.every((item) => typeof item === "string")) {
      for (const inner of value as string[]) {
        if (!passedOn || !Object.hasOwn(passedOn, inner)) unread(inner, "Its value was not passed on.");
      }
    } else {
      fields.push(requestField(key, value));
    }
  }
  // An agent's own input can sit one level down, with the same fields in it.
  const nested = asRecord(input.raw_input);
  for (const [key, value] of Object.entries(nested ?? {})) {
    const field = requestField(key, value, key === "cwd" && typeof value === "string" && leaves(root, value));
    if (field.widens) fields.push(field);
  }

  const ordered = widestFirst(fields);
  const listed = raw ? ordered.filter((field) => field.widens || field.name === "collision_warning") : ordered;
  const headline = files.length && !path ? `Edit ${files.length === 1 ? shortPath(files[0]!.path, root) : `${files.length} files`}?` : summary.headline;
  return {
    headline: name === "Bash" ? "Run a command?" : headline,
    command: summary.subject,
    why: summary.why,
    hunks: drawnHunks ? summary.hunks : [],
    files,
    fields: widestFirst([...beside, ...listed.slice(0, MAX_FIELDS)]),
    moreFields: Math.max(0, listed.length - MAX_FIELDS),
    ids: raw ? [] : ids,
    raw,
    filesUnknown: raw && path === null && isEditTool(name),
  };
}
