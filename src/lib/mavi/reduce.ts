// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Folds Claude Code's stream-json lines (and the host's `mavi_*` markers) into
 * a {@link ThreadState}. Mutates the state it is given, so a Svelte `$state`
 * proxy updates only what a line touched.
 *
 * What the wire does, as observed from Claude Code 2.1.330 (fixtures in
 * `__fixtures__/`):
 * - `stream_event` carries Anthropic deltas. Each content block also arrives
 *   whole as its own `assistant` line, several per API message id, each
 *   repeating usage. A replay (deltas are not kept) sees only those.
 * - A permission request (`control_request/can_use_tool`) arrives after its
 *   complete `tool_use`; it attaches to that tool by `tool_use_id`.
 * - `system/init` repeats every turn; it updates model and mode, nothing else.
 * - `post_turn_summary` arrives just before its `result`.
 * - `result.total_cost_usd` is cumulative; a turn's cost is the difference.
 * - Unknown line types are skipped, never an error.
 */
import { splitUnifiedPatch } from "../diff/unifiedPatch";
import { parsePatch } from "./changes";
import { MAVI_MODES } from "./client";
import { markItemMutated, markItemsTrimmed } from "./mutationTracker";
import type {
  AssistantItem,
  BackgroundTask,
  MaviAttachmentInfo,
  MaviAttachmentKind,
  MaviHunk,
  MaviMcpServer,
  MaviPluginInfo,
  PlanStep,
  NoticeItem,
  SessionRule,
  SessionRulePreview,
  ThinkingItem,
  ThreadState,
  TimelineItem,
  ToolItem,
  TurnEndItem,
  TurnSummary,
  UsageLimit,
} from "./types";

export const MAX_ITEMS = 4000;
const MAX_STDERR = 200;
const MAX_RESULT_CHARS = 16_000;

export function emptyThread(): ThreadState {
  return {
    items: [],
    turn: 0,
    conversationId: null,
    model: null,
    permissionMode: null,
    cwd: null,
    agentVersion: null,
    slashCommands: [],
    terminalSlashCommands: [],
    skills: [],
    plugins: [],
    mcpServers: [],
    activity: null,
    compacting: false,
    usageLimit: null,
    turnStartedAt: null,
    costUsd: 0,
    backgroundTasks: [],
    plan: [],
    sessionRules: [],
    lineAt: null,
    turnFiles: {},
    stderr: [],
    ended: null,
    lastSeq: 0,
  };
}

type Json = Record<string, unknown>;

function obj(value: unknown): Json | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null;
}
function str(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}
function num(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}
function arr(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/** Per-thread scratch the reducer needs but components never read. */
interface Scratch {
  /**
   * The message being streamed, per agent: the main agent under "" and each
   * subagent under its Task call's id, so their interleaved deltas never
   * write into one another's blocks.
   */
  streams: Map<string, Stream>;
  /** A `post_turn_summary` waiting for its `result`. */
  summary: TurnSummary | null;
  /** The cumulative cost at the end of the previous turn. */
  costBefore: number;
  /** Next item id number: ids never repeat, even once old items are dropped. */
  nextId: number;
  /**
   * Turns of earlier host sessions of this thread. A new session numbers its
   * turns from 1 again; this keeps them after the ones already shown.
   */
  turnBase: number;
  /** The notice of a dropped connection that is not back yet. */
  drop: { readonly id: string; readonly interrupted: boolean; readonly relay?: boolean } | null;
}

interface Stream {
  /** The API message id the current deltas belong to. */
  messageId: string | null;
  /** Delta block index → item id, for the current message. */
  blocks: Map<number, string>;
  /**
   * The open item of a stream that sends deltas alone: a Codex or ACP thread
   * sends no `message_start` or `content_block_start`, and its deltas carry
   * no block index.
   */
  bare: string | null;
}

const scratch = new WeakMap<ThreadState, Scratch>();

function streamOf(s: Scratch, parent: string | null): Stream {
  const key = parent ?? "";
  let stream = s.streams.get(key);
  if (!stream) {
    stream = { messageId: null, blocks: new Map(), bare: null };
    s.streams.set(key, stream);
  }
  return stream;
}

function scratchOf(state: ThreadState): Scratch {
  let s = scratch.get(state);
  if (!s) {
    s = { streams: new Map(), summary: null, costBefore: state.costUsd, nextId: state.items.length, turnBase: 0, drop: null };
    scratch.set(state, s);
  }
  return s;
}

/**
 * Gives `to`, the same thread in another object (a copy of `from`, or the
 * `$state` proxy made from it), the scratch `from` was reduced with. Without
 * it a message half streamed would lose the rest of its text. Scratch names
 * items by id and never holds one, so it fits either object.
 */
export function carryScratch(from: ThreadState, to: ThreadState): void {
  const s = scratchOf(from);
  const streams = new Map([...s.streams].map(([key, stream]) => [key, { ...stream, blocks: new Map(stream.blocks) }]));
  scratch.set(to, { ...s, streams });
}

/** Items dropped at once past the cap, so a long thread does not reindex per line. */
const TRIM_CHUNK = 200;

function push(state: ThreadState, item: TimelineItem): void {
  state.items.push(item);
  if (state.items.length > MAX_ITEMS) {
    state.items.splice(0, state.items.length - MAX_ITEMS + TRIM_CHUNK);
    markItemsTrimmed(state.items);
  }
}

/** A number for an item id that is unique within the thread. */
function uid(state: ThreadState): number {
  const s = scratchOf(state);
  s.nextId += 1;
  return s.nextId;
}

/**
 * The thread will be followed from a new host session (a restart without a
 * saved conversation): its turn numbers and cost restart, so this run's turns
 * are kept and the new ones are numbered after them.
 */
export function continueInNewSession(state: ThreadState): void {
  const s = scratchOf(state);
  s.turnBase = state.turn;
  s.costBefore = 0;
  s.streams.clear();
  s.summary = null;
  s.drop = null;
  state.lastSeq = 0;
  state.ended = null;
  // The old process's background tasks and plan went with it.
  state.backgroundTasks = [];
  state.plan = [];
}

function find<T extends TimelineItem["kind"]>(
  state: ThreadState,
  kind: T,
  id: string,
): Extract<TimelineItem, { kind: T }> | undefined {
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === kind && item.id === id) {
      if (kind === "tool" || kind === "thinking") markItemMutated(state.items, i);
      return item as Extract<TimelineItem, { kind: T }>;
    }
  }
  return undefined;
}

