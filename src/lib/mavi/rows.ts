// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Timeline items → display rows. Consecutive tool calls collapse into one
 * group row with a verb summary ("Read 3 files · Edited 2 files"), so a turn
 * reads as what the agent did rather than a wall of calls. Four rules keep
 * the collapse honest:
 * - a call waiting for permission is never folded: it is its own row;
 * - a failed or denied call marks the group, and the mark survives collapse;
 * - edits are never invisible: the group carries the files it edited;
 * - a subagent's calls sit under the call that started it, at any depth, and
 *   their failures and edits mark the group too.
 */
import { isQuestionTool } from "./questions";
import { currentMutationEpoch, lowestMutatedIndexSince } from "./mutationTracker";
import type { TimelineItem, ToolItem } from "./types";

export type Row =
  | { readonly kind: "item"; readonly key: string; readonly item: Exclude<TimelineItem, ToolItem> }
  | { readonly kind: "approval"; readonly key: string; readonly tool: ToolItem }
  | { readonly kind: "question"; readonly key: string; readonly tool: ToolItem }
  | {
      readonly kind: "tools";
      readonly key: string;
      readonly tools: readonly ToolItem[];
      /** A subagent's calls, by the id of the call that started it. */
      readonly childrenByParent: ReadonlyMap<string, readonly ToolItem[]>;
      readonly summary: string;
      readonly failed: number;
      readonly running: ToolItem | null;
      readonly editedFiles: readonly string[];
    };

export type ToolVerb = "read" | "edit" | "command" | "search" | "web" | "agent" | "plan" | "ask" | "other";

const EDIT_TOOLS = new Set(["Edit", "MultiEdit", "Write", "NotebookEdit"]);

export function verbOf(name: string): ToolVerb {
  if (name === "Read" || name === "NotebookRead") return "read";
  if (EDIT_TOOLS.has(name)) return "edit";
  if (name === "Bash" || name === "BashOutput" || name === "KillShell" || name === "KillBash") return "command";
  if (name === "Grep" || name === "Glob" || name === "LS") return "search";
  if (name === "WebFetch" || name === "WebSearch") return "web";
  if (name === "Task" || name === "Agent") return "agent";
  if (name === "TodoWrite" || name === "ExitPlanMode" || name === "EnterPlanMode") return "plan";
  if (name === "AskUserQuestion") return "ask";
  return "other";
}

export function isEditTool(name: string): boolean {
  return EDIT_TOOLS.has(name);
}

/** The file a tool call is about, when it names one. */
export function toolPath(tool: ToolItem): string | null {
  const input = tool.input;
  const candidate = input.file_path ?? input.notebook_path ?? input.path;
  return typeof candidate === "string" && candidate ? candidate : null;
}

/**
 * `path` relative to `root` with `/` separators, or null when it lies outside.
 * Claude Code reports Windows paths with `\` and git with `/`, so both are
 * compared as one; a drive-letter or UNC root is compared without case, as
 * Windows does.
 */
export function relativeTo(path: string, root: string): string | null {
  const norm = (p: string) => p.replace(/\\/g, "/");
  const base = norm(root).replace(/\/+$/, "");
  const full = norm(path);
  if (!base || full.length <= base.length + 1 || full[base.length] !== "/") return null;
  const windows = /^[A-Za-z]:\//.test(base) || base.startsWith("//");
  const head = full.slice(0, base.length);
  if (windows ? head.toLowerCase() !== base.toLowerCase() : head !== base) return null;
  return full.slice(base.length + 1);
}

