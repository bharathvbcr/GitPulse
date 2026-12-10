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
import { parsePatch } from "./changes";
import { MAVI_MODES, type MaviModeId } from "./client";
import type {
  AssistantItem,
  BackgroundTask,
  MaviAttachmentInfo,
  MaviAttachmentKind,
  MaviContextTelemetry,
  MaviElementContext,
  MaviElementPickContext,
  MaviHunk,
  ThinkingItem,
  ThreadState,
  TimelineItem,
  ToolItem,
  TurnEndItem,
  TurnSummary,
  TurnWaitState,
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
    activity: null,
    rateLimit: null,
    wait: null,
    turnStartedAt: null,
    lastEventAt: null,
    costUsd: 0,
    contextTelemetry: null,
    backgroundTasks: [],
    lineAt: null,
    turnFiles: {},
    turnCheckpoints: {},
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
  /** The cumulative cost at the end of the previous turn within the current host session. */
  costBefore: number;
  /** Cumulative cost carried from earlier host sessions or transcript history. */
  costBase: number;
  /** True while costBase came from transcript history and has not been checked against the first result. */
  costBaseFromHistory: boolean;
  /** Next item id number: ids never repeat, even once old items are dropped. */
  nextId: number;
  /**
   * Turns of earlier host sessions of this thread. A new session numbers its
   * turns from 1 again; this keeps them after the ones already shown.
   */
  turnBase: number;
  /**
   * Active streaming blocks and in-flight tools keyed by `${kind}:${id}`, so
   * `content_block_delta` and tool updates avoid O(N) backward scans.
   */
  activeItems: Map<string, TimelineItem>;
}

interface Stream {
  /** The API message id the current deltas belong to. */
  messageId: string | null;
  /** Delta block index → item id, for the current message. */
  blocks: Map<number, string>;
}

const scratch = new WeakMap<ThreadState, Scratch>();

function streamOf(s: Scratch, parent: string | null): Stream {
  const key = parent ?? "";
  let stream = s.streams.get(key);
  if (!stream) {
    stream = { messageId: null, blocks: new Map() };
    s.streams.set(key, stream);
  }
  return stream;
}

function scratchOf(state: ThreadState): Scratch {
  let s = scratch.get(state);
  if (!s) {
    s = {
      streams: new Map(),
      summary: null,
      costBefore: state.costUsd,
      costBase: 0,
      costBaseFromHistory: false,
      nextId: state.items.length,
      turnBase: 0,
      activeItems: new Map(),
    };
    scratch.set(state, s);
  }
  return s;
}

/** Items dropped at once past the cap, so a long thread does not reindex per line. */
const TRIM_CHUNK = 200;

function push<T extends TimelineItem>(state: ThreadState, item: T): T {
  state.items.push(item);
  if (state.items.length > MAX_ITEMS) {
    state.items.splice(0, state.items.length - MAX_ITEMS + TRIM_CHUNK);
    scratch.get(state)?.activeItems.clear();
  }
  // Read back from `state.items` so callers receive the reactive `$state` proxy
  // when `state` is proxied, rather than the raw unproxied object literal.
  return state.items[state.items.length - 1] as T;
}

function activeKey(kind: TimelineItem["kind"], id: string): string {
  return `${kind}:${id}`;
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
  s.costBase = state.costUsd;
  s.costBaseFromHistory = false;
  s.costBefore = 0;
  s.streams.clear();
  s.activeItems.clear();
  s.summary = null;
  state.lastSeq = 0;
  state.ended = null;
  state.wait = null;
  state.turnStartedAt = null;
  // The old process's background tasks went with it.
  state.backgroundTasks = [];
}

function find<T extends TimelineItem["kind"]>(
  state: ThreadState,
  kind: T,
  id: string,
): Extract<TimelineItem, { kind: T }> | undefined {
  const cached = scratch.get(state)?.activeItems.get(activeKey(kind, id));
  if (cached && cached.kind === kind && cached.id === id) {
    return cached as Extract<TimelineItem, { kind: T }>;
  }
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === kind && item.id === id) return item as Extract<TimelineItem, { kind: T }>;
  }
  return undefined;
}

function toolById(state: ThreadState, id: string): ToolItem | undefined {
  return find(state, "tool", id);
}