function toolById(state: ThreadState, id: string): ToolItem | undefined {
  return find(state, "tool", id);
}

function newTool(state: ThreadState, id: string, name: string, input: Json, parentId: string | null): ToolItem {
  const tool: ToolItem = {
    kind: "tool",
    id,
    turn: state.turn,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId,
    approval: null,
    background: false,
    startedAt: state.lineAt,
  };
  push(state, tool);
  return tool;
}

/**
 * The background list Claude Code now reports. A task already listed keeps
 * the time it was first seen; a new one is dated by the line that lists it.
 */
function backgroundTasks(state: ThreadState, raw: unknown): BackgroundTask[] {
  const before = new Map(state.backgroundTasks.map((task) => [task.id, task]));
  const out: BackgroundTask[] = [];
  for (const entry of arr(raw)) {
    const task = obj(entry);
    const id = str(task?.task_id) ?? str(task?.description);
    if (!task || !id) continue;
    out.push({
      id,
      description: str(task.description) ?? id,
      type: str(task.task_type) ?? "",
      since: before.get(id)?.since ?? state.lineAt,
    });
  }
  return out;
}

function planStatus(value: unknown): PlanStep["status"] {
  return value === "completed" || value === "in_progress" ? value : "pending";
}

/** A whole plan as one list: `TodoWrite`'s todos, or an ACP agent's plan entries. */
function planFrom(raw: unknown): PlanStep[] {
  const out: PlanStep[] = [];
  for (const [index, value] of arr(raw).entries()) {
    const entry = obj(value);
    const text = str(entry?.content)?.trim();
    if (!entry || !text) continue;
    out.push({ id: `step:${index}`, text, activeText: str(entry.activeForm)?.trim() || null, status: planStatus(entry.status) });
  }
  return out;
}

/**
 * Follows the plan through the call that changed it, once its result says it
 * did. Claude Code numbers a created task only in the result, and names it by
 * that number from then on.
 */
function onPlanCall(state: ThreadState, tool: ToolItem, text: string, meta: Json | null): void {
  const { input } = tool;
  if (tool.name === "TodoWrite") {
    // A subagent keeps a todo list of its own; the task list is shared.
    if (!tool.parentId) state.plan = planFrom(input.todos);
  } else if (tool.name === "TaskCreate") {
    const id = str(obj(meta?.task)?.id) ?? /^Task #(\S+) created/.exec(text)?.[1];
    const subject = str(input.subject)?.trim();
    if (!id || !subject) return;
    // A first task after everything was done starts a new plan.
    const kept = state.plan.some((step) => step.status !== "completed") ? state.plan.filter((step) => step.id !== `task:${id}`) : [];
    state.plan = [...kept, { id: `task:${id}`, text: subject, activeText: str(input.activeForm)?.trim() || null, status: "pending" }];
  } else if (tool.name === "TaskUpdate") {
    const id = `task:${str(input.taskId) ?? num(input.taskId) ?? ""}`;
    if (input.status === "deleted") {
      state.plan = state.plan.filter((step) => step.id !== id);
      return;
    }
    state.plan = state.plan.map((step) =>
      step.id !== id
        ? step
        : {
            id,
            text: str(input.subject)?.trim() || step.text,
            activeText: str(input.activeForm)?.trim() || step.activeText,
            status: input.status === undefined ? step.status : planStatus(input.status),
          },
    );
  }
}

function resultText(content: unknown): string {
  if (typeof content === "string") return content;
  return arr(content)
    .map((part) => str(obj(part)?.text) ?? (obj(part)?.type === "image" ? "[image]" : ""))
    .filter(Boolean)
    .join("\n");
}

function hunks(value: unknown): MaviHunk[] | null {
  const list = arr(value)
    .map((h) => obj(h))
    .filter((h): h is Json => !!h)
    .map((h) => ({
      oldStart: num(h.oldStart) ?? 0,
      oldLines: num(h.oldLines) ?? 0,
      newStart: num(h.newStart) ?? 0,
      newLines: num(h.newLines) ?? 0,
      lines: arr(h.lines).filter((l): l is string => typeof l === "string"),
    }));
  return list.length ? list : null;
}

/** Nothing keeps the agent waiting any more: it wrote something, or its turn is over. */
function stopWaiting(state: ThreadState, line?: Json): void {
  // A subagent writing says nothing about the agent that started it.
  if (line && str(line.parent_tool_use_id)) return;
  state.compacting = false;
  state.usageLimit = null;
}

/** "5-hour " or "weekly " for a limit the reader knows by that name, else "". */
export function limitName(type: string | null): string {
  if (type === "five_hour") return "5-hour ";
  return type === "seven_day" ? "weekly " : "";
}

function limitNotice(limit: UsageLimit): string {
  const text = `The agent hit its ${limitName(limit.type)}usage limit.`;
  if (limit.resetsAt === null) return text;
  const at = new Date(limit.resetsAt).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });
  return `${text} It resets ${at}.`;
}

/** `resets` is in Unix seconds, as the agents send it. */
function reportLimit(state: ThreadState, type: string | null, resets: number | null): void {
  state.usageLimit = { type, resetsAt: resets !== null && resets > 0 ? resets * 1000 : null };
  push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "warn", text: limitNotice(state.usageLimit) });
}