export function shortPath(path: string, root: string | null): string {
  return (root && relativeTo(path, root)) || path;
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/**
 * Extracts `<server>` and `<tool>` from a Claude Code MCP tool identifier
 * (`mcp__<server>__<tool>`), or null for non-MCP tools.
 */
export function parseMcpToolName(name: string): { readonly server: string; readonly tool: string } | null {
  const match = /^mcp__(.+?)__(.+)$/.exec(name);
  if (!match) return null;
  return { server: match[1]!, tool: match[2]! };
}

/** One phrase per verb, in the order the agent first did each. */
export function summarize(tools: readonly ToolItem[]): string {
  const order: ToolVerb[] = [];
  const counts = new Map<ToolVerb, number>();
  const files = new Map<ToolVerb, Set<string>>();
  const others = new Set<string>();
  for (const tool of tools) {
    const verb = verbOf(tool.name);
    if (!counts.has(verb)) order.push(verb);
    counts.set(verb, (counts.get(verb) ?? 0) + 1);
    const path = toolPath(tool);
    if (path) {
      const set = files.get(verb) ?? new Set();
      set.add(path);
      files.set(verb, set);
    }
    if (verb === "other") {
      const mcp = parseMcpToolName(tool.name);
      others.add(mcp ? `${mcp.server}:${mcp.tool}` : tool.name);
    }
  }
  return order
    .map((verb) => {
      const n = counts.get(verb)!;
      const f = files.get(verb)?.size ?? n;
      switch (verb) {
        case "read":
          return `Read ${plural(f, "file", "files")}`;
        case "edit":
          return `Edited ${plural(f, "file", "files")}`;
        case "command":
          return `Ran ${plural(n, "command", "commands")}`;
        case "search":
          return `Searched ${n === 1 ? "once" : `${n} times`}`;
        case "web":
          return `Looked up ${plural(n, "page", "pages")}`;
        case "agent":
          return `Ran ${plural(n, "subagent", "subagents")}`;
        case "plan":
          return "Updated the plan";
        case "ask":
          return "Asked a question";
        default:
          return `Used ${[...others].slice(0, 3).join(", ")}`;
      }
    })
    .join(" · ");
}

/** A one-line description of one call, for the expanded group. */
export function describeTool(tool: ToolItem, root: string | null): string {
  const input = tool.input;
  const path = toolPath(tool);
  const shown = path ? shortPath(path, root) : null;
  switch (tool.name) {
    case "Bash":
      return typeof input.command === "string" ? input.command : "Command";
    case "Grep":
      return `${typeof input.pattern === "string" ? input.pattern : ""}${typeof input.path === "string" ? ` in ${shortPath(input.path, root)}` : ""}`;
    case "Glob":
      return typeof input.pattern === "string" ? input.pattern : "Glob";
    case "WebFetch":
      return typeof input.url === "string" ? input.url : "Fetch";
    case "WebSearch":
      return typeof input.query === "string" ? input.query : "Search";
    case "Task":
    case "Agent":
      return typeof input.description === "string" ? input.description : "Subagent";
    default:
      if (shown) return shown;
      if (tool.partialInput) {
        const match = /"(?:file_path|command|pattern)"\s*:\s*"([^"]*)/.exec(tool.partialInput);
        if (match) return shortPath(match[1]!, root);
      }
      return tool.name;
  }
}

const MAX_INPUT_CHARS = 3000;

/** What a call was given, as far as it has arrived; "" when that is nothing and its output says the rest. */
export function toolInputText(tool: Pick<ToolItem, "input" | "partialInput" | "result">): string {
  const text = Object.keys(tool.input).length ? JSON.stringify(tool.input, null, 2) : tool.partialInput || (tool.result ? "" : "{}");
  return text.length > MAX_INPUT_CHARS ? `${text.slice(0, MAX_INPUT_CHARS)}\n…` : text;
}

function lastRunning(tools: readonly ToolItem[]): ToolItem | null {
  for (let i = tools.length - 1; i >= 0; i--) {
    const tool = tools[i]!;
    if (tool.status === "running" && !tool.background) return tool;
  }
  return null;
}

type ItemRow = Extract<Row, { kind: "item" }>;
type ToolsRow = Extract<Row, { kind: "tools" }>;

/** What a tools row's text and marks are made from; the reducer replaces `input` whole, never in place. */
type ToolFacts = Pick<ToolItem, "name" | "input" | "status" | "background">;

/**
 * Rows already built, by the item each starts with. A long thread is rowed
 * again for every new call or result, and handing back the same row object
 * lets the page skip each row nothing touched. A row is reused only after
 * everything it was made from is read again and found the same, so a late
 * result in an old turn still replaces its row.
 */
const itemRows = new WeakMap<TimelineItem, ItemRow>();
const toolRows = new WeakMap<
  ToolItem,
  { row: ToolsRow; root: string | null; all: readonly ToolItem[]; facts: readonly ToolFacts[] }
>();

function itemRow(item: ItemRow["item"]): ItemRow {
  let row = itemRows.get(item);
  if (!row) {
    row = { kind: "item", key: item.id, item };
    itemRows.set(item, row);
  }
  return row;
}

