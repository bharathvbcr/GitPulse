/**
 * Mavi's page-side state: thread records, host summaries, and the timelines
 * of the threads opened in this run. One instance for the app.
 *
 * Live events are applied only to timelines that are loaded (a thread opened
 * at least once this run); every thread's status comes from the host's
 * summary (`mavi-status`), so the rail never has to replay a thread it is not
 * showing.
 */
import { applyLine, continueInNewSession, emptyThread } from "./reduce";
import { fallbackTitleForAttachments, mergeAttachments, toAttachmentInputs } from "./attachments";
import { changedPaths } from "./files";
import {
  MAX_SHARED_BYTES,
  MAX_SHARED_CONTEXTS,
  clipSharedText,
  composeWithSharedContext,
  sharedContextBytes,
  splitSharedContext,
  type SharedContext,
  type SharedContextKind,
} from "./sharedContext";
import { childTabs, closeThreadChildren } from "./childTabs.svelte";
import { maviClient, onMaviEvents, onMaviStatus, type MaviModeId, type StartRequest } from "./client";
import {
  readThreadRecords,
  threadStatus,
  titleFrom,
  writeThreadRecords,
  type ThreadRecord,
  type ThreadStatus,
} from "./threads";
import type {
  HistoryForgetRequest,
  MaviAttachmentDraft,
  MaviEntry,
  MaviHistoryPage,
  MaviHistorySearchResult,
  MaviSummary,
  MaviSummaryEngine,
  MaviTarget,
  SummarizeRequest,
  ThreadHistoryMeta,
  ThreadState,
  ThreadWorkSummary,
  TimelineItem,
  ToolItem,
  TranscriptRange,
} from "./types";

const MAX_CLIENT_TRANSCRIPT_CHARS = 24_000;
const OMITTED_TURNS_MARKER = "[… earlier turns omitted …]";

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

function formatTranscriptItem(item: TimelineItem): string | null {
  if (item.kind === "user") {
    // Context shared in from another thread is that thread's, not this one's:
    // naming it keeps a share back from nesting one transcript in another.
    const { contexts, body } = splitSharedContext(item.text);
    const sharedNote = contexts.map((c) => `[shared context from “${c.fromTitle}”]`).join(" ");
    const text = [sharedNote, body.trim()].filter(Boolean).join(" ");
    const attNames = item.attachments?.map((a) => a.name).filter(Boolean) ?? [];
    const attNote = attNames.length > 0 ? `[attached: ${attNames.join(", ")}]` : "";
    if (text) {
      const clipped = text.length > 2000 ? `${text.slice(0, 1999)}…` : text;
      return attNote ? `User: ${clipped} ${attNote}` : `User: ${clipped}`;
    }
    if (attNote) return `User: ${attNote}`;
    return null;
  }
  if (item.kind === "assistant") {
    const text = item.text.trim();
    return text ? `Assistant: ${text.length > 2000 ? `${text.slice(0, 1999)}…` : text}` : null;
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
    if (!item.ok) return `Turn ${item.turn} ended (${item.subtype})`;
    return null;
  }
  if (item.kind === "notice" && item.tone === "error") {
    return `Notice: ${item.text.trim()}`;
  }
  return null;
}

export interface BuildTranscriptOptions extends TranscriptRange {
  readonly maxChars?: number;
}

/**
 * Extracts a concise, bounded transcript from a thread's loaded timeline.
 *
 * Uses tail-first assembly so long conversations preserve the latest turns
 * instead of head-truncating them away. In default mode (no explicit turn
 * range), keeps the opening user prompt plus as many recent lines as fit
 * within `maxChars` (24,000 by default).
 */
export function buildClientTranscript(
  timeline: ThreadState | null | undefined,
  options?: BuildTranscriptOptions,
): string {
  if (!timeline?.items.length) return "";
  const maxChars = Math.max(1, options?.maxChars ?? MAX_CLIENT_TRANSCRIPT_CHARS);
  const hasRange = options?.fromTurn !== undefined || options?.toTurn !== undefined;
  const fromTurn = options?.fromTurn;
  const toTurn = options?.toTurn;

  const formatted: { line: string; isUser: boolean }[] = [];
  for (const item of timeline.items) {
    if (fromTurn !== undefined && item.turn < fromTurn) continue;
    if (toTurn !== undefined && item.turn > toTurn) continue;
    const line = formatTranscriptItem(item);
    if (line) formatted.push({ line, isUser: item.kind === "user" });
  }
  if (formatted.length === 0) return "";

  const full = formatted.map((f) => f.line).join("\n");
  if (full.length <= maxChars) return full;

  if (hasRange) {
    // Tail-first within the selected range so the end of the range is preserved.
    const tail: string[] = [];
    let used = 0;
    const markerBudget = OMITTED_TURNS_MARKER.length + 1;
    for (let i = formatted.length - 1; i >= 0; i--) {
      const line = formatted[i]!.line;
      const next = used + line.length + (tail.length > 0 ? 1 : 0);
      const needsMarker = i > 0;
      if (next + (needsMarker ? markerBudget : 0) > maxChars) {
        if (tail.length === 0) {
          tail.push(line.slice(0, maxChars));
        }
        break;
      }
      tail.push(line);
      used = next;
    }
    tail.reverse();
    if (tail.length < formatted.length && used + markerBudget <= maxChars) {
      return `${OMITTED_TURNS_MARKER}\n${tail.join("\n")}`;
    }
    return tail.join("\n");
  }

  // Default mode: keep the opening user prompt (if any) + latest lines within budget.
  const openingIdx = formatted.findIndex((f) => f.isUser);
  const openingLine = openingIdx >= 0 ? formatted[openingIdx]!.line : null;
  const markerBudget = OMITTED_TURNS_MARKER.length + 1;
  const reserveOpening = openingLine !== null && openingLine.length + markerBudget + 32 <= maxChars;
  const openingCost = reserveOpening ? openingLine!.length + 1 : 0;

  const tail: string[] = [];
  let tailChars = 0;
  let firstTailIdx = formatted.length;
  for (let i = formatted.length - 1; i >= 0; i--) {
    if (reserveOpening && i === openingIdx) break;
    const line = formatted[i]!.line;
    const nextTail = tailChars + line.length + (tail.length > 0 ? 1 : 0);
    const skippedBefore = reserveOpening ? i > openingIdx + 1 : i > 0;
    const total = openingCost + (skippedBefore ? markerBudget : 0) + nextTail;
    if (total > maxChars) break;
    tail.push(line);
    tailChars = nextTail;
    firstTailIdx = i;
  }
  tail.reverse();

  if (reserveOpening) {
    if (tail.length === 0) return openingLine!.slice(0, maxChars);
    const skipped = firstTailIdx > openingIdx + 1;
    return skipped ? `${openingLine}\n${OMITTED_TURNS_MARKER}\n${tail.join("\n")}` : `${openingLine}\n${tail.join("\n")}`;
  }

  if (tail.length === 0) return formatted[formatted.length - 1]!.line.slice(0, maxChars);
  if (firstTailIdx > 0 && tailChars + markerBudget <= maxChars) {
    return `${OMITTED_TURNS_MARKER}\n${tail.join("\n")}`;
  }
  return tail.join("\n");
}