/** The text and thinking items of one API message, in arrival order. */
function unfinished<K extends "assistant" | "thinking">(
  state: ThreadState,
  kind: K,
  messageId: string,
): Extract<TimelineItem, { kind: K }> | undefined {
  // Backward over the current turn only, keeping the earliest match: a
  // message's blocks finish in the order they started.
  let found: Extract<TimelineItem, { kind: K }> | undefined;
  let foundIndex = -1;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.turn < state.turn) break;
    if (item.kind === kind && (item as AssistantItem | ThinkingItem).messageId === messageId && !(item as AssistantItem).final) {
      found = item as Extract<TimelineItem, { kind: K }>;
      foundIndex = i;
    }
  }
  if (found && kind === "thinking" && foundIndex >= 0) {
    markItemMutated(state.items, foundIndex);
  }
  return found;
}

/** Ends a stream's bare item: nothing later names it, so it is final here. */
function closeBare(state: ThreadState, stream: Stream): void {
  if (!stream.bare) return;
  const item = find(state, "assistant", stream.bare) ?? find(state, "thinking", stream.bare);
  if (item) {
    item.streaming = false;
    item.final = true;
  }
  stream.bare = null;
}

/** A text or thinking delta with no block index (see `Stream.bare`). */
function onBareDelta(state: ThreadState, stream: Stream, kind: "assistant" | "thinking", text: string): void {
  const open = stream.bare ? find(state, kind, stream.bare) : undefined;
  if (open && open.streaming && !open.final) {
    open.text += text;
    return;
  }
  closeBare(state, stream);
  const messageId = `m${uid(state)}`;
  const id = `${messageId}:b`;
  push(state, { kind, id, turn: state.turn, messageId, text, streaming: true, final: false });
  stream.messageId = messageId;
  stream.bare = id;
}

function onStreamEvent(state: ThreadState, line: Json, s: Scratch): void {
  const event = obj(line.event);
  if (!event) return;
  const parent = str(line.parent_tool_use_id);
  const stream = streamOf(s, parent);
  switch (event.type) {
    case "message_start": {
      stream.messageId = str(obj(event.message)?.id) ?? `m${uid(state)}`;
      stream.blocks.clear();
      break;
    }
    case "content_block_start": {
      const index = num(event.index) ?? 0;
      const block = obj(event.content_block);
      const messageId = stream.messageId ?? "m";
      if (!block) break;
      const id = `${messageId}:${index}`;
      // A subagent's prose and thinking belong to its Task, whose result
      // reports what it found; only its tool calls are tracked here.
      if (parent && block.type !== "tool_use") break;
      if (block.type === "text") {
        push(state, { kind: "assistant", id, turn: state.turn, messageId, text: str(block.text) ?? "", streaming: true, final: false });
        stream.blocks.set(index, id);
      } else if (block.type === "thinking") {
        push(state, { kind: "thinking", id, turn: state.turn, messageId, text: "", streaming: true, final: false });
        stream.blocks.set(index, id);
      } else if (block.type === "tool_use") {
        const toolId = str(block.id) ?? id;
        if (!toolById(state, toolId)) newTool(state, toolId, str(block.name) ?? "tool", {}, parent);
        stream.blocks.set(index, toolId);
      }
      break;
    }
    case "content_block_delta": {
      const delta = obj(event.delta);
      if (delta && num(event.index) === null && !parent) {
        if (delta.type === "text_delta") onBareDelta(state, stream, "assistant", str(delta.text) ?? "");
        else if (delta.type === "thinking_delta") onBareDelta(state, stream, "thinking", str(delta.thinking) ?? "");
        break;
      }
      const id = stream.blocks.get(num(event.index) ?? -1);
      if (!id || !delta) break;
      if (delta.type === "text_delta") {
        const item = find(state, "assistant", id);
        if (item && !item.final) item.text += str(delta.text) ?? "";
      } else if (delta.type === "thinking_delta") {
        const item = find(state, "thinking", id);
        if (item && !item.final) item.text += str(delta.thinking) ?? "";
      } else if (delta.type === "input_json_delta") {
        const tool = toolById(state, id);
        if (tool && Object.keys(tool.input).length === 0) tool.partialInput += str(delta.partial_json) ?? "";
      }
      break;
    }
    case "content_block_stop": {
      const id = stream.blocks.get(num(event.index) ?? -1);
      if (!id) break;
      const item = find(state, "assistant", id) ?? find(state, "thinking", id);
      if (item) item.streaming = false;
      break;
    }
    default:
      break;
  }
}

function onAssistant(state: ThreadState, line: Json, s: Scratch): void {
  const message = obj(line.message);
  if (!message) return;
  const parent = str(line.parent_tool_use_id);
  // A message without an id finishes the bare item its deltas opened, if any.
  const stream = str(message.id) === null ? streamOf(s, parent) : null;
  const messageId = str(message.id) ?? (stream?.bare ? stream.messageId : null) ?? `m${uid(state)}`;
  for (const raw of arr(message.content)) {
    const block = obj(raw);
    if (!block) continue;
    // A subagent's prose stays with its Task (see onStreamEvent).
    if (parent && block.type !== "tool_use") continue;
    if (block.type === "text") {
      const text = str(block.text) ?? "";
      const open = unfinished(state, "assistant", messageId);
      if (open) {
        open.text = text;
        open.streaming = false;
        open.final = true;
        if (stream?.bare === open.id) stream.bare = null;
      } else if (text.trim()) {
        push(state, { kind: "assistant", id: `${messageId}:t${uid(state)}`, turn: state.turn, messageId, text, streaming: false, final: true });
      }
    } else if (block.type === "thinking" || block.type === "redacted_thinking") {
      const text = str(block.thinking) ?? "";
      const open = unfinished(state, "thinking", messageId);
      if (open) {
        if (text) open.text = text;
        open.streaming = false;
        open.final = true;
      } else {
        push(state, { kind: "thinking", id: `${messageId}:h${uid(state)}`, turn: state.turn, messageId, text, streaming: false, final: true });
      }
    } else if (block.type === "tool_use") {
      const id = str(block.id);
      if (!id) continue;
      // Prose after this tool call is a new item, not more of the one before.
      if (stream) closeBare(state, stream);
      const input = obj(block.input) ?? {};
      const tool = toolById(state, id) ?? newTool(state, id, str(block.name) ?? "tool", input, parent);
      tool.partialInput = "";
      const asking = tool.approval?.state === "open" ? tool.approval : null;
      if (!asking) {
        tool.name = str(block.name) ?? tool.name;
        tool.input = input;
      } else if (asking.awaitsCall) {
        // The card shows what was asked. The call's own line adds only what
        // the request did not carry, and only once.
        asking.awaitsCall = false;
        tool.input = { ...input, ...tool.input };
      }
    }
  }
}