function newTool(state: ThreadState, id: string, name: string, input: Json, parentId: string | null): ToolItem {
  const tool = push<ToolItem>(state, {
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
  });
  scratchOf(state).activeItems.set(activeKey("tool", id), tool);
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

/** The text and thinking items of one API message, in arrival order. */
function unfinished<K extends "assistant" | "thinking">(
  state: ThreadState,
  kind: K,
  messageId: string,
): Extract<TimelineItem, { kind: K }> | undefined {
  // Backward over the current turn only, keeping the earliest match: a
  // message's blocks finish in the order they started.
  let found: Extract<TimelineItem, { kind: K }> | undefined;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.turn < state.turn) break;
    if (item.kind === kind && (item as AssistantItem | ThinkingItem).messageId === messageId && !(item as AssistantItem).final) {
      found = item as Extract<TimelineItem, { kind: K }>;
    }
  }
  return found;
}

function sumClaudeContextTokens(usage: Json | null): number | null {
  if (!usage) return null;
  const input = num(usage.input_tokens) ?? 0;
  const cacheCreate = num(usage.cache_creation_input_tokens) ?? 0;
  const cacheRead = num(usage.cache_read_input_tokens) ?? 0;
  const total = input + cacheCreate + cacheRead;
  return total > 0 ? total : null;
}

function mergeTelemetry(state: ThreadState, patch: Partial<MaviContextTelemetry>): void {
  state.contextTelemetry = {
    ...(state.contextTelemetry ?? {}),
    ...patch,
  };
}

function onStreamEvent(state: ThreadState, line: Json, s: Scratch): void {
  const event = obj(line.event);
  if (!event) return;
  const parent = str(line.parent_tool_use_id);
  const stream = streamOf(s, parent);
  if (
    event.type === "message_start" ||
    event.type === "content_block_start" ||
    event.type === "content_block_delta"
  ) {
    state.wait = null;
  }
  switch (event.type) {
    case "message_start": {
      stream.messageId = str(obj(event.message)?.id) ?? `m${uid(state)}`;
      stream.blocks.clear();
      const used = sumClaudeContextTokens(obj(obj(event.message)?.usage));
      if (used !== null) mergeTelemetry(state, { used_tokens: used });
      break;
    }
    case "message_delta": {
      const used = sumClaudeContextTokens(obj(event.usage));
      if (used !== null) mergeTelemetry(state, { used_tokens: used });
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
        const pushed = push(state, { kind: "assistant", id, turn: state.turn, messageId, text: str(block.text) ?? "", streaming: true, final: false });
        s.activeItems.set(activeKey("assistant", id), pushed);
        stream.blocks.set(index, id);
      } else if (block.type === "thinking") {
        const pushed = push(state, { kind: "thinking", id, turn: state.turn, messageId, text: "", streaming: true, final: false });
        s.activeItems.set(activeKey("thinking", id), pushed);
        stream.blocks.set(index, id);
      } else if (block.type === "tool_use") {
        const toolId = str(block.id) ?? id;
        const tool = toolById(state, toolId) ?? newTool(state, toolId, str(block.name) ?? "tool", {}, parent);
        s.activeItems.set(activeKey("tool", toolId), tool);
        stream.blocks.set(index, toolId);
      }
      break;
    }
    case "content_block_delta": {
      const index = num(event.index) ?? 0;
      const delta = obj(event.delta);
      if (!delta) break;
      const id = stream.blocks.get(index);
      if (delta.type === "text_delta") {
        if (parent) break;
        let item = id ? find(state, "assistant", id) : undefined;
        if (!item || item.final) {
          if (id) {
            const prevThinking = find(state, "thinking", id);
            if (prevThinking) prevThinking.streaming = false;
          }
          const messageId = stream.messageId ?? (stream.messageId = `m${uid(state)}`);
          const newId = `${messageId}:${index}:${uid(state)}`;
          item = { kind: "assistant", id: newId, turn: state.turn, messageId, text: "", streaming: true, final: false };
          push(state, item);
          stream.blocks.set(index, newId);
        }
        item.text += str(delta.text) ?? "";
      } else if (delta.type === "thinking_delta") {
        if (parent) break;
        let item = id ? find(state, "thinking", id) : undefined;
        if (!item || item.final) {
          if (id) {
            const prevAssistant = find(state, "assistant", id);
            if (prevAssistant) prevAssistant.streaming = false;
          }
          const messageId = stream.messageId ?? (stream.messageId = `m${uid(state)}`);
          const newId = `${messageId}:${index}:${uid(state)}`;
          item = { kind: "thinking", id: newId, turn: state.turn, messageId, text: "", streaming: true, final: false };
          push(state, item);
          stream.blocks.set(index, newId);
        }
        item.text += str(delta.thinking) ?? "";
      } else if (delta.type === "input_json_delta") {
        if (!id) break;
        const tool = toolById(state, id);
        if (tool && Object.keys(tool.input).length === 0) tool.partialInput += str(delta.partial_json) ?? "";
      }
      break;
    }
    case "content_block_stop": {
      const id = stream.blocks.get(num(event.index) ?? -1);
      if (!id) break;
      const item = find(state, "assistant", id) ?? find(state, "thinking", id);
      if (item) {
        item.streaming = false;
        s.activeItems.delete(activeKey(item.kind, id));
      }
      break;
    }
    default:
      break;
  }
}