function historyTargetFor(record: ThreadRecord): HistoryForgetRequest | null {
  if (!record.conversationId) return null;
  if (record.target.kind === "local") {
    return { conversationId: record.conversationId, repoPath: record.target.root };
  }
  return { conversationId: record.conversationId, host: record.target.host, dir: record.target.dir };
}

function metaFromPage(page: MaviHistoryPage): ThreadHistoryMeta {
  return {
    totalTurns: page.totalTurns,
    minTurn: page.minTurn,
    maxTurn: page.maxTurn,
    hasOlder: page.hasOlder,
    hasNewer: page.hasNewer,
    fromCache: page.fromCache,
    backfilled: page.backfilled,
  };
}

function storage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

const UNSENT_KEY = "gitpulse.mavi.unsent";

/**
 * Unsent words per thread: the composer's draft and messages still queued.
 * Kept across a quit, which ends every agent: what was queued comes back as
 * the thread's draft, never sent by itself.
 */
function readUnsent(store: Storage | null): Record<string, string> {
  try {
    const raw = store?.getItem(UNSENT_KEY);
    const value: unknown = raw ? JSON.parse(raw) : null;
    if (!value || typeof value !== "object") return {};
    const out: Record<string, string> = {};
    for (const [key, text] of Object.entries(value as Record<string, unknown>)) {
      if (typeof text === "string" && text.trim()) out[key] = text.slice(0, 100_000);
    }
    return out;
  } catch {
    return {};
  }
}

const PANES_KEY = "gitpulse.mavi.panes";

/** Conversations side by side on the Mavi page; more would leave each too narrow to read. */
export const MAX_MAVI_PANES = 4;

/** One conversation column: a thread, or the new-thread form when `key` is null. */
export interface MaviPane {
  readonly id: string;
  key: string | null;
}

let paneSerial = 0;
function newPaneId(): string {
  paneSerial += 1;
  return `pane-${paneSerial}`;
}

/** The pane layout kept across a restart: which thread each column showed, and the focused one. */
function readPanes(store: Storage | null, known: ReadonlySet<string>): { keys: (string | null)[]; focused: number } | null {
  try {
    const raw = store?.getItem(PANES_KEY);
    const value: unknown = raw ? JSON.parse(raw) : null;
    if (!value || typeof value !== "object") return null;
    const { keys, focused } = value as { keys?: unknown; focused?: unknown };
    if (!Array.isArray(keys) || keys.length === 0) return null;
    const seen = new Set<string>();
    const out: (string | null)[] = [];
    for (const key of keys.slice(0, MAX_MAVI_PANES)) {
      // A thread forgotten since, or shown twice, comes back as an empty column.
      if (typeof key === "string" && known.has(key) && !seen.has(key)) {
        seen.add(key);
        out.push(key);
      } else {
        out.push(null);
      }
    }
    const index = typeof focused === "number" && Number.isInteger(focused) && focused >= 0 && focused < out.length ? focused : 0;
    return { keys: out, focused: index };
  } catch {
    return null;
  }
}

function newKey(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `t${Date.now()}${Math.random().toString(36).slice(2)}`;
  }
}

export interface NewThreadOptions {
  target: { kind: "local"; repoPath: string } | { kind: "ssh"; host: string; dir: string };
  mode: MaviModeId;
  acknowledged?: boolean;
  model?: string;
  firstMessage: string;
  attachments?: readonly MaviAttachmentDraft[];
  /** The pane the thread opens in; the focused one when absent. */
  paneId?: string;
}

class MaviStore {
  records = $state<ThreadRecord[]>([]);
  summaries = $state<Record<string, MaviSummary>>({});
  timelines = $state<Record<string, ThreadState>>({});
  /** Indexed history paging metadata for threads loaded from SQLite. */
  historyMeta = $state<Record<string, ThreadHistoryMeta>>({});
  /** Messages written while a turn runs, sent in order when it ends. */
  queues = $state<Record<string, string[]>>({});
  /** Attachments queued in strict index lockstep with `queues`. */
  queuedAttachments = $state<Record<string, MaviAttachmentDraft[][]>>({});
  /** Unsent composer text per thread, so switching threads never moves it. */
  drafts = $state<Record<string, string>>({});
  /** Unsent composer attachments per thread. */
  draftAttachments = $state<Record<string, MaviAttachmentDraft[]>>({});
  /** Conversation columns, left to right. Never empty; a thread is shown in at most one. */
  panes = $state<MaviPane[]>([{ id: newPaneId(), key: null }]);
  /** The column the reader last worked in: the rail, the changes column and compose requests act on it. */
  focusedPaneId = $state<string>(this.panes[0]!.id);
  /** Context shared in from other threads, waiting to ride along with each thread's next message. */
  sharedContext = $state<Record<string, SharedContext[]>>({});
  /**
   * The Mavi view is on screen (mounted, and the window visible). Only then
   * does the open thread count as seen: being the last thread opened, while
   * the person reads Explorer, is not seeing it.
   */
  viewing = $state(false);
  /** A request from elsewhere in the app to show the new-thread form. */
  composeRequest = $state<{ id: number; message: string; newWorktree: boolean } | null>(null);
  errors = $state<Record<string, string>>({});
  summarizing = $state<Record<string, boolean>>({});
  summaryErrors = $state<Record<string, string>>({});
  #started = false;
  #buffer = new Map<string, MaviEntry[]>();
  #loading = new Set<string>();
  #flushing = new Set<string>();
  #loads = new Map<string, Promise<void>>();
  #init: Promise<void> | null = null;