function onUser(state: ThreadState, line: Json): void {
  const message = obj(line.message);
  const meta = obj(line.tool_use_result);
  for (const raw of arr(message?.content)) {
    const block = obj(raw);
    if (!block) continue;
    if (block.type === "tool_result") {
      const id = str(block.tool_use_id);
      if (!id) continue;
      const tool = toolById(state, id) ?? newTool(state, id, "tool", {}, str(line.parent_tool_use_id));
      const text = resultText(block.content);
      tool.result = text.length > MAX_RESULT_CHARS ? `${text.slice(0, MAX_RESULT_CHARS)}\n…` : text;
      const isError = block.is_error === true;
      if (!isError) tool.status = "ok";
      else if (tool.approval?.state === "denied") tool.status = "denied";
      else if (/interrupted/i.test(text) && text.length < 200) tool.status = "interrupted";
      else tool.status = "error";
      // A tool that already ran (or was refused elsewhere) asks nothing more.
      if (tool.approval?.state === "open") tool.approval.state = "void";
      if (meta) {
        const patch = hunks(meta.structuredPatch);
        if (patch) tool.patch = patch;
        if (str(meta.backgroundTaskId)) tool.background = true;
      }
      if (!isError) onPlanCall(state, tool, text, meta);
    } else if (block.type === "text") {
      const text = str(block.text) ?? "";
      if (/^\[Request interrupted/.test(text)) {
        push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "You stopped this turn." });
      }
    }
  }
}

function parseRulePreview(raw: unknown): SessionRulePreview | null {
  const item = obj(raw);
  if (!item) return null;
  const tool = str(item.tool)?.trim();
  const kind = item.kind === "bash_prefix" || item.kind === "path_prefix" ? item.kind : null;
  const pattern = str(item.pattern)?.trim();
  const label = str(item.label)?.trim();
  if (!tool || !kind || !pattern || !label) return null;
  return { tool, kind, pattern, label };
}

function parseSessionRules(raw: unknown): SessionRule[] {
  const out: SessionRule[] = [];
  for (const entry of arr(raw)) {
    const item = obj(entry);
    if (!item) continue;
    const id = str(item.id)?.trim();
    const preview = parseRulePreview(item);
    if (!id || !preview) continue;
    out.push({ id, ...preview });
  }
  return out;
}

/** Drawn by the card itself, or, for the rules an agent suggests, never used by the host. */
const READ_FIELDS = new Set(["subtype", "tool_name", "tool_use_id", "input", "permission_suggestions"]);

/** What a request says beside its input, without what is empty or already its reason. */
function besideInput(request: Json, reason: string | null): Json | null {
  const said = Object.entries(request).filter(([key, value]) => {
    if (READ_FIELDS.has(key) || value === null || value === "") return false;
    return !((key === "description" || key === "decision_reason") && value === reason);
  });
  return said.length ? Object.fromEntries(said) : null;
}

function onControlRequest(state: ThreadState, line: Json): void {
  const request = obj(line.request);
  const requestId = str(line.request_id);
  if (!request || request.subtype !== "can_use_tool" || !requestId) return;
  const toolId = str(request.tool_use_id) ?? `req:${requestId}`;
  const sent = obj(request.input) ?? {};
  // The host withholds an input too large (or unsafe) to show; it still
  // answers with the agent's real input.
  const hidden = typeof sent.mavi_input_hidden === "string";
  const input = hidden ? {} : sent;
  const known = toolById(state, toolId);
  const ask = num(line.mavi_ask);
  // The host numbers what it holds: a line without a number is not a newer
  // request than one that has it.
  if (ask === null && known?.approval?.state === "open" && known.approval.ask !== undefined) return;
  // A call that already asked, or has ended, is asking about something else
  // under the same id: nothing of the earlier one stays on the card.
  const again = known !== undefined && (known.approval !== null || known.status !== "running");
  const awaitsCall = !again && (!known || Object.keys(known.input).length === 0);
  const tool = known ?? newTool(state, toolId, str(request.tool_name) ?? "tool", input, null);
  if (again) {
    tool.name = str(request.tool_name) ?? tool.name;
    tool.input = input;
    tool.partialInput = "";
    tool.patch = null;
    tool.result = "";
    tool.status = "running";
  } else {
    // The request's own values win: they are what an Allow approves.
    tool.input = { ...tool.input, ...input };
  }
  const rulePreview = !hidden && tool.name !== "AskUserQuestion" ? parseRulePreview(line.mavi_rule_preview) : null;
  const reason = str(request.description) ?? str(request.decision_reason);
  const beside = besideInput(request, reason);
  tool.approval = {
    requestId,
    ...(ask === null ? {} : { ask }),
    ...(awaitsCall ? { awaitsCall } : {}),
    state: "open",
    reason,
    ...(beside ? { beside } : {}),
    ...(hidden ? { hiddenBytes: num(sent.bytes) ?? 0 } : {}),
    ...(rulePreview ? { rulePreview } : {}),
  };
}