function onAssistant(state: ThreadState, line: Json, s: Scratch): void {
  const message = obj(line.message);
  if (!message) return;
  const used = sumClaudeContextTokens(obj(message.usage));
  if (used !== null) mergeTelemetry(state, { used_tokens: used });
  state.wait = null;
  const parent = str(line.parent_tool_use_id);
  const explicitId = str(message.id);
  const stream = streamOf(s, parent);
  const messageId = explicitId ?? stream.messageId ?? `m${uid(state)}`;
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
        scratch.get(state)?.activeItems.delete(activeKey("assistant", open.id));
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
        scratch.get(state)?.activeItems.delete(activeKey("thinking", open.id));
      } else {
        push(state, { kind: "thinking", id: `${messageId}:h${uid(state)}`, turn: state.turn, messageId, text, streaming: false, final: true });
      }
    } else if (block.type === "tool_use") {
      const id = str(block.id);
      if (!id) continue;
      const input = obj(block.input) ?? {};
      const tool = toolById(state, id) ?? newTool(state, id, str(block.name) ?? "tool", input, parent);
      tool.name = str(block.name) ?? tool.name;
      tool.input = input;
      tool.partialInput = "";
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
      scratch.get(state)?.activeItems.delete(activeKey("tool", id));
    } else if (block.type === "text") {
      const text = str(block.text) ?? "";
      if (/^\[Request interrupted/.test(text)) {
        push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "You stopped this turn." });
      }
    }
  }
}

/** Maps Claude Code's wire mode names in `permission_suggestions` to Mavi mode ids. */
const SUGGESTED_MODE_MAP: Readonly<Record<string, MaviModeId>> = {
  plan: "inspect",
  inspect: "inspect",
  default: "ask",
  ask: "ask",
  acceptEdits: "edit",
  edit: "edit",
  auto: "auto_review",
  auto_review: "auto_review",
  dontAsk: "preapproved",
  preapproved: "preapproved",
  bypassPermissions: "bypass",
  bypass: "bypass",
};

/**
 * Extracts read-only `setMode` hints from a `can_use_tool` request's
 * `permission_suggestions`. Other suggestion kinds (such as `addRules`) and
 * malformed entries are ignored; filtering against thread placement happens at
 * the UI boundary via `maviModesFor(remote)`.
 */
function parseSuggestedModes(raw: unknown): MaviModeId[] {
  const out: MaviModeId[] = [];
  for (const entry of arr(raw)) {
    const suggestion = obj(entry);
    if (!suggestion || suggestion.type !== "setMode") continue;
    const rawMode = str(suggestion.mode);
    if (!rawMode) continue;
    const mapped = SUGGESTED_MODE_MAP[rawMode];
    if (mapped && !out.includes(mapped)) out.push(mapped);
  }
  return out;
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
  const tool = toolById(state, toolId) ?? newTool(state, toolId, str(request.tool_name) ?? "tool", input, null);
  if (Object.keys(tool.input).length === 0) tool.input = input;
  const ruleId = str(request.rule_id) ?? str(request.ruleId);
  const severity = str(request.severity);
  const requestedAtMs = num(request.requested_at_ms) ?? num(request.requestedAtMs) ?? state.lineAt;
  const suggestedModes = parseSuggestedModes(request.permission_suggestions);
  tool.approval = {
    requestId,
    state: "open",
    reason: str(request.description) ?? str(request.decision_reason),
    ...(hidden ? { hiddenBytes: num(sent.bytes) ?? 0 } : {}),
    ...(ruleId ? { ruleId } : {}),
    ...(severity ? { severity } : {}),
    ...(requestedAtMs !== null ? { requestedAtMs } : {}),
    ...(suggestedModes.length > 0 ? { suggestedModes } : {}),
  };
}

function onControlCancel(state: ThreadState, line: Json): void {
  const requestId = str(line.request_id);
  if (!requestId) return;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === "tool" && item.approval?.requestId === requestId && item.approval.state === "open") {
      item.approval.state = "void";
      return;
    }
  }
}

