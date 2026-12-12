/**
 * Timeline items → display rows. Consecutive tool calls collapse into one
 * group row with a verb summary ("Read 3 files · Edited 2 files"), so a turn
 * reads as what the agent did rather than a wall of calls. Three rules keep
 * the collapse honest:
 * - a call waiting for permission is never folded: it is its own row;
 * - a failed or denied call marks the group, and the mark survives collapse;
 * - edits are never invisible: the group carries the files it edited.
 */
import { isQuestionTool } from "./questions";
import type { TimelineItem, ToolItem } from "./types";

export type Row =
  | { readonly kind: "item"; readonly key: string; readonly item: Exclude<TimelineItem, ToolItem> }
  | { readonly kind: "approval"; readonly key: string; readonly tool: ToolItem }
  | { readonly kind: "question"; readonly key: string; readonly tool: ToolItem }
  | {
      readonly kind: "tools";
      readonly key: string;
      readonly tools: readonly ToolItem[];
      readonly childrenByParent: Readonly<Record<string, readonly ToolItem[]>>;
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
    if (verb === "other") others.add(tool.name.replace(/^mcp__[^_]+__/, ""));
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

/** Items → rows. Thinking with no visible text folds into its neighbours' flow as its own small row. */
function lastRunning(tools: readonly ToolItem[]): ToolItem | null {
  for (let i = tools.length - 1; i >= 0; i--) {
    const tool = tools[i]!;
    if (tool.status === "running" && !tool.background) return tool;
  }
  return null;
}

interface RowsCache {
  root: string | null;
  firstItem: TimelineItem | undefined;
  lastPrefixItem: TimelineItem | undefined;
  prefixEnd: number;
  prefixRows: Row[];
  anchor: string;
  nth: number;
  /** Ids of every tool placed in `prefixRows`, nested descendants included. */
  prefixToolIds: Set<string>;
  /** Ids in the prefix that a child call may attach under. */
  prefixAttachableIds: Set<string>;
  /** Prefix tools that name a parent, in order: indexed again once the tail's parents are known. */
  prefixChildCandidates: ToolItem[];
}

/**
 * Per-items-array prefix cache so appending or streaming at the tail only
 * scans the active tail instead of rebuilding every row from index 0.
 */
const rowsCache = new WeakMap<readonly TimelineItem[], RowsCache>();

export function toRows(items: readonly TimelineItem[], root: string | null): Row[] {
  const cached = rowsCache.get(items);
  const canReuse =
    cached !== undefined &&
    cached.root === root &&
    items.length >= cached.prefixEnd &&
    (cached.prefixEnd === 0 ||
      (items[0] === cached.firstItem && items[cached.prefixEnd - 1] === cached.lastPrefixItem));

  const start = canReuse ? cached.prefixEnd : 0;
  const rows: Row[] = canReuse ? cached.prefixRows.slice() : [];

  // Identify tools that will appear in a `tools` row (directly or as a nested
  // descendant) so child calls can be indexed by parentId, while orphaned
  // children whose parent was truncated from history fall back to the active
  // tool group. A tail group's children can sit anywhere after it, so this
  // covers the whole array, but the settled prefix is not read again: what it
  // contributes (which ids can take children, which tools name a parent) is
  // kept beside its rows, and only the tail is scanned.
  const prefixAttachableIds: Set<string> = canReuse ? cached.prefixAttachableIds : new Set();
  const prefixChildCandidates: ToolItem[] = canReuse ? cached.prefixChildCandidates : [];
  const tailAttachableIds = new Set<string>();
  const tailChildCandidates: ToolItem[] = [];
  for (let i = start; i < items.length; i++) {
    const item = items[i]!;
    if (item.kind !== "tool") continue;
    if (item.approval?.state === "open") continue;
    if (item.parentId || !isQuestionTool(item)) tailAttachableIds.add(item.id);
    if (item.parentId && item.parentId !== item.id) tailChildCandidates.push(item);
  }
  const attachable = (id: string) => prefixAttachableIds.has(id) || tailAttachableIds.has(id);

  const allChildrenByParent = new Map<string, ToolItem[]>();
  const indexChild = (item: ToolItem) => {
    const parentId = item.parentId!;
    if (!attachable(parentId)) return;
    let list = allChildrenByParent.get(parentId);
    if (!list) {
      list = [];
      allChildrenByParent.set(parentId, list);
    }
    list.push(item);
  };
  for (const item of prefixChildCandidates) indexChild(item);
  for (const item of tailChildCandidates) indexChild(item);

  // Every tool id (descendants included) placed in the reused prefix rows. A
  // tail child whose parent sits there but which is not itself placed would
  // land in a cached row's stale childrenByParent, so the cache is dropped.
  const prefixToolIds: Set<string> = canReuse ? cached.prefixToolIds : new Set();
  if (canReuse) {
    for (let i = start; i < items.length; i++) {
      const item = items[i]!;
      if (
        item.kind === "tool" &&
        item.parentId &&
        allChildrenByParent.has(item.parentId) &&
        prefixToolIds.has(item.parentId) &&
        !prefixToolIds.has(item.id)
      ) {
        rowsCache.delete(items);
        return toRows(items, root);
      }
    }
  }
  let group: ToolItem[] = [];
  // A group's key names the message row before it and its place after that
  // row, not its first tool: an answered request that joins the group must
  // not rename it (that would collapse a group the reader had opened).
  let anchor = canReuse ? cached.anchor : "start";
  let nth = canReuse ? cached.nth : 0;

  let canAdvance = true;
  let nextPrefixEnd = start;
  let nextPrefixRowCount = rows.length;
  const prefixRowCountAtStart = rows.length;
  let nextAnchor = anchor;
  let nextNth = nth;

  const checkpoint = (index: number) => {
    if (canAdvance && group.length === 0) {
      nextPrefixEnd = index + 1;
      nextPrefixRowCount = rows.length;
      nextAnchor = anchor;
      nextNth = nth;
    }
  };

  const close = () => {
    if (!group.length) return;
    const tools = group;
    const childrenByParent: Record<string, ToolItem[]> = {};
    const allInGroup: ToolItem[] = [];
    const visited = new Set<string>();
    const queue: ToolItem[] = [...tools];
    for (const tool of tools) visited.add(tool.id);
    while (queue.length > 0) {
      const current = queue.shift()!;
      allInGroup.push(current);
      const children = allChildrenByParent.get(current.id);
      if (children && children.length > 0) {
        const kept: ToolItem[] = [];
        for (const child of children) {
          if (!visited.has(child.id)) {
            visited.add(child.id);
            kept.push(child);
            queue.push(child);
          }
        }
        if (kept.length > 0) {
          childrenByParent[current.id] = kept;
        }
      }
    }
    const edited: string[] = [];
    for (const tool of allInGroup) {
      const path = toolPath(tool);
      if (path && isEditTool(tool.name)) {
        const short = shortPath(path, root);
        if (!edited.includes(short)) edited.push(short);
      }
    }
    rows.push({
      kind: "tools",
      key: `g:${anchor}:${nth++}`,
      tools,
      childrenByParent,
      summary: summarize(tools),
      failed: allInGroup.filter((t) => t.status === "error" || t.status === "denied").length,
      running: lastRunning(tools),
      editedFiles: edited,
    });
    group = [];
  };

  for (let i = start; i < items.length; i++) {
    const item = items[i]!;
    if (item.kind === "tool") {
      const openApproval = item.approval?.state === "open";
      if (item.status === "running" || openApproval) canAdvance = false;
      // An open request is always shown, a subagent's too: hiding it would
      // leave the agent waiting on an answer nobody can give.
      if (openApproval) {
        close();
        rows.push({ kind: "approval", key: `a:${item.id}`, tool: item });
        continue;
      }
      // Subagent calls whose parent is present attach under their parent's
      // Task/Agent row; orphans whose parent was truncated fall through into
      // the active group so they remain visible.
      if (item.parentId && attachable(item.parentId) && item.parentId !== item.id) {
        checkpoint(i);
        continue;
      }
      // A question and its answer are the conversation, not tool noise.
      if (!item.parentId && isQuestionTool(item)) {
        close();
        rows.push({ kind: "question", key: `q:${item.id}`, tool: item });
        checkpoint(i);
        continue;
      }
      group.push(item);
      continue;
    }
    if (item.kind === "thinking") {
      // Check `streaming` before `text` so thinking deltas never register a
      // reactive dependency on `item.text` while the block is still streaming.
      if (item.streaming) {
        canAdvance = false;
      } else {
        const hasText = item.text.trim().length > 0;
        if (!item.final && !hasText) canAdvance = false;
        if (!hasText) {
          // A finished thought with nothing to show: keep the group together.
          checkpoint(i);
          continue;
        }
      }
    }
    close();
    rows.push({ kind: "item", key: item.id, item: item as Exclude<TimelineItem, ToolItem> });
    anchor = item.id;
    nth = 0;
    checkpoint(i);
  }
  close();

  let nextPrefixToolIds = prefixToolIds;
  if (nextPrefixRowCount > prefixRowCountAtStart) {
    nextPrefixToolIds = new Set(prefixToolIds);
    for (let r = prefixRowCountAtStart; r < nextPrefixRowCount; r++) {
      const row = rows[r]!;
      if (row.kind === "tools") {
        for (const tool of row.tools) nextPrefixToolIds.add(tool.id);
        for (const list of Object.values(row.childrenByParent)) {
          for (const tool of list) nextPrefixToolIds.add(tool.id);
        }
      } else if (row.kind === "approval" || row.kind === "question") {
        nextPrefixToolIds.add(row.tool.id);
      }
    }
  }

  // Items that joined the settled prefix in this call hand their part of the
  // scan to the cache, under the same conditions the tail scan applied.
  let nextPrefixAttachableIds = prefixAttachableIds;
  let nextPrefixChildCandidates = prefixChildCandidates;
  if (nextPrefixEnd > start) {
    nextPrefixAttachableIds = new Set(prefixAttachableIds);
    nextPrefixChildCandidates = prefixChildCandidates.slice();
    for (let i = start; i < nextPrefixEnd; i++) {
      const item = items[i]!;
      if (item.kind !== "tool") continue;
      if (item.approval?.state === "open") continue;
      if (tailAttachableIds.has(item.id)) nextPrefixAttachableIds.add(item.id);
      if (item.parentId && item.parentId !== item.id) nextPrefixChildCandidates.push(item);
    }
  }

  rowsCache.set(items, {
    root,
    firstItem: items[0],
    lastPrefixItem: nextPrefixEnd > 0 ? items[nextPrefixEnd - 1] : undefined,
    prefixEnd: nextPrefixEnd,
    prefixRows: rows.slice(0, nextPrefixRowCount),
    anchor: nextAnchor,
    nth: nextNth,
    prefixToolIds: nextPrefixToolIds,
    prefixAttachableIds: nextPrefixAttachableIds,
    prefixChildCandidates: nextPrefixChildCandidates,
  });

  return rows;
}