function onControlCancel(state: ThreadState, line: Json): void {
  const requestId = str(line.request_id);
  if (!requestId) return;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === "tool" && item.approval?.requestId === requestId && item.approval.state === "open") {
      item.approval.state = "void";
      markItemMutated(state.items, i);
      return;
    }
  }
}

function onResult(state: ThreadState, line: Json, s: Scratch): void {
  const subtype = str(line.subtype) ?? "unknown";
  const total = num(line.total_cost_usd);
  const cost = total === null ? null : Math.max(0, total - s.costBefore);
  if (total !== null) {
    state.costUsd = total;
    s.costBefore = total;
  }
  const interrupted = subtype === "error_during_execution";
  for (let i = 0; i < state.items.length; i++) {
    const item = state.items[i]!;
    // The host closes every request at a turn's end, one under an earlier
    // turn's call included.
    if (item.kind === "tool" && item.approval?.state === "open") {
      item.approval.state = "void";
      markItemMutated(state.items, i);
    }
    if (item.turn !== state.turn) continue;
    if (item.kind === "tool") {
      if (item.status === "running" && !item.background) {
        item.status = "interrupted";
        markItemMutated(state.items, i);
      }
    } else if (item.kind === "assistant" || item.kind === "thinking") {
      if (item.kind === "thinking" && item.streaming) markItemMutated(state.items, i);
      item.streaming = false;
    }
  }
  for (const stream of s.streams.values()) closeBare(state, stream);
  const end: TurnEndItem = {
    kind: "turn_end",
    id: `end:${state.turn}:${uid(state)}`,
    turn: state.turn,
    subtype,
    ok: subtype === "success" && line.is_error !== true,
    interrupted,
    durationMs: num(line.duration_ms),
    costUsd: cost,
    summary: s.summary,
    history: line.mavi_history === true,
  };
  s.summary = null;
  state.activity = null;
  state.turnStartedAt = null;
  stopWaiting(state);
  push(state, end);
}

function parsePlugins(raw: unknown): MaviPluginInfo[] {
  if (!Array.isArray(raw)) return [];
  const out: MaviPluginInfo[] = [];
  for (const item of raw) {
    const entry = obj(item);
    const name = entry ? str(entry.name) : null;
    if (!name) continue;
    out.push({
      name,
      source: str(entry!.source),
      version: str(entry!.version),
    });
  }
  return out;
}

function parseMcpServers(raw: unknown): MaviMcpServer[] {
  if (!Array.isArray(raw)) return [];
  const out: MaviMcpServer[] = [];
  for (const item of raw) {
    const entry = obj(item);
    const name = entry ? str(entry.name) : null;
    const status = entry ? str(entry.status) : null;
    // The list is keyed by name, so a name the agent gave twice is shown once.
    if (!name || !status || out.some((server) => server.name === name)) continue;
    const source = str(entry!.source);
    const error = str(entry!.error);
    out.push({ name, status, ...(source ? { source } : {}), ...(error ? { error } : {}) });
  }
  return out;
}

function applyExtensibilityCatalog(state: ThreadState, line: Json): void {
  if (Array.isArray(line.slash_commands)) {
    state.slashCommands = line.slash_commands.filter((name): name is string => typeof name === "string");
  }
  if (Array.isArray(line.terminal_slash_commands)) {
    state.terminalSlashCommands = line.terminal_slash_commands.filter(
      (name): name is string => typeof name === "string",
    );
  }
  if (Array.isArray(line.skills)) {
    state.skills = line.skills.filter((name): name is string => typeof name === "string");
  }
  if (Array.isArray(line.plugins)) {
    state.plugins = parsePlugins(line.plugins);
  }
  if (Array.isArray(line.mcp_servers)) {
    state.mcpServers = parseMcpServers(line.mcp_servers);
  }
}

function onSystem(state: ThreadState, line: Json, s: Scratch): void {
  switch (line.subtype) {
    case "init":
      state.conversationId = str(line.session_id) ?? state.conversationId;
      state.model = str(line.model) ?? state.model;
      state.permissionMode = str(line.permissionMode) ?? state.permissionMode;
      state.cwd = str(line.cwd) ?? state.cwd;
      state.agentVersion = str(line.claude_code_version) ?? state.agentVersion;
      applyExtensibilityCatalog(state, line);
      break;
    case "status":
      // `status` also reports a mode change (null) and each request
      // ("requesting"); only its own end, or output, ends a compaction.
      if (line.status === "compacting") state.compacting = true;
      else if (line.status === null) state.compacting = false;
      break;
    case "task_summary":
      state.activity = str(line.detail);
      break;
    case "post_turn_summary": {
      const summary: TurnSummary = {
        category: str(line.status_category) ?? "",
        detail: str(line.status_detail) ?? "",
        needsAction: str(line.needs_action) ?? "",
      };
      // Normally before its result; attach late if the result came first.
      const last = state.items[state.items.length - 1];
      if (last?.kind === "turn_end" && last.turn === state.turn && !last.summary) last.summary = summary;
      else s.summary = summary;
      break;
    }
    case "background_tasks_changed":
      state.backgroundTasks = backgroundTasks(state, line.tasks);
      break;
    case "hook_response":
      if (line.outcome && line.outcome !== "success") {
        push(state, {
          kind: "notice",
          id: `n${uid(state)}`,
          turn: state.turn,
          tone: "warn",
          text: `Hook ${str(line.hook_name) ?? ""} did not succeed${str(line.stderr) ? `: ${str(line.stderr)!.slice(0, 300)}` : "."}`,
        });
      }
      break;
    case "compact_boundary":
      state.compacting = false;
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "The agent compacted its context." });
      break;
    default:
      break;
  }
}