function onResult(state: ThreadState, line: Json, s: Scratch): void {
  const subtype = str(line.subtype) ?? "unknown";
  const total = num(line.total_cost_usd);
  let cost: number | null = null;
  if (total !== null) {
    if (s.costBaseFromHistory && s.costBase > 0 && total > 0) {
      s.costBaseFromHistory = false;
      // If a resumed CLI already includes prior transcript cost in
      // total_cost_usd, reset costBase so we do not double-count.
      if (total > s.costBase) {
        cost = Math.max(0, total - s.costBase);
        s.costBase = 0;
      } else {
        cost = Math.max(0, total - s.costBefore);
      }
    } else {
      cost = Math.max(0, total - s.costBefore);
    }
    state.costUsd = s.costBase + total;
    s.costBefore = total;
  }
  const modelUsage = obj(line.modelUsage);
  if (modelUsage) {
    for (const entry of Object.values(modelUsage)) {
      const cw = num(obj(entry)?.contextWindow);
      if (cw !== null && cw > 0) {
        if (!state.contextTelemetry?.context_window) {
          mergeTelemetry(state, { context_window: cw });
        }
        break;
      }
    }
  }
  const usage = obj(line.usage);
  let turnInputTokens: number | null = null;
  let turnOutputTokens: number | null = null;
  if (usage) {
    const iterations = arr(usage.iterations);
    const lastIter = iterations.length > 0 ? obj(iterations[iterations.length - 1]) : null;
    const iterUsed = sumClaudeContextTokens(lastIter);
    turnInputTokens = sumClaudeContextTokens(usage);
    turnOutputTokens = num(usage.output_tokens);
    const patch: Record<string, unknown> = {};
    if (iterUsed !== null || turnInputTokens !== null) {
      patch.used_tokens = iterUsed ?? turnInputTokens;
    }
    if (turnInputTokens !== null) patch.last_turn_input_tokens = turnInputTokens;
    if (turnOutputTokens !== null) patch.last_turn_output_tokens = turnOutputTokens;
    if (Object.keys(patch).length > 0) {
      mergeTelemetry(state, patch as Partial<MaviContextTelemetry>);
    }
  }
  const interrupted = subtype === "error_during_execution";
  for (const item of state.items) {
    if (item.turn !== state.turn) continue;
    if (item.kind === "tool") {
      if (item.status === "running" && !item.background) item.status = "interrupted";
      if (item.approval?.state === "open") item.approval.state = "void";
    } else if (item.kind === "assistant" || item.kind === "thinking") {
      item.streaming = false;
      item.final = true;
    }
  }
  s.streams.clear();
  const end: TurnEndItem = {
    kind: "turn_end",
    id: `end:${state.turn}:${uid(state)}`,
    turn: state.turn,
    subtype,
    ok: subtype === "success" && line.is_error !== true,
    interrupted,
    durationMs: num(line.duration_ms),
    costUsd: cost,
    ...(turnInputTokens !== null ? { inputTokens: turnInputTokens } : {}),
    ...(turnOutputTokens !== null ? { outputTokens: turnOutputTokens } : {}),
    summary: s.summary,
    history: line.mavi_history === true,
  };
  s.summary = null;
  s.activeItems.clear();
  state.activity = null;
  if (end.ok) state.rateLimit = null;
  state.wait = null;
  state.turnStartedAt = null;
  push(state, end);
}