  /**
   * Starts listening and reads what the host already runs. Idempotent; a
   * failed start can be tried again, and every caller sees its error.
   */
  init(): Promise<void> {
    this.#init ??= this.#start().catch((error) => {
      this.#init = null;
      throw error;
    });
    return this.#init;
  }

  async #start(): Promise<void> {
    if (!this.#started) {
      this.records = readThreadRecords(storage());
      const known = new Set(this.records.map((r) => r.key));
      const layout = readPanes(storage(), known);
      if (layout) {
        this.panes = layout.keys.map((key) => ({ id: newPaneId(), key }));
        this.focusedPaneId = this.panes[layout.focused]!.id;
      }
      for (const [key, text] of Object.entries(readUnsent(storage()))) {
        if (known.has(key) && !this.drafts[key]) this.drafts[key] = text;
      }
      await onMaviEvents((id, entries) => this.#onEntries(id, entries));
      await onMaviStatus((summary) => this.#onSummary(summary));
      this.#started = true;
    }
    // When the host cannot be asked, sessions are left as they were: calling
    // them "not running" would invite a second agent on a live conversation.
    const live = await maviClient.list();
    const known = new Set(live.map((s) => s.id));
    for (const record of this.records) {
      if (record.sessionId && !known.has(record.sessionId)) record.sessionId = null;
    }
    for (const summary of live) this.#onSummary(summary);
    this.#persist();
    // Restored panes replay their threads; a load that fails says so in its pane.
    for (const pane of this.panes) {
      const record = pane.key ? this.record(pane.key) : undefined;
      if (record) void this.#ensureLoaded(record);
    }
  }

  recordFor(sessionId: string): ThreadRecord | undefined {
    return this.records.find((r) => r.sessionId === sessionId);
  }

  record(key: string): ThreadRecord | undefined {
    return this.records.find((r) => r.key === key);
  }

  summaryOf(record: ThreadRecord): MaviSummary | null {
    return record.sessionId ? (this.summaries[record.sessionId] ?? null) : null;
  }

  status(record: ThreadRecord): ThreadStatus {
    return threadStatus(record, this.summaryOf(record), this.timelines[record.key] ?? null, this.isShown(record.key));
  }

  /** The focused pane's thread: what the rail marks as open and the changes column follows. */
  get openKey(): string | null {
    return this.focusedPane.key;
  }

  get focusedPane(): MaviPane {
    return this.panes.find((p) => p.id === this.focusedPaneId) ?? this.panes[0]!;
  }

  /** The pane showing `key`, if any. */
  paneShowing(key: string): MaviPane | undefined {
    return this.panes.find((p) => p.key === key);
  }

  /**
   * The one rule for "the reader can see this thread": the Mavi view is on
   * screen and some pane shows it. Status, seen-marks and notifications all ask here.
   */
  isShown(key: string): boolean {
    return this.viewing && this.panes.some((p) => p.key === key);
  }

  #persistPanes(): void {
    const keys = this.panes.map((p) => p.key);
    const focused = Math.max(0, this.panes.findIndex((p) => p.id === this.focusedPaneId));
    try {
      storage()?.setItem(PANES_KEY, JSON.stringify({ keys, focused }));
    } catch {
      /* storage full or blocked: in memory only */
    }
  }

  /**
   * Shows `key` in a pane and focuses it. A thread already on screen keeps
   * its pane (two composers on one conversation would race each other); else
   * it goes to `paneId`, or the focused pane when that one is gone.
   */
  #place(key: string, paneId?: string): void {
    const shown = this.paneShowing(key);
    const pane = shown ?? (paneId ? this.panes.find((p) => p.id === paneId) : undefined) ?? this.focusedPane;
    pane.key = key;
    this.focusedPaneId = pane.id;
    this.#persistPanes();
  }

  focusPane(paneId: string): void {
    if (this.focusedPaneId === paneId || !this.panes.some((p) => p.id === paneId)) return;
    this.focusedPaneId = paneId;
    this.#persistPanes();
  }

  /**
   * Opens a new pane to the right of the focused one, showing `key` (or the
   * new-thread form). A thread already on screen is focused where it is.
   * Resolves the pane's id, or null when the page already holds the most panes.
   */
  async split(key: string | null = null): Promise<string | null> {
    const shown = key ? this.paneShowing(key) : undefined;
    if (shown) {
      this.focusPane(shown.id);
      return shown.id;
    }
    if (this.panes.length >= MAX_MAVI_PANES) return null;
    const id = newPaneId();
    const at = this.panes.findIndex((p) => p.id === this.focusedPaneId);
    this.panes = [...this.panes.slice(0, at + 1), { id, key: null }, ...this.panes.slice(at + 1)];
    this.focusedPaneId = id;
    this.#persistPanes();
    if (key) await this.open(key, id);
    return id;
  }

  /** Closes a pane; its thread keeps running. The last pane stays, emptied to the new-thread form. */
  closePane(paneId: string): void {
    const index = this.panes.findIndex((p) => p.id === paneId);
    if (index < 0) return;
    if (this.panes.length === 1) {
      this.panes[0]!.key = null;
      this.#persistPanes();
      return;
    }
    const remaining = this.panes.filter((p) => p.id !== paneId);
    this.panes = remaining;
    if (this.focusedPaneId === paneId) this.focusedPaneId = remaining[Math.min(index, remaining.length - 1)]!.id;
    this.#persistPanes();
  }

  /** Points a pane at the new-thread form, leaving the thread it showed running. */
  clearPane(paneId: string): void {
    const pane = this.panes.find((p) => p.id === paneId);
    if (!pane || pane.key === null) return;
    pane.key = null;
    this.#persistPanes();
  }

  #persist(): void {
    writeThreadRecords(storage(), this.records);
  }

  /** Writes every thread's unsent words: its draft, then anything queued. */
  #saveUnsent(): void {
    const out: Record<string, string> = {};
    for (const record of this.records) {
      // Queued messages first: they were written before the draft.
      const queued = (this.queues[record.key] ?? []).filter((q) => q.trim().length > 0);
      const draft = this.drafts[record.key]?.trim();
      const parts = [...queued, ...(draft ? [draft] : [])];
      if (parts.length) out[record.key] = parts.join("\n\n");
    }
    try {
      const store = storage();
      if (Object.keys(out).length) store?.setItem(UNSENT_KEY, JSON.stringify(out));
      else store?.removeItem(UNSENT_KEY);
    } catch {
      /* storage full or blocked: in memory only */
    }
  }

  /** The composer's text for a thread changed. */
  setDraft(key: string, text: string): void {
    if (text) this.drafts[key] = text;
    else delete this.drafts[key];
    this.#saveUnsent();
  }

  /** The composer's attachments for a thread changed. */
  setDraftAttachments(key: string, attachments: readonly MaviAttachmentDraft[]): void {
    if (attachments.length > 0) this.draftAttachments[key] = [...attachments];
    else delete this.draftAttachments[key];
  }

  #onSummary(summary: MaviSummary): void {
    this.summaries[summary.id] = summary;
    const record = this.recordFor(summary.id);
    if (record) {
      let changed = false;
      if (summary.last_activity_ms > record.lastActivityAt) {
        record.lastActivityAt = summary.last_activity_ms;
        changed = true;
      }
      if (summary.conversation_id && record.conversationId !== summary.conversation_id) {
        record.conversationId = summary.conversation_id;
        changed = true;
      }
      if (summary.phase !== "ended" && summary.mode && record.mode !== summary.mode) {
        record.mode = summary.mode;
        changed = true;
      }
      if (this.isShown(record.key)) {
        record.seenAt = Date.now();
        changed = true;
      }
      // Status lines arrive often; storage is written only when a record moved.
      if (changed) this.#persist();
      if (summary.phase === "idle" || summary.phase === "ready") void this.#flushQueue(record.key);
      if (summary.phase === "ended") this.#returnQueue(record.key);
    }
  }

  /**
   * The agent ended with messages still queued: they go back to the composer
   * as a draft, where the person sees them, instead of being sent by surprise
   * after a resume.
   */
  #returnQueue(key: string): void {
    const queue = this.queues[key];
    const queuedAtts = this.queuedAttachments[key];
    const hasQueue = Boolean(queue?.length);
    const hasAtts = Boolean(queuedAtts?.some((list) => list.length > 0));
    if (!hasQueue && !hasAtts) return;
    if (hasQueue) {
      const nonEmpty = queue!.filter((q) => q.trim().length > 0);
      const draft = this.drafts[key]?.trim();
      const parts = [...nonEmpty, ...(draft ? [draft] : [])];
      if (parts.length > 0) this.drafts[key] = parts.join("\n\n");
      else delete this.drafts[key];
    }
    if (hasAtts) {
      const merged = mergeAttachments(this.draftAttachments[key] ?? [], queuedAtts!.flat());
      if (merged.items.length > 0) this.draftAttachments[key] = merged.items;
    }
    delete this.queues[key];
    delete this.queuedAttachments[key];
    this.#saveUnsent();
  }

  #fileListeners = new Set<(record: ThreadRecord, path: string) => void>();

  /**
   * Called with a repository-relative path each time a local thread's agent
   * applies an edit, and for each path that moved outside its edit tools when
   * a turn ends. Every thread, opened or not: the dock reloads open panes.
   */
  onFileChanged(listener: (record: ThreadRecord, path: string) => void): () => void {
    this.#fileListeners.add(listener);
    return () => this.#fileListeners.delete(listener);
  }

  #announceFiles(record: ThreadRecord, entries: MaviEntry[]): void {
    if (this.#fileListeners.size === 0 || record.target.kind !== "local") return;
    for (const path of changedPaths(record.target.root, entries)) {
      for (const listener of this.#fileListeners) listener(record, path);
    }
  }

  #onEntries(sessionId: string, entries: MaviEntry[]): void {
    const record = this.recordFor(sessionId);
    if (!record) return;
    this.#announceFiles(record, entries);
    if (this.#loading.has(record.key)) {
      const pending = this.#buffer.get(record.key) ?? [];
      pending.push(...entries);
      this.#buffer.set(record.key, pending);
      return;
    }
    const timeline = this.timelines[record.key];
    if (!timeline) return;
    for (const entry of entries) applyLine(timeline, entry.line, entry.seq, entry.at_ms ?? null);
  }

  /**
   * Opens a thread in a pane (the focused one unless `paneId` names another),
   * replays what the host kept, then follows it live.
   */
  async open(key: string, paneId?: string): Promise<void> {
    this.#place(key, paneId);
    const record = this.record(key);
    if (!record) return;
    if (this.viewing) {
      record.seenAt = Date.now();
      this.#persist();
    }
    await this.#ensureLoaded(record);
  }

  /** Fills a thread's timeline once: live events reach only timelines that exist. */
  async #ensureLoaded(record: ThreadRecord): Promise<void> {
    const key = record.key;
    if (this.timelines[key]) return;
    if (record.sessionId) {
      await this.#load(record);
      return;
    }
    if (record.conversationId && typeof maviClient.historyPage === "function") {
      await this.#loadHistory(record);
      return;
    }
    this.timelines[key] = emptyThread();
  }

  /** Hydrates a stopped thread once at a time from the local SQLite transcript index. */
  #loadHistory(record: ThreadRecord): Promise<void> {
    const running = this.#loads.get(record.key);
    if (running) return running;
    const load = this.#hydrateFromHistory(record).finally(() => this.#loads.delete(record.key));
    this.#loads.set(record.key, load);
    return load;
  }

  async #hydrateFromHistory(record: ThreadRecord): Promise<void> {
    const target = historyTargetFor(record);
    if (!target || typeof maviClient.historyPage !== "function") {
      if (!this.timelines[record.key]) this.timelines[record.key] = emptyThread();
      return;
    }
    try {
      const page = await maviClient.historyPage({ ...target, allowBackfill: true });
      if (!this.record(record.key)) return;
      const timeline = emptyThread();
      for (const entry of page.entries) applyLine(timeline, entry.line, entry.seq, entry.at_ms ?? null);
      this.timelines[record.key] = timeline;
      this.historyMeta[record.key] = metaFromPage(page);
      delete this.errors[record.key];
    } catch (error) {
      if (!this.record(record.key)) return;
      if (!this.timelines[record.key]) this.timelines[record.key] = emptyThread();
      this.errors[record.key] = error instanceof Error ? error.message : String(error);
    }
  }

  /** Runs an FTS5 full-text search over the thread's indexed history. */
  async searchHistory(key: string, query: string, limit?: number): Promise<MaviHistorySearchResult> {
    const record = this.record(key);
    const trimmed = query.trim();
    const fallbackTurns = this.historyMeta[key]?.totalTurns ?? this.timelines[key]?.turn ?? 0;
    if (!record || !trimmed || typeof maviClient.historySearch !== "function") {
      return { hits: [], totalTurns: fallbackTurns };
    }
    const target = historyTargetFor(record);
    if (!target) return { hits: [], totalTurns: fallbackTurns };
    return await maviClient.historySearch({
      ...target,
      query: trimmed,
      ...(limit !== undefined ? { limit } : {}),
    });
  }

  /**
   * Ensures `turn` is loaded in `timelines[key]`, paging a turn window from
   * SQLite when the turn lies outside the currently loaded slice.
   */
  async loadHistoryTurn(key: string, turn: number): Promise<boolean> {
    const existing = this.timelines[key];
    if (existing?.items.some((item) => item.turn === turn)) return true;
    const record = this.record(key);
    const target = record ? historyTargetFor(record) : null;
    if (!record || !target || typeof maviClient.historyPage !== "function") return false;
    const page = await maviClient.historyPage({
      ...target,
      fromTurn: Math.max(0, turn - 2),
      toTurn: turn + 2,
      allowBackfill: false,
    });
    if (!this.record(key)) return false;
    if (page.entries.length === 0) return false;
    const timeline = emptyThread();
    for (const entry of page.entries) applyLine(timeline, entry.line, entry.seq, entry.at_ms ?? null);
    this.timelines[key] = timeline;
    this.historyMeta[key] = metaFromPage(page);
    return true;
  }

  /** Restores the latest timeline window after inspecting an earlier history slice. */
  async loadLatestHistory(key: string): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    if (record.sessionId) {
      delete this.historyMeta[key];
      this.timelines[key] = emptyThread();
      await this.#load(record);
      return;
    }
    await this.#hydrateFromHistory(record);
  }

  /** Replays a thread's session once at a time: a second caller joins the first. */
  #load(record: ThreadRecord): Promise<void> {
    const running = this.#loads.get(record.key);
    if (running) return running;
    const load = this.#replay(record).finally(() => this.#loads.delete(record.key));
    this.#loads.set(record.key, load);
    return load;
  }

  async #replay(record: ThreadRecord): Promise<void> {
    if (!record.sessionId) return;
    this.#loading.add(record.key);
    const timeline = this.timelines[record.key] ?? emptyThread();
    try {
      const replay = await maviClient.events(record.sessionId, timeline.lastSeq);
      // Forgotten while the replay was on its way: nothing to fill.
      if (!this.record(record.key)) return;
      this.timelines[record.key] = timeline;
      const live = this.timelines[record.key]!;
      for (const entry of replay.entries) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
      this.#onSummary(replay.summary);
    } catch (error) {
      if (!this.record(record.key)) return;
      this.timelines[record.key] = timeline;
      this.errors[record.key] = error instanceof Error ? error.message : String(error);
    } finally {
      this.#loading.delete(record.key);
      const buffered = this.#buffer.get(record.key) ?? [];
      this.#buffer.delete(record.key);
      const live = this.timelines[record.key];
      if (live) for (const entry of buffered) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
    }
  }

  async create(options: NewThreadOptions): Promise<string> {
    // Bound before the first await: focus may move to another pane while the agent starts.
    const paneId = options.paneId ?? this.focusedPaneId;
    const request: StartRequest =
      options.target.kind === "local"
        ? { repoPath: options.target.repoPath, mode: options.mode }
        : { host: options.target.host, dir: options.target.dir, mode: options.mode };
    if (options.acknowledged) request.acknowledged = true;
    if (options.model) request.model = options.model;
    // The key exists before the agent does: the host names the agent's tabs by it.
    const threadKey = newKey();
    request.threadKey = threadKey;
    const summary = await maviClient.start(request);
    const target: MaviTarget = summary.target;
    const now = Date.now();
    const record: ThreadRecord = {
      key: threadKey,
      sessionId: summary.id,
      title: titleFrom(options.firstMessage || fallbackTitleForAttachments(options.attachments)),
      target,
      mode: options.mode,
      model: options.model ?? null,
      conversationId: null,
      createdAt: now,
      lastActivityAt: now,
      seenAt: now,
      movedToTerminalAt: null,
    };
    this.records = [record, ...this.records];
    this.summaries[summary.id] = summary;
    this.timelines[record.key] = emptyThread();
    this.#persist();
    this.#place(record.key, paneId);
    // Anything the agent printed before the record existed (a startup hook).
    await this.#load(record);
    try {
      await this.send(record.key, options.firstMessage, options.attachments);
    } catch (error) {
      // The thread exists either way: a retry from the form would start a
      // second agent (and, with a new worktree, a second worktree). The
      // message waits in the thread's composer with the reason beside it.
      if (options.firstMessage) this.drafts[record.key] = options.firstMessage;
      if (options.attachments?.length) this.draftAttachments[record.key] = [...options.attachments];
      this.#saveUnsent();
      this.errors[record.key] = error instanceof Error ? error.message : String(error);
    }
    return record.key;
  }

  /** Starts a new agent for a record whose agent is not running, resuming its conversation. */
  async resume(key: string, acknowledged = false): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const base: StartRequest =
      record.target.kind === "local"
        ? { repoPath: record.target.root, mode: record.mode as MaviModeId }
        : { host: record.target.host, dir: record.target.dir, mode: record.mode as MaviModeId };
    if (record.conversationId) base.resume = record.conversationId;
    if (record.model) base.model = record.model;
    if (acknowledged) base.acknowledged = true;
    base.threadKey = key;
    delete this.errors[key];
    const summary = await maviClient.start(base);
    record.sessionId = summary.id;
    this.summaries[summary.id] = summary;
    delete this.historyMeta[key];
    if (record.conversationId) {
      // The host seeds the conversation's earlier turns from Claude Code's
      // transcript into the new session, so the timeline is rebuilt from that
      // replay instead of keeping this run's partial copy beside it.
      this.timelines[key] = emptyThread();
      await this.#load(record);
    } else {
      if (!this.timelines[key]) this.timelines[key] = emptyThread();
      const timeline = this.timelines[key]!;
      // Sequence numbers, turns and cost restart with the new host session;
      // this run's turns stay above it.
      continueInNewSession(timeline);
      timeline.items.push({
        kind: "notice",
        id: `resume:${summary.id}`,
        turn: timeline.turn,
        tone: "info",
        text: "Started a new agent for this thread.",
      });
      // What it printed before this record pointed at it (a startup hook).
      await this.#load(record);
    }
    this.#persist();
  }

  /**
   * Takes over a conversation that ran elsewhere (a terminal tab): starts an
   * agent resuming it in `root`, with its earlier turns read from the
   * transcript, and opens the thread. The caller has ended the other side.
   */
  async adopt(options: {
    root: string;
    conversationId: string;
    mode: MaviModeId;
    acknowledged?: boolean;
    title?: string;
  }): Promise<string> {
    const paneId = this.focusedPaneId;
    const request: StartRequest = { repoPath: options.root, mode: options.mode, resume: options.conversationId };
    if (options.acknowledged) request.acknowledged = true;
    // A thread this conversation already had keeps its key (and its tabs);
    // otherwise the key minted here becomes the new thread's.
    const known = this.records.find(
      (r) =>
        r.conversationId?.toLowerCase() === options.conversationId.toLowerCase() &&
        r.target.kind === "local" &&
        r.target.root === options.root,
    );
    const mintedKey = known?.key ?? newKey();
    request.threadKey = mintedKey;
    const summary = await maviClient.start(request);
    const startedIn = summary.target.kind === "local" ? summary.target.root : null;
    const existing = this.records.find(
      (r) =>
        r.conversationId?.toLowerCase() === options.conversationId.toLowerCase() &&
        r.target.kind === "local" &&
        r.target.root === startedIn,
    );
    const now = Date.now();
    let record: ThreadRecord;
    let key: string;
    if (existing) {
      // The conversation was a Mavi thread before it moved to the terminal.
      record = existing;
      record.sessionId = summary.id;
      record.mode = options.mode;
      record.movedToTerminalAt = null;
      record.lastActivityAt = now;
      key = record.key;
    } else {
      key = mintedKey;
      record = {
        key,
        sessionId: summary.id,
        title: options.title?.trim() || "Continued from a terminal",
        target: summary.target,
        mode: options.mode,
        model: null,
        conversationId: options.conversationId.toLowerCase(),
        createdAt: now,
        lastActivityAt: now,
        seenAt: now,
        movedToTerminalAt: null,
      };
      this.records = [record, ...this.records];
    }
    this.summaries[summary.id] = summary;
    delete this.historyMeta[key];
    this.timelines[key] = emptyThread();
    this.#place(key, paneId);
    await this.#load(this.record(key) ?? record);
    // A thread adopted under a placeholder title takes its first prompt's.
    // Written through the store's own copy: a write to the object passed in
    // would not reach the page.
    const stored = this.record(key);
    if (stored && !existing && !options.title?.trim()) {
      const first = this.timelines[key]?.items.find((i) => i.kind === "user");
      if (first && first.kind === "user") stored.title = titleFrom(first.text);
    }
    this.#persist();
    return key;
  }

  /** Sends now when the agent is between turns, otherwise queues. */
  async send(key: string, text: string, attachments?: readonly MaviAttachmentDraft[]): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) throw new Error("Resume this thread before sending.");
    const items = [...(attachments ?? [])];
    const summary = this.summaries[record.sessionId];
    if (summary && (summary.phase === "working" || summary.phase === "approval")) {
      this.queues[key] = [...(this.queues[key] ?? []), text];
      this.queuedAttachments[key] = [...(this.queuedAttachments[key] ?? []), items];
      this.#saveUnsent();
      return;
    }
    const shared = this.sharedContext[key] ?? [];
    const outgoing = composeWithSharedContext(text, shared);
    const inputs = toAttachmentInputs(items);
    if (inputs.length > 0) await maviClient.send(record.sessionId, outgoing, inputs);
    else await maviClient.send(record.sessionId, outgoing);
    this.#dropDelivered(key, shared);
  }

  /**
   * Context shared into a thread rides with the next turn the host actually
   * takes, and is dropped only then: a failed send keeps it beside the composer.
   * Shares added while the send was on its way stay for the turn after.
   */
  #dropDelivered(key: string, delivered: readonly SharedContext[]): void {
    if (delivered.length === 0) return;
    const sent = new Set(delivered.map((c) => c.id));
    const left = (this.sharedContext[key] ?? []).filter((c) => !sent.has(c.id));
    if (left.length > 0) this.sharedContext[key] = left;
    else delete this.sharedContext[key];
  }

  /**
   * Holds `fromKey`'s work summary (or, without one, a bounded transcript of
   * its conversation) beside `toKey`'s composer, to go with its next message.
   * A second share from the same thread replaces the first. Resolves why not
   * when there is nothing to share or no room.
   */
  async shareContext(
    fromKey: string,
    toKey: string,
    kind?: SharedContextKind,
    range?: TranscriptRange,
  ): Promise<{ ok: true; context: SharedContext } | { ok: false; reason: string }> {
    if (fromKey === toKey) return { ok: false, reason: "A thread cannot share context with itself." };
    const from = this.record(fromKey);
    if (!from) return { ok: false, reason: "That thread is gone." };
    if (!this.record(toKey)) return { ok: false, reason: "The thread to share into is gone." };
    const chosen: SharedContextKind = kind ?? (from.workSummary?.text.trim() ? "summary" : "transcript");
    let text: string;
    if (chosen === "summary") {
      text = from.workSummary?.text ?? "";
      if (!text.trim()) return { ok: false, reason: `“${from.title}” has no work summary yet.` };
    } else {
      const hasRange = range?.fromTurn !== undefined || range?.toTurn !== undefined;
      if (hasRange && range?.fromTurn !== undefined && range?.toTurn !== undefined && range.fromTurn > range.toTurn) {
        return { ok: false, reason: "Start turn must be less than or equal to end turn." };
      }
      if (hasRange && from.conversationId && typeof maviClient.historyPage === "function") {
        const target = historyTargetFor(from);
        const page = target
          ? await maviClient.historyPage({
              ...target,
              ...(range?.fromTurn !== undefined ? { fromTurn: range.fromTurn } : {}),
              ...(range?.toTurn !== undefined ? { toTurn: range.toTurn } : {}),
              allowBackfill: true,
            })
          : null;
        if (page && page.entries.length > 0) {
          const temp = emptyThread();
          for (const entry of page.entries) applyLine(temp, entry.line, entry.seq, entry.at_ms ?? null);
          text = buildClientTranscript(temp, range);
        } else {
          await this.#ensureLoaded(from);
          text = buildClientTranscript(this.timelines[fromKey], range);
        }
      } else {
        // A thread never opened this run has no timeline: replay or hydrate it first.
        await this.#ensureLoaded(from);
        text = buildClientTranscript(this.timelines[fromKey], range);
      }
      if (!text.trim()) return { ok: false, reason: `“${from.title}” has no conversation to share yet.` };
    }
    const others = (this.sharedContext[toKey] ?? []).filter((c) => c.fromKey !== fromKey);
    if (others.length >= MAX_SHARED_CONTEXTS) {
      return { ok: false, reason: `At most ${MAX_SHARED_CONTEXTS} shares can wait for one message; remove one first.` };
    }
    const context: SharedContext = {
      id: newKey(),
      fromKey,
      fromTitle: from.title,
      kind: chosen,
      text: clipSharedText(text),
      createdAt: Date.now(),
    };
    const next = [...others, context];
    if (sharedContextBytes(next) > MAX_SHARED_BYTES) {
      return { ok: false, reason: "That would make the message too large for the agent; remove a share or share a work summary instead." };
    }
    this.sharedContext[toKey] = next;
    return { ok: true, context };
  }

  removeSharedContext(key: string, id: string): void {
    const left = (this.sharedContext[key] ?? []).filter((c) => c.id !== id);
    if (left.length > 0) this.sharedContext[key] = left;
    else delete this.sharedContext[key];
  }

  unqueue(key: string, index: number): void {
    const queue = this.queues[key];
    if (!queue) return;
    this.queues[key] = queue.filter((_, i) => i !== index);
    const queuedAtts = this.queuedAttachments[key];
    if (queuedAtts) {
      this.queuedAttachments[key] = queuedAtts.filter((_, i) => i !== index);
    }
    this.#saveUnsent();
  }

  async #flushQueue(key: string): Promise<void> {
    if (this.#flushing.has(key)) return;
    const queue = this.queues[key];
    const record = this.record(key);
    if (!queue?.length || !record?.sessionId) return;
    const queuedAtts = this.queuedAttachments[key] ?? [];
    this.#flushing.add(key);
    try {
      // All queued messages go as one turn, in the order they were written.
      const text = queue.filter((q) => q.trim().length > 0).join("\n\n");
      const mergedAtts = mergeAttachments([], queuedAtts.flat()).items;
      this.queues[key] = [];
      this.queuedAttachments[key] = [];
      const shared = this.sharedContext[key] ?? [];
      const outgoing = composeWithSharedContext(text, shared);
      const inputs = toAttachmentInputs(mergedAtts);
      if (inputs.length > 0) await maviClient.send(record.sessionId, outgoing, inputs);
      else await maviClient.send(record.sessionId, outgoing);
      this.#dropDelivered(key, shared);
      delete this.errors[key];
      this.#saveUnsent();
    } catch (error) {
      // Not sent (a turn the agent started itself, say): the messages go back
      // to the front of the queue, ahead of anything written since.
      this.queues[key] = [...queue, ...(this.queues[key] ?? [])];
      const restoredAtts = queue.map((_, i) => queuedAtts[i] ?? []);
      this.queuedAttachments[key] = [...restoredAtts, ...(this.queuedAttachments[key] ?? [])];
      this.#saveUnsent();
      this.errors[key] = error instanceof Error ? error.message : String(error);
    } finally {
      this.#flushing.delete(key);
    }
  }

  async answer(key: string, requestId: string, decision: "allow" | "deny", message?: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    await maviClient.answer(record.sessionId, requestId, decision, message);
  }

  async setMode(key: string, mode: MaviModeId, acknowledged = false): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if (record.mode === mode && (!live || summary?.mode === mode)) return;
    if (live && record.sessionId) {
      const updated = await maviClient.setMode(record.sessionId, mode, acknowledged);
      const existing = this.summaries[updated.id];
      if (!existing || (existing.phase !== "ended" && updated.last_activity_ms >= existing.last_activity_ms)) {
        this.summaries[updated.id] = updated;
      }
      const current = this.record(key);
      if (current && current.sessionId === updated.id && this.summaries[updated.id]?.phase !== "ended") {
        current.mode = updated.mode;
        this.#persist();
      }
      return;
    }
    record.mode = mode;
    this.#persist();
  }

  async interrupt(key: string): Promise<void> {
    const record = this.record(key);
    if (record?.sessionId) await maviClient.interrupt(record.sessionId);
  }

  async stop(key: string): Promise<void> {
    const record = this.record(key);
    if (record?.sessionId) await maviClient.stop(record.sessionId);
  }

  async summarize(
    key: string,
    options: { engine?: MaviSummaryEngine; model?: string; baseUrl?: string } = {},
  ): Promise<ThreadWorkSummary | null> {
    const record = this.record(key);
    if (!record || this.summarizing[key]) return null;
    this.summarizing[key] = true;
    delete this.summaryErrors[key];
    try {
      const summary = this.summaryOf(record);
      const timeline = this.timelines[key];
      const touched = new Set<string>(summary?.touched ?? []);
      if (timeline) {
        for (const tf of Object.values(timeline.turnFiles)) {
          for (const m of tf.moved) {
            if (m.path) touched.add(m.path);
          }
        }
      }
      const transcript = buildClientTranscript(timeline);
      const request: SummarizeRequest = {
        title: record.title,
        ...(record.sessionId ? { sessionId: record.sessionId } : {}),
        ...(transcript ? { transcript } : {}),
        ...(touched.size > 0 ? { touched: [...touched] } : {}),
        ...(record.target.kind === "local" ? { repoPath: record.target.root } : {}),
        ...(options.engine ? { engine: options.engine } : {}),
        ...(options.model ? { model: options.model } : {}),
        ...(options.baseUrl ? { baseUrl: options.baseUrl } : {}),
      };
      const result = await maviClient.summarize(request);
      const current = this.record(key);
      if (!current) return null;
      const workSummary: ThreadWorkSummary = {
        text: result.text.slice(0, 8000),
        model: result.model,
        engine: result.engine,
        createdAt: Date.now(),
        ...(result.truncated ? { truncated: true } : {}),
        ...(result.warnings.length > 0 ? { warnings: result.warnings.slice(0, 4) } : {}),
      };
      current.workSummary = workSummary;
      this.#persist();
      return workSummary;
    } catch (error) {
      if (this.record(key)) {
        this.summaryErrors[key] = error instanceof Error ? error.message : String(error);
      }
      return null;
    } finally {
      delete this.summarizing[key];
    }
  }

  clearSummary(key: string): void {
    delete this.summaryErrors[key];
    const record = this.record(key);
    if (record?.workSummary) {
      record.workSummary = null;
      this.#persist();
    }
  }

  forget(key: string): void {
    const record = this.record(key);
    if (record?.sessionId && this.summaries[record.sessionId]?.phase !== "ended") void maviClient.stop(record.sessionId);
    // Forgetting a thread ends its terminal tabs too; a stop or interrupt does not.
    if (record) {
      childTabs.forget(key);
      void closeThreadChildren(key).catch(() => {});
      const target = historyTargetFor(record);
      if (target && typeof maviClient.historyForget === "function") {
        void maviClient.historyForget(target).catch(() => {});
      }
    }
    this.records = this.records.filter((r) => r.key !== key);
    delete this.timelines[key];
    delete this.historyMeta[key];
    delete this.queues[key];
    delete this.queuedAttachments[key];
    delete this.drafts[key];
    delete this.draftAttachments[key];
    delete this.sharedContext[key];
    this.#saveUnsent();
    delete this.errors[key];
    delete this.summarizing[key];
    delete this.summaryErrors[key];
    this.#buffer.delete(key);
    if (record?.sessionId) delete this.summaries[record.sessionId];
    let emptied = false;
    for (const pane of this.panes) {
      if (pane.key === key) {
        pane.key = null;
        emptied = true;
      }
    }
    if (emptied) this.#persistPanes();
    this.#persist();
  }

  /** Records that the conversation now lives in a terminal tab, or no longer does. */
  markMoved(key: string, moved: boolean): void {
    const record = this.record(key);
    if (!record) return;
    if (!!record.movedToTerminalAt === moved) return;
    record.movedToTerminalAt = moved ? Date.now() : null;
    this.#persist();
    // Said in the conversation too, so the agent's exit that follows reads
    // as the hand-off it is, not as a failure.
    const timeline = this.timelines[key];
    timeline?.items.push({
      kind: "notice",
      id: `moved:${record.movedToTerminalAt ?? Date.now()}:${moved ? 1 : 0}`,
      turn: timeline.turn,
      tone: "info",
      text: moved ? "Moved to a Claude Code tab in the terminal dock; the agent here ends." : "The move to the terminal did not happen; the conversation stays here.",
    });
  }

  /** Waits until the host says the thread's agent has exited, up to `ms`. */
  async waitForEnd(key: string, ms = 5000): Promise<boolean> {
    const started = Date.now();
    for (;;) {
      const record = this.record(key);
      const summary = record ? this.summaryOf(record) : null;
      if (!summary || summary.phase === "ended") return true;
      if (Date.now() - started > ms) return false;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }

  rename(key: string, title: string): void {
    const record = this.record(key);
    if (!record) return;
    record.title = title.trim().slice(0, 200) || record.title;
    this.#persist();
  }

  setViewing(on: boolean): void {
    this.viewing = on;
    if (!on) return;
    let changed = false;
    for (const pane of this.panes) {
      const record = pane.key ? this.record(pane.key) : undefined;
      if (record) {
        record.seenAt = Date.now();
        changed = true;
      }
    }
    if (changed) this.#persist();
  }

  requestCompose(message: string, options: { newWorktree?: boolean } = {}): void {
    this.composeRequest = {
      id: (this.composeRequest?.id ?? 0) + 1,
      message,
      newWorktree: options.newWorktree === true,
    };
  }

  /** How many threads need the reader, for the header badge and the dock pill. */
  attention(): { needsYou: number; failed: number; firstNeedsYou: string | null } {
    let needsYou = 0;
    let failed = 0;
    let firstNeedsYou: string | null = null;
    for (const record of this.records) {
      const status = this.status(record);
      if (status === "needs_you") {
        needsYou += 1;
        firstNeedsYou ??= record.key;
      } else if (status === "failed") {
        failed += 1;
      }
    }
    return { needsYou, failed, firstNeedsYou };
  }

  /** Files running threads in `root` have edited, for the Explorer's Live pulse. */
  touchedIn(root: string): { path: string; key: string; title: string; working: boolean }[] {
    const out: { path: string; key: string; title: string; working: boolean }[] = [];
    const norm = (p: string) => p.replace(/[\\/]+$/, "");
    for (const record of this.records) {
      if (record.target.kind !== "local" || norm(record.target.root) !== norm(root)) continue;
      const summary = this.summaryOf(record);
      if (!summary || summary.phase === "ended") continue;
      const working = summary.phase === "working" || summary.phase === "approval";
      for (const path of summary.touched) out.push({ path, key: record.key, title: record.title, working });
    }
    return out;
  }
}

export const maviStore = new MaviStore();