function parseUserAttachments(raw: unknown): MaviAttachmentInfo[] {
  const out: MaviAttachmentInfo[] = [];
  for (const entry of arr(raw)) {
    const item = obj(entry);
    if (!item) continue;
    const name = str(item.name)?.trim();
    if (!name) continue;
    const kindRaw = str(item.kind);
    const kind: MaviAttachmentKind =
      kindRaw === "image" || kindRaw === "file" || kindRaw === "directory" ? kindRaw : "file";
    const rawPath = str(item.path);
    const path = rawPath && rawPath.length > 0 ? rawPath : null;
    const rawMime = str(item.mimeType);
    const mimeType = rawMime && rawMime.length > 0 ? rawMime : null;
    const rawSize = num(item.sizeBytes);
    const sizeBytes = rawSize !== null && rawSize >= 0 ? Math.trunc(rawSize) : null;
    const rawWarning = str(item.warning)?.trim();
    out.push({
      path,
      name,
      kind,
      mimeType,
      sizeBytes,
      ...(rawWarning ? { warning: rawWarning } : {}),
    });
  }
  return out;
}

/** The files a git diff names, a rename under both its names. */
function diffPaths(diff: string): string[] {
  return splitUnifiedPatch(diff).flatMap((file) => (file.oldPath ? [file.path, file.oldPath] : [file.path]));
}

/** Whether a tool's path is one of a diff's: Codex may report the tool's as absolute, a diff's never is. */
function namesFile(paths: string[], path: string): boolean {
  return paths.some((p) => p === path || (path.startsWith("/") && path.endsWith(`/${p}`)));
}

/**
 * The agent's process or its connection is gone: nothing it had open will
 * finish or can be answered. Returns whether anything was still open.
 */
function settleLost(state: ThreadState): boolean {
  let open = state.activity !== null || state.turnStartedAt !== null;
  const s = scratchOf(state);
  s.streams.clear();
  s.summary = null;
  state.activity = null;
  state.turnStartedAt = null;
  stopWaiting(state);
  // A background task is a child of the agent's process group, which went
  // with it: none of them is still running.
  state.backgroundTasks = [];
  for (let i = 0; i < state.items.length; i++) {
    const item = state.items[i]!;
    if (item.kind === "tool") {
      if (item.approval?.state === "open") {
        item.approval.state = "void";
        markItemMutated(state.items, i);
        open = true;
      }
      if (item.status === "running" && !item.background) {
        item.status = "interrupted";
        markItemMutated(state.items, i);
        open = true;
      }
    } else if (item.kind === "assistant" || item.kind === "thinking") {
      open ||= item.streaming;
      if (item.kind === "thinking" && item.streaming) markItemMutated(state.items, i);
      item.streaming = false;
      // Text the loss cut off is as long as it will get: what comes next is new.
      item.final = true;
    }
  }
  return open;
}

/** Rewrites the open drop's notice in place, or adds it when it is not there. */
function showDrop(state: ThreadState, drop: NonNullable<Scratch["drop"]>, tone: NoticeItem["tone"], words: string): void {
  const text = drop.interrupted ? `${words} The running turn was interrupted.` : words;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === "notice" && item.id === drop.id) {
      state.items[i] = { ...item, tone, text };
      markItemMutated(state.items, i);
      return;
    }
  }
  push(state, { kind: "notice", id: drop.id, turn: state.turn, tone, text });
}