/** Subagent calls by the call that started them, leaving out open requests and calls whose starter is not in the list. */
function nestedCalls(items: readonly TimelineItem[]): ReadonlyMap<string, readonly ToolItem[]> {
  const nested = new Map<string, ToolItem[]>();
  const seen = new Set<string>();
  for (const item of items) {
    if (item.kind !== "tool" || item.approval?.state === "open") continue;
    // A call always comes after the one that started it, so this cannot loop.
    if (item.parentId && seen.has(item.parentId)) {
      const siblings = nested.get(item.parentId);
      if (siblings) siblings.push(item);
      else nested.set(item.parentId, [item]);
    }
    if (!isQuestionTool(item)) seen.add(item.id);
  }
  return nested;
}

function toolsRow(
  key: string,
  tools: readonly ToolItem[],
  nested: ReadonlyMap<string, readonly ToolItem[]>,
  root: string | null,
): ToolsRow {
  // The group's own calls first, then everything below them.
  const all = [...tools];
  const childrenByParent = new Map<string, readonly ToolItem[]>();
  if (nested.size) {
    for (const tool of all) {
      const children = nested.get(tool.id);
      if (!children) continue;
      childrenByParent.set(tool.id, children);
      all.push(...children);
    }
  }
  const kept = toolRows.get(tools[0]!);
  if (
    kept &&
    kept.root === root &&
    kept.row.key === key &&
    kept.row.tools.length === tools.length &&
    kept.all.length === all.length &&
    all.every((tool, i) => {
      const was = kept.facts[i]!;
      return (
        kept.all[i] === tool &&
        was.status === tool.status &&
        was.background === tool.background &&
        was.input === tool.input &&
        was.name === tool.name
      );
    })
  ) {
    return kept.row;
  }
  const edited: string[] = [];
  for (const tool of all) {
    const path = toolPath(tool);
    if (path && isEditTool(tool.name)) {
      const short = shortPath(path, root);
      if (!edited.includes(short)) edited.push(short);
    }
  }
  const row: ToolsRow = {
    kind: "tools",
    key,
    tools,
    childrenByParent,
    summary: summarize(tools),
    failed: all.filter((t) => t.status === "error" || t.status === "denied").length,
    running: lastRunning(tools),
    editedFiles: edited,
  };
  toolRows.set(tools[0]!, {
    row,
    root,
    all,
    facts: all.map(({ name, input, status, background }) => ({ name, input, status, background })),
  });
  return row;
}

interface RowsPrefixCache {
  root: string | null;
  len: number;
  headRef: TimelineItem | undefined;
  tailRef: TimelineItem | undefined;
  epoch: number;
  rows: Row[];
  /** Tools in the trailing open group (already pushed as `rows[rows.length - 1]` when non-empty). */
  openGroup: ToolItem[];
  anchor: string;
  /** Group counter BEFORE `openGroup` was emitted. */
  nthBeforeOpenGroup: number;
  seenToolIds: Set<string>;
  nested: Map<string, ToolItem[]>;
}

const rowsPrefixCache = new WeakMap<readonly TimelineItem[], RowsPrefixCache>();

function fullToRows(items: readonly TimelineItem[], root: string | null, epoch: number): Row[] {
  const nested = nestedCalls(items) as Map<string, ToolItem[]>;
  const seenToolIds = new Set<string>();
  const attached = new Set<ToolItem>();
  for (const item of items) {
    if (item.kind === "tool" && item.approval?.state !== "open" && !isQuestionTool(item)) {
      seenToolIds.add(item.id);
    }
  }
  for (const calls of nested.values()) for (const call of calls) attached.add(call);

  const rows: Row[] = [];
  let group: ToolItem[] = [];
  // A group's key names the message row before it and its place after that
  // row, not its first tool: an answered request that joins the group must
  // not rename it (that would collapse a group the reader had opened).
  let anchor = "start";
  let nth = 0;
  let openGroup: ToolItem[] = [];
  let nthBeforeOpenGroup = 0;

  const close = (isFinal: boolean) => {
    if (!group.length) {
      if (isFinal) {
        openGroup = [];
        nthBeforeOpenGroup = nth;
      }
      return;
    }
    const groupNth = nth++;
    rows.push(toolsRow(`g:${anchor}:${groupNth}`, group, nested, root));
    if (isFinal) {
      openGroup = group;
      nthBeforeOpenGroup = groupNth;
    } else {
      group = [];
    }
  };

  for (const item of items) {
    if (item.kind === "tool") {
      // An open request is always shown, a subagent's too: hiding it would
      // leave the agent waiting on an answer nobody can give.
      if (item.approval?.state === "open") {
        close(false);
        rows.push({ kind: "approval", key: `a:${item.id}`, tool: item });
        continue;
      }
      // Other subagent calls belong to their Task row, not the main flow. One
      // whose Task is gone from the list stays in the flow, or it would be lost.
      if (attached.has(item)) continue;
      // A question and its answer are the conversation, not tool noise.
      if (isQuestionTool(item)) {
        close(false);
        rows.push({ kind: "question", key: `q:${item.id}`, tool: item });
        continue;
      }
      group.push(item);
      continue;
    }
    // `streaming` first: a thought still arriving is a row whatever it says, so
    // its deltas need not rebuild the rows.
    if (item.kind === "thinking" && !item.streaming && !item.text.trim()) {
      // A finished thought with nothing to show: keep the group together.
      continue;
    }
    close(false);
    rows.push(itemRow(item));
    anchor = item.id;
    nth = 0;
  }
  close(true);

  rowsPrefixCache.set(items, {
    root,
    len: items.length,
    headRef: items[0],
    tailRef: items[items.length - 1],
    epoch,
    rows,
    openGroup,
    anchor,
    nthBeforeOpenGroup,
    seenToolIds,
    nested,
  });
  return rows;
}