function timestampMs(value: unknown): number | null {
  const n = num(value);
  if (n !== null && n > 0) {
    // Epoch seconds vs milliseconds.
    return n < 1e12 ? Math.round(n * 1000) : Math.round(n);
  }
  const s = str(value)?.trim();
  if (s) {
    const parsed = Date.parse(s);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

function durationMs(value: unknown, unit: "ms" | "s"): number | null {
  const n = num(value);
  if (n === null || n <= 0) return null;
  return unit === "s" ? Math.round(n * 1000) : Math.round(n);
}

function parseWaitUntil(objVal: Json, now: number | null): number | null {
  const direct =
    timestampMs(objVal.resetsAt) ??
    timestampMs(objVal.resets_at) ??
    timestampMs(objVal.waitUntil) ??
    timestampMs(objVal.wait_until) ??
    timestampMs(objVal.until);
  if (direct !== null) return direct;
  const delay =
    durationMs(objVal.retryAfterMs, "ms") ??
    durationMs(objVal.retry_after_ms, "ms") ??
    durationMs(objVal.retryAfter, "s") ??
    durationMs(objVal.retry_after, "s") ??
    durationMs(objVal.delay_ms, "ms") ??
    durationMs(objVal.delayMs, "ms");
  if (delay !== null && now !== null) return now + delay;
  return null;
}

function waitFromStatus(line: Json, now: number | null): TurnWaitState | null {
  const rawStatus = (str(line.status) ?? str(line.phase))?.trim() ?? "";
  if (!rawStatus || rawStatus === "idle" || rawStatus === "clear" || rawStatus === "none") {
    return null;
  }
  const detail = (str(line.detail) ?? str(line.message) ?? str(line.reason))?.trim() || null;
  const attempt = num(line.attempt);
  const maxAttempts = num(line.max_attempts) ?? num(line.maxAttempts);
  const until = parseWaitUntil(line, now);
  const lower = rawStatus.toLowerCase();
  if (lower === "compacting" || lower.startsWith("compact")) {
    return {
      kind: "compacting",
      label: "Compacting context",
      detail,
      since: now,
      until,
      attempt: null,
      maxAttempts: null,
      expected: true,
    };
  }
  if (lower === "retrying" || lower.startsWith("retry")) {
    return {
      kind: "retrying",
      label: "Trying again",
      detail,
      since: now,
      until,
      attempt,
      maxAttempts,
      expected: true,
    };
  }
  if (lower === "rate_limited" || lower === "rate-limited" || lower === "rate_limit") {
    return {
      kind: "rate_limited",
      label: "Rate limited",
      detail,
      since: now,
      until,
      attempt,
      maxAttempts,
      expected: true,
    };
  }
  return {
    kind: "status",
    label: rawStatus,
    detail,
    since: now,
    until,
    attempt,
    maxAttempts,
    expected: line.wait_expected === true || line.expected === true,
  };
}

function onSystem(state: ThreadState, line: Json, s: Scratch): void {
  switch (line.subtype) {
    case "init":
      state.conversationId = str(line.session_id) ?? state.conversationId;
      state.model = str(line.model) ?? state.model;
      state.permissionMode = str(line.permissionMode) ?? state.permissionMode;
      state.cwd = str(line.cwd) ?? state.cwd;
      state.agentVersion = str(line.claude_code_version) ?? state.agentVersion;
      break;
    case "status": {
      const mode = str(line.permissionMode)?.trim();
      if (mode) state.permissionMode = mode;
      if ("status" in line || "phase" in line) {
        state.wait = waitFromStatus(line, state.lineAt);
      }
      // Mirror the common phases into the one-line activity too, so tool rows
      // and the working fallback read the same text as the docked strip.
      const status = str(line.status);
      if (status === "requesting") state.activity = "Requesting…";
      else if (status === "compacting") state.activity = "Compacting context…";
      else if (line.status === null) state.activity = null;
      break;
    }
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
      if (state.wait?.kind === "compacting") state.wait = null;
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "The agent compacted its context." });
      break;
    default:
      break;
  }
}

function parseElementContext(raw: unknown): MaviElementContext | null {
  const root = obj(raw);
  if (!root) return null;
  const picks: MaviElementPickContext[] = [];
  for (const entry of arr(root.picks)) {
    const p = obj(entry);
    if (!p) continue;
    const selector = str(p.selector)?.trim();
    if (!selector) continue;
    const width = num(p.width);
    const height = num(p.height);
    const ancestors = arr(p.ancestors).filter((a): a is string => typeof a === "string" && a.trim().length > 0);
    const styles = arr(p.styles).filter((s): s is string => typeof s === "string" && s.trim().length > 0);
    picks.push({
      selector,
      shortSelector: str(p.shortSelector) ?? null,
      tag: str(p.tag) ?? "",
      url: str(p.url) ?? null,
      text: str(p.text) ?? null,
      testId: str(p.testId) ?? null,
      role: str(p.role) ?? null,
      accessibleName: str(p.accessibleName) ?? null,
      width: width !== null && width >= 0 ? Math.trunc(width) : null,
      height: height !== null && height >= 0 ? Math.trunc(height) : null,
      ...(p.inShadowDom === true ? { inShadowDom: true, shadowHost: str(p.shadowHost) ?? null } : {}),
      ...(p.inIframe === true ? { inIframe: true, frameUrl: str(p.frameUrl) ?? null } : {}),
      ...(ancestors.length > 0 ? { ancestors } : {}),
      ...(styles.length > 0 ? { styles } : {}),
    });
  }
  if (picks.length === 0) return null;
  return {
    url: str(root.url) ?? null,
    note: str(root.note) ?? null,
    picks,
  };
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
      kindRaw === "image" ||
      kindRaw === "file" ||
      kindRaw === "directory" ||
      kindRaw === "element_context"
        ? kindRaw
        : "file";
    const rawPath = str(item.path);
    const path = rawPath && rawPath.length > 0 ? rawPath : null;
    const rawMime = str(item.mimeType);
    const mimeType = rawMime && rawMime.length > 0 ? rawMime : null;
    const rawSize = num(item.sizeBytes);
    const sizeBytes = rawSize !== null && rawSize >= 0 ? Math.trunc(rawSize) : null;
    const rawWarning = str(item.warning)?.trim();
    const elementContext = kind === "element_context" ? parseElementContext(item.elementContext) : null;
    out.push({
      path,
      name,
      kind,
      mimeType,
      sizeBytes,
      ...(rawWarning ? { warning: rawWarning } : {}),
      ...(elementContext ? { elementContext } : {}),
    });
  }
  return out;
}