function onMavi(state: ThreadState, line: Json): void {
  switch (line.type) {
    case "mavi_user": {
      const sent = num(line.turn);
      const turn = sent === null ? state.turn + 1 : sent + scratchOf(state).turnBase;
      state.turn = Math.max(state.turn, turn);
      state.turnStartedAt = state.lineAt;
      stopWaiting(state);
      if (line.origin === "delegation") {
        // The host handing over what delegated threads reported: other agents'
        // output, folded on its own, never a bubble in the person's voice.
        push(state, { kind: "delegation_results", id: `deleg:${turn}:${uid(state)}`, turn, text: str(line.text) ?? "", at: num(line.at) });
        break;
      }
      if (line.automatic === true) {
        // A turn Claude Code started itself (a background task reporting
        // back): not the person's words, so not a message bubble.
        push(state, { kind: "notice", id: `auto:${turn}:${uid(state)}`, turn, tone: "info", text: "A background task reported back, and the agent continued." });
        break;
      }
      if (line.origin === "auto_resume") {
        push(state, { kind: "notice", id: `resume:${turn}:${uid(state)}`, turn, tone: "info", text: "The usage limit reset, and Waylode asked the agent to continue." });
        break;
      }
      const attachments = parseUserAttachments(line.attachments);
      push(state, {
        kind: "user",
        id: `u${turn}:${uid(state)}`,
        turn,
        text: str(line.text) ?? "",
        at: num(line.at),
        ...(attachments.length > 0 ? { attachments } : {}),
      });
      if (line.baseline === "unavailable") {
        push(state, { kind: "notice", id: `n${uid(state)}`, turn, tone: "warn", text: "Couldn't read the worktree's state before this turn, so changes made outside the agent's edit tools will not be listed." });
      }
      break;
    }
    case "mavi_answered": {
      const requestId = str(line.request_id);
      const ask = num(line.ask);
      const allowed = line.decision === "allow" || line.decision === "allow_session";
      const source =
        line.source === "session_rule" || line.source === "allow_session" || line.source === "manual"
          ? line.source
          : undefined;
      const ruleId = str(line.rule_id) ?? undefined;
      const ruleLabel = str(line.rule_label) ?? undefined;
      for (let i = 0; i < state.items.length; i++) {
        const item = state.items[i]!;
        // The answer to an earlier request can arrive after the next one.
        if (item.kind === "tool" && item.approval?.requestId === requestId && (ask === null || item.approval.ask === ask)) {
          item.approval.state = allowed ? "allowed" : "denied";
          if (source) item.approval.source = source;
          if (ruleId) item.approval.ruleId = ruleId;
          if (ruleLabel) item.approval.ruleLabel = ruleLabel;
          markItemMutated(state.items, i);
        }
      }
      if (source === "session_rule") {
        push(state, {
          kind: "notice",
          id: `rule:${uid(state)}`,
          turn: state.turn,
          tone: "info",
          text: ruleLabel
            ? `Auto-allowed by session rule (${ruleLabel}).`
            : ruleId
              ? `Auto-allowed by session rule (${ruleId}).`
              : "Auto-allowed by session rule.",
        });
      }
      break;
    }
    case "mavi_rules": {
      state.sessionRules = parseSessionRules(line.rules);
      break;
    }
    case "mavi_policy": {
      const requestId = str(line.request_id);
      const outcome = line.outcome;
      if (outcome !== "passed" && outcome !== "noted" && outcome !== "refused") break;
      const text = str(line.text) ?? "";
      const ask = num(line.ask);
      for (const item of state.items) {
        if (item.kind === "tool" && item.approval?.requestId === requestId && item.approval.state === "open" && (ask === null || item.approval.ask === ask)) {
          item.approval.policy = { outcome, text };
        }
      }
      // The denial that follows closes the card, so the reason is said here.
      if (outcome === "refused") {
        push(state, { kind: "notice", id: `policy:${uid(state)}`, turn: state.turn, tone: "warn", text: `Waylode denied this request. ${text}` });
      }
      break;
    }
    case "mavi_mode": {
      const mode = str(line.mode);
      if (!mode) break;
      state.permissionMode = mode;
      const label = MAVI_MODES.find((m) => m.id === mode)?.label ?? mode;
      push(state, {
        kind: "notice",
        id: `mode:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        // The backend's running turn keeps the mode it began in.
        text: line.next_turn === true ? `Permission mode changed to ${label}, from the next turn on.` : `Permission mode changed to ${label}.`,
      });
      break;
    }
    case "mavi_model": {
      const model = str(line.model) ?? null;
      state.model = model;
      push(state, {
        kind: "notice",
        id: `model:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: model ? `Model changed to ${model}.` : "Model changed to the agent's default.",
      });
      break;
    }
    case "mavi_effort": {
      const effort = str(line.effort) ?? null;
      push(state, {
        kind: "notice",
        id: `effort:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: effort ? `Reasoning effort changed to ${effort}.` : "Reasoning effort changed to the agent's default.",
      });
      break;
    }
    case "mavi_mcp_update": {
      applyExtensibilityCatalog(state, line);
      break;
    }
    case "mavi_interrupt":
      for (let i = 0; i < state.items.length; i++) {
        const item = state.items[i]!;
        if (item.kind === "tool" && item.approval?.state === "open") {
          item.approval.state = "void";
          markItemMutated(state.items, i);
        }
      }
      break;
    case "mavi_acp_plan":
      state.plan = planFrom(line.entries);
      break;
    case "mavi_codex_diff": {
      // Codex reports a file change as an `Edit` call with no result of its
      // own; this line is what says the change was made. A diff of the whole
      // turn comes without `files`, so the diff itself says which it covers.
      const files = arr(line.files).filter((f): f is string => typeof f === "string" && f.length > 0);
      const diff = str(line.diff) ?? "";
      const covered = files.length > 0 ? files : diffPaths(diff);
      let tool: ToolItem | undefined;
      let toolIdx = -1;
      for (let i = state.items.length - 1; i >= 0; i--) {
        const item = state.items[i]!;
        if (item.turn < state.turn) break;
        if (item.kind !== "tool" || item.name !== "Edit" || item.status !== "running") continue;
        // A change still waiting for an answer, or refused, was not made.
        if (item.approval && item.approval.state !== "allowed") continue;
        const path = str(item.input.file_path);
        if (path !== null && namesFile(covered, path)) {
          tool = item;
          toolIdx = i;
          break;
        }
      }
      if (!tool) break;
      tool.status = "ok";
      // A diff of several files is not one call's patch; the Changes view
      // reads those from the worktree.
      if (!tool.patch && files.length <= 1 && diff.split("\ndiff --git ").length === 1) {
        const parsed = parsePatch(diff);
        if (parsed.hunks.length > 0) tool.patch = parsed.hunks;
      }
      if (toolIdx >= 0) markItemMutated(state.items, toolIdx);
      break;
    }
    case "mavi_turn_files":
      state.turnFiles[num(line.turn) === null ? state.turn : num(line.turn)! + scratchOf(state).turnBase] = {
        available: line.available === true,
        partial: line.partial === true,
        moved: arr(line.moved)
          .map((m) => obj(m))
          .filter((m): m is Json => !!m && typeof m.path === "string")
          .map((m) => ({ path: m.path as string, code: str(m.code) ?? "" })),
        reason: str(line.reason),
      };
      break;
    case "mavi_stderr": {
      const text = str(line.text);
      if (text) {
        state.stderr.push(text);
        if (state.stderr.length > MAX_STDERR) state.stderr.shift();
      }
      break;
    }
    case "mavi_exit": {
      state.ended = str(line.exit) ?? "ended";
      state.sessionRules = [];
      settleLost(state);
      const s = scratchOf(state);
      if (s.drop) showDrop(state, s.drop, "warn", "Connection to the host lost.");
      s.drop = null;
      const clean = line.ok === true;
      const tail = arr(line.stderr).filter((l): l is string => typeof l === "string").join("\n");
      push(state, {
        kind: "notice",
        id: `n${uid(state)}`,
        turn: state.turn,
        tone: clean ? "info" : "error",
        text: clean ? "The agent ended." : `The agent ${state.ended}.${tail ? `\n${tail}` : ""}`,
      });
      break;
    }
    case "mavi_reconnecting": {
      // Sent once per attempt: one notice per drop, counting up.
      // A relay-backed session keeps the remote agent running across SSH drops,
      // so streaming pauses without settling open turns or voiding approvals.
      const s = scratchOf(state);
      const relay = line.relay === true;
      const interrupted = relay ? false : settleLost(state);
      s.drop = {
        id: s.drop?.id ?? `drop:${uid(state)}`,
        interrupted: interrupted || s.drop?.interrupted === true,
        relay,
      };
      const attempt = num(line.attempt);
      const max = num(line.max);
      const count = attempt !== null && max !== null ? ` (${attempt} of ${max})` : "";
      showDrop(state, s.drop, "warn", `Connection to the host lost; reconnecting${count}.`);
      break;
    }
    case "mavi_disconnected": {
      const s = scratchOf(state);
      const relay = line.relay === true;
      const interrupted = relay ? false : settleLost(state);
      s.drop = {
        id: s.drop?.id ?? `drop:${uid(state)}`,
        interrupted: interrupted || s.drop?.interrupted === true,
        relay,
      };
      showDrop(state, s.drop, "warn", "Connection to the host lost. Waiting to reconnect.");
      break;
    }
    case "mavi_reconnected": {
      const s = scratchOf(state);
      const liveRelay = line.relay === true;
      if (!liveRelay && s.drop?.relay) {
        const interrupted = settleLost(state);
        s.drop = { ...s.drop, interrupted: interrupted || s.drop.interrupted, relay: false };
      }
      if (s.drop) showDrop(state, s.drop, "info", "Reconnected to the host.");
      s.drop = null;
      break;
    }
    case "mavi_history": {
      if (line.available === true) {
        const turns = num(line.turns) ?? 0;
        if (turns > 0) {
          push(state, {
            kind: "notice",
            id: `history:${uid(state)}`,
            turn: 0,
            tone: "info",
            text: `Earlier in this conversation: ${turns === 1 ? "1 turn" : `${turns} turns`} from Claude Code's transcript${line.truncated === true ? ", the oldest not shown" : ""}.`,
          });
        }
      } else {
        push(state, {
          kind: "notice",
          id: `history:${uid(state)}`,
          turn: state.turn,
          tone: "info",
          text: `Earlier messages are not shown here. ${str(line.reason) ?? ""}`.trim(),
        });
      }
      break;
    }
    case "mavi_history_end":
      if ((num(line.turns) ?? 0) > 0) {
        push(state, { kind: "notice", id: `history-end:${uid(state)}`, turn: state.turn, tone: "info", text: "Continues in Manvi from here." });
      }
      break;
    case "mavi_notice": {
      const text = str(line.text);
      if (text) push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "warn", text });
      break;
    }
    // What the Codex bridge makes of the limit its agent reported.
    case "mavi_usage_limit":
      reportLimit(state, null, num(line.resets_at));
      break;
    case "mavi_guardrail_refusal": {
      const text = str(line.reason)?.trim();
      const tone = line.advisory === true ? "warn" : "error";
      if (text) push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone, text });
      break;
    }
    case "mavi_truncated":
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "warn", text: `A ${num(line.bytes) ?? "very large"}-byte line from the agent was too long to show.` });
      break;
    case "mavi_redacted":
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "A line held a credential and was withheld." });
      break;
    default:
      break;
  }
}