/** Items → rows. Thinking with no visible text folds into its neighbours' flow as its own small row. */
export function toRows(items: readonly TimelineItem[], root: string | null): Row[] {
  const epoch = currentMutationEpoch(items);
  const cached = rowsPrefixCache.get(items);
  if (
    cached &&
    cached.root === root &&
    items.length >= cached.len &&
    (cached.len === 0 || (items[0] === cached.headRef && items[cached.len - 1] === cached.tailRef)) &&
    lowestMutatedIndexSince(items, cached.epoch) >= cached.len
  ) {
    if (items.length === cached.len) {
      return cached.rows;
    }
    // Check if any newly appended tail item nests under an existing tool; if so, fall back to full scan.
    for (let i = cached.len; i < items.length; i++) {
      const item = items[i]!;
      if (item.kind === "tool" && item.approval?.state !== "open" && item.parentId && cached.seenToolIds.has(item.parentId)) {
        return fullToRows(items, root, epoch);
      }
    }

    const rows = cached.rows.slice();
    let group: ToolItem[];
    let nth: number;
    if (cached.openGroup.length > 0) {
      rows.pop();
      group = cached.openGroup.slice();
      nth = cached.nthBeforeOpenGroup;
    } else {
      group = [];
      nth = cached.nthBeforeOpenGroup;
    }
    let anchor = cached.anchor;
    let openGroup: ToolItem[] = [];
    let nthBeforeOpenGroup = nth;

    const close = (isFinal: boolean) => {
      if (!group.length) {
        if (isFinal) {
          openGroup = [];
          nthBeforeOpenGroup = nth;
        }
        return;
      }
      const groupNth = nth++;
      rows.push(toolsRow(`g:${anchor}:${groupNth}`, group, cached.nested, root));
      if (isFinal) {
        openGroup = group;
        nthBeforeOpenGroup = groupNth;
      } else {
        group = [];
      }
    };

    for (let i = cached.len; i < items.length; i++) {
      const item = items[i]!;
      if (item.kind === "tool") {
        if (item.approval?.state === "open") {
          close(false);
          rows.push({ kind: "approval", key: `a:${item.id}`, tool: item });
          continue;
        }
        if (item.parentId && cached.seenToolIds.has(item.parentId)) {
          return fullToRows(items, root, epoch);
        }
        if (!isQuestionTool(item)) {
          cached.seenToolIds.add(item.id);
        } else {
          close(false);
          rows.push({ kind: "question", key: `q:${item.id}`, tool: item });
          continue;
        }
        group.push(item);
        continue;
      }
      if (item.kind === "thinking" && !item.streaming && !item.text.trim()) {
        continue;
      }
      close(false);
      rows.push(itemRow(item));
      anchor = item.id;
      nth = 0;
    }
    close(true);

    cached.len = items.length;
    cached.headRef = items[0];
    cached.tailRef = items[items.length - 1];
    cached.epoch = epoch;
    cached.rows = rows;
    cached.openGroup = openGroup;
    cached.anchor = anchor;
    cached.nthBeforeOpenGroup = nthBeforeOpenGroup;
    return rows;
  }

  return fullToRows(items, root, epoch);
}