function onMavi(state: ThreadState, line: Json): void {
  switch (line.type) {
    case "mavi_user": {
      state.rateLimit = null;
      const sent = num(line.turn);
      const turn = sent === null ? state.turn + 1 : sent + scratchOf(state).turnBase;
      state.turn = Math.max(state.turn, turn);
      state.wait = null;
      state.turnStartedAt = num(line.at) ?? state.lineAt;
      if (line.automatic === true) {
        // A turn Claude Code started itself (a background task reporting
        // back): not the person's words, so not a message bubble.
        push(state, { kind: "notice", id: `auto:${turn}:${uid(state)}`, turn, tone: "info", text: "A background task reported back, and the agent continued." });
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
      for (const item of state.items) {
        if (item.kind === "tool" && item.approval?.requestId === requestId) {
          item.approval.state = line.decision === "allow" ? "allowed" : "denied";
        }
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
        text: `Permission mode changed to ${label}.`,
      });
      break;
    }
    case "mavi_model": {
      const model = str(line.model);
      state.model = model;
      push(state, {
        kind: "notice",
        id: `model:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: model ? `Model changed to ${model}.` : "Model reset to default.",
      });
      break;
    }
    case "mavi_effort": {
      const effort = str(line.effort);
      if (!effort) break;
      push(state, {
        kind: "notice",
        id: `effort:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: `Reasoning effort changed to ${effort}.`,
      });
      break;
    }
    case "mavi_interrupt":
      for (const item of state.items) {
        if (item.kind === "tool" && item.approval?.state === "open") item.approval.state = "void";
      }
      break;
    case "mavi_codex_diff": {
      const diff = str(line.diff) ?? "";
      const files = arr(line.files).filter((f): f is string => typeof f === "string" && f.length > 0);
      const parsed = diff ? parsePatch(diff) : { hunks: [], binary: false };
      const matchEdit = (predicate: (tool: ToolItem) => boolean): ToolItem | undefined => {
        for (let i = state.items.length - 1; i >= 0; i--) {
          const item = state.items[i]!;
          if (item.turn < state.turn) break;
          if (item.kind === "tool" && item.name === "Edit" && predicate(item)) return item;
        }
        return undefined;
      };
      const fileSet = new Set(files);
      const hasMatchingPath = (tool: ToolItem) => {
        const fp = str(tool.input.file_path);
        return !!fp && (fileSet.size === 0 || fileSet.has(fp));
      };
      const tool =
        matchEdit((t) => t.status === "running" && hasMatchingPath(t)) ??
        matchEdit((t) => !t.patch && hasMatchingPath(t)) ??
        matchEdit((t) => t.status === "running");
      if (tool) {
        if (parsed.hunks.length > 0) tool.patch = parsed.hunks;
        if (tool.status === "running") tool.status = "ok";
        if (tool.approval?.state === "open") tool.approval.state = "void";
      }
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
    case "mavi_turn_checkpoint": {
      const refName = str(line.ref_name);
      const event = str(line.event);
      if (refName && (event === "turn_start" || event === "turn_end")) {
        const turnKey = num(line.turn) === null ? state.turn : num(line.turn)! + scratchOf(state).turnBase;
        state.turnCheckpoints ??= {};
        const prev = state.turnCheckpoints[turnKey] ?? { startRef: null, endRef: null };
        state.turnCheckpoints[turnKey] = {
          startRef: event === "turn_start" ? refName : prev.startRef,
          endRef: event === "turn_end" ? refName : prev.endRef,
        };
      }
      break;
    }
    case "mavi_stderr": {
      const text = str(line.text);
      if (text) {
        state.stderr.push(text);
        if (state.stderr.length > MAX_STDERR) state.stderr.shift();
      }
      break;
    }
    case "mavi_reconnecting": {
      state.activity = null;
      scratchOf(state).streams.clear();
      for (const item of state.items) {
        if (item.kind === "tool" && item.approval?.state === "open") item.approval.state = "void";
        if (item.kind === "tool" && item.status === "running" && !item.background) item.status = "interrupted";
        if (item.kind === "assistant" || item.kind === "thinking") item.streaming = false;
      }
      const attempt = num(line.attempt);
      const max = num(line.max);
      const suffix = attempt !== null && max !== null ? ` (attempt ${attempt} of ${max})` : "";
      push(state, {
        kind: "notice",
        id: `reconnecting:${uid(state)}`,
        turn: state.turn,
        tone: "warn",
        text: `SSH connection dropped; reconnecting${suffix}…`,
      });
      break;
    }
    case "mavi_reconnected": {
      const attempt = num(line.attempt);
      const suffix = attempt !== null && attempt > 1 ? ` after ${attempt} attempts` : "";
      push(state, {
        kind: "notice",
        id: `reconnected:${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: `SSH connection restored${suffix}.`,
      });
      break;
    }
    case "mavi_exit": {
      state.ended = str(line.exit) ?? "ended";
      state.activity = null;
      state.rateLimit = null;
      state.wait = null;
      state.turnStartedAt = null;
      // A background task is a child of the agent's process group, which the
      // exit took down with it: none of them is still running.
      state.backgroundTasks = [];
      for (const item of state.items) {
        if (item.kind === "tool" && item.approval?.state === "open") item.approval.state = "void";
        if (item.kind === "tool" && item.status === "running" && !item.background) item.status = "interrupted";
        if (item.kind === "assistant" || item.kind === "thinking") item.streaming = false;
      }
      scratch.get(state)?.activeItems.clear();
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
    case "mavi_history_end": {
      const historyCost = num(line.cost_usd);
      if (historyCost !== null && historyCost > 0) {
        const s = scratchOf(state);
        s.costBase = historyCost;
        s.costBaseFromHistory = true;
        s.costBefore = 0;
        state.costUsd = historyCost;
      }
      if ((num(line.turns) ?? 0) > 0) {
        push(state, { kind: "notice", id: `history-end:${uid(state)}`, turn: state.turn, tone: "info", text: "Continues in Mavi from here." });
      }
      break;
    }
    case "mavi_truncated":
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "warn", text: `A ${num(line.bytes) ?? "very large"}-byte line from the agent was too long to show.` });
      break;
    case "mavi_codex_usage": {
      const cost = num(line.cost_usd);
      if (cost !== null) state.costUsd = cost;
      const usage = obj(line.token_usage);
      if (usage) {
        const patch: Record<string, unknown> = {};
        const cw =
          num(usage.modelContextWindow) ??
          num(usage.model_context_window) ??
          num(usage.contextWindow) ??
          num(usage.context_window);
        if (cw !== null && cw > 0) patch.context_window = cw;
        const bucket =
          obj(usage.last) ??
          obj(usage.last_token_usage) ??
          obj(usage.lastTokenUsage) ??
          obj(usage.total) ??
          obj(usage.total_token_usage) ??
          obj(usage.totalTokenUsage) ??
          usage;
        const input = num(bucket.inputTokens) ?? num(bucket.input_tokens) ?? 0;
        const cached = num(bucket.cachedInputTokens) ?? num(bucket.cached_input_tokens) ?? 0;
        const output = num(bucket.outputTokens) ?? num(bucket.output_tokens);
        const totalTok =
          num(bucket.totalTokens) ??
          num(bucket.total_tokens) ??
          num(bucket.usedTokens) ??
          num(bucket.used_tokens);
        const used = input > 0 || cached > 0 ? input + cached : totalTok;
        if (used !== null && used > 0) {
          patch.used_tokens = used;
          patch.last_turn_input_tokens = used;
        }
        if (output !== null) patch.last_turn_output_tokens = output;
        if (Object.keys(patch).length > 0) {
          mergeTelemetry(state, patch as Partial<MaviContextTelemetry>);
        }
      }
      break;
    }
    case "mavi_redacted":
      push(state, { kind: "notice", id: `n${uid(state)}`, turn: state.turn, tone: "info", text: "A line held a credential and was withheld." });
      break;
    case "mavi_rate_limit_resumed":
      state.rateLimit = null;
      if (state.wait?.kind === "rate_limited") state.wait = null;
      push(state, {
        kind: "notice",
        id: `n${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: line.manual === true ? "Resuming now." : "Usage limit cleared. Auto-resuming session.",
      });
      break;
    case "mavi_rate_limit_cancelled":
      state.rateLimit = null;
      if (state.wait?.kind === "rate_limited") state.wait = null;
      push(state, {
        kind: "notice",
        id: `n${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: "Auto-resume cancelled. Send a message when you are ready to continue.",
      });
      break;
    case "mavi_rate_limit_exhausted": {
      state.rateLimit = null;
      if (state.wait?.kind === "rate_limited") state.wait = null;
      const attempts = num(line.attempts);
      const maxAttempts = num(line.max_attempts);
      const detail = str(line.message);
      const countText =
        attempts !== null && maxAttempts !== null ? ` after ${attempts} of ${maxAttempts} automatic retries` : "";
      push(state, {
        kind: "notice",
        id: `n${uid(state)}`,
        turn: state.turn,
        tone: "error",
        text: `Auto-resume stopped${countText}.${detail ? ` ${detail}` : ""}`,
      });
      break;
    }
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
  if (state.lineAt !== null) state.lastEventAt = state.lineAt;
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
      return onStreamEvent(state, json, s);
    case "assistant":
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
    case "autocompact_state": {
      const val = obj(json.value);
      if (val) {
        const patch: Record<string, unknown> = {};
        const window = num(val.effective_window);
        const threshold = num(val.threshold);
        if (window !== null && window > 0) patch.context_window = window;
        if (threshold !== null && threshold > 0) patch.autocompact_threshold = threshold;
        if (typeof val.enabled === "boolean") patch.autocompact_enabled = val.enabled;
        if (Object.keys(patch).length > 0) {
          mergeTelemetry(state, patch as Partial<MaviContextTelemetry>);
        }
      }
      return;
    }
    case "rate_limit_event": {
      const info = obj(json.rate_limit_info);
      const status = str(info?.status) ?? str(json.status);
      const prevStatus = state.contextTelemetry?.rate_limit_status ?? null;
      if (info) {
        const patch: Record<string, unknown> = {};
        if (status) patch.rate_limit_status = status;
        const util = num(info.utilization);
        if (util !== null) patch.rate_limit_utilization = util;
        const resets = num(info.resetsAt) ?? num(info.resets_at);
        if (resets !== null) patch.rate_limit_resets_at = resets;
        if (Object.keys(patch).length > 0) {
          mergeTelemetry(state, patch as Partial<MaviContextTelemetry>);
        }
      }
      if (status === "allowed_warning" && prevStatus !== "allowed_warning") {
        push(state, {
          kind: "notice",
          id: `n${uid(state)}`,
          turn: state.turn,
          tone: "warn",
          text: "Approaching usage rate limit.",
        });
      }
      if (status && (status === "allowed" || status === "allowed_warning")) {
        if (state.wait?.kind === "rate_limited") state.wait = null;
        return;
      }
      const parseReset = (v: unknown): number | null => {
        if (typeof v === "number" && Number.isFinite(v)) {
          if (v >= 1_000_000_000_000) return Math.round(v);
          if (v >= 1_000_000_000) return Math.round(v * 1000);
          return null;
        }
        if (typeof v === "string" && v.trim()) {
          const asNum = Number(v.trim());
          if (Number.isFinite(asNum)) return parseReset(asNum);
          const parsed = Date.parse(v.trim());
          if (Number.isFinite(parsed)) return parsed;
        }
        return null;
      };
      const resetAtMs =
        parseReset(info?.reset_at_ms) ??
        parseReset(info?.resetsAt) ??
        parseReset(info?.resets_at) ??
        parseReset(info?.reset_at) ??
        parseReset(info?.resetAt) ??
        parseReset(json.reset_at_ms) ??
        parseReset(json.resetsAt) ??
        parseReset(json.resets_at);
      const retryAfterMs =
        num(info?.retry_after_ms) ??
        num(info?.retryAfterMs) ??
        (num(info?.retry_after_seconds) !== null ? num(info?.retry_after_seconds)! * 1000 : null) ??
        (num(info?.retry_after) !== null ? num(info?.retry_after)! * 1000 : null) ??
        num(json.retry_after_ms);
      const message = str(info?.message) ?? str(json.message);
      const backend = str(json.backend);
      state.rateLimit = {
        status,
        resetAtMs,
        retryAfterMs,
        message,
        backend,
        observedAtMs: state.lineAt,
      };
      const limitType = (str(info?.rateLimitType) ?? str(info?.rate_limit_type) ?? str(info?.limitType))?.trim() || null;
      // The docked status strip reads the wait phase; the reset countdown
      // comes from `until`, so a planned wait never trips the stall badge.
      state.wait = {
        kind: "rate_limited",
        label: "Rate limited",
        detail: limitType,
        since: state.lineAt,
        until: resetAtMs ?? (info ? parseWaitUntil(info, state.lineAt) : null),
        attempt: null,
        maxAttempts: null,
        expected: true,
      };
      const providerLabel = backend === "codex" ? "Codex" : "Claude Code";
      const limitSuffix = limitType ? ` (${limitType})` : "";
      push(state, {
        kind: "notice",
        id: `n${uid(state)}`,
        turn: state.turn,
        tone: "info",
        text: `${providerLabel} reached its usage limit${limitSuffix}. Auto-resume is scheduled.`,
      });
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