/**
 * Applies one line. Lines at or below `lastSeq` are skipped (replay overlap).
 * `at` is when the host received it (`MaviEntry.at_ms`), which dates the
 * tool calls and background tasks the line starts.
 */
export function applyLine(state: ThreadState, line: string, seq = 0, at: number | null = null): void {
  if (seq && seq <= state.lastSeq) return;
  if (seq) state.lastSeq = seq;
  state.lineAt = at !== null && Number.isFinite(at) && at > 0 ? at : null;
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    // Not JSON: something printed straight to stdout (a hook, a shell rc).
    if (line.trim()) {
      state.stderr.push(line.slice(0, 2000));
      if (state.stderr.length > MAX_STDERR) state.stderr.shift();
    }
    return;
  }
  const json = obj(value);
  if (!json) return;
  const s = scratchOf(state);
  const type = str(json.type) ?? "";
  if (type.startsWith("mavi_")) return onMavi(state, json);
  switch (type) {
    case "stream_event":
      stopWaiting(state, json);
      return onStreamEvent(state, json, s);
    case "assistant":
      stopWaiting(state, json);
      return onAssistant(state, json, s);
    case "user":
      return onUser(state, json);
    case "control_request":
      return onControlRequest(state, json);
    case "control_cancel_request":
      return onControlCancel(state, json);
    case "result":
      return onResult(state, json, s);
    case "system":
      return onSystem(state, json, s);
    case "rate_limit_event": {
      const info = obj(json.rate_limit_info);
      const status = str(info?.status);
      if (status === "allowed" || status === "allowed_warning") state.usageLimit = null;
      else if (status) reportLimit(state, str(info?.rateLimitType), num(info?.resetsAt));
      return;
    }
    default:
      return;
  }
}

export function applyAll(
  state: ThreadState,
  lines: Iterable<{ seq: number; line: string; at_ms?: number } | string>,
): ThreadState {
  for (const entry of lines) {
    if (typeof entry === "string") applyLine(state, entry);
    else applyLine(state, entry.line, entry.seq, entry.at_ms ?? null);
  }
  return state;
}

/** Open permission requests, oldest first. */
export function openApprovals(state: ThreadState): ToolItem[] {
  return state.items.filter((i): i is ToolItem => i.kind === "tool" && i.approval?.state === "open");
}
