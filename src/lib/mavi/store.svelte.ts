/**
 * Mavi's page-side state: thread records, host summaries, and the timelines
 * of the threads opened in this run. One instance for the app.
 *
 * Live events are applied only to timelines that are loaded (a thread opened
 * at least once this run); every thread's status comes from the host's
 * summary (`mavi-status`), so the rail never has to replay a thread it is not
 * showing.
 */
import { get } from "svelte/store";
import { applyLine, continueInNewSession, emptyThread } from "./reduce";
import { fallbackTitleForAttachments, mergeAttachments, toAttachmentInputs } from "./attachments";
import { changedPaths } from "./files";
import { worktreeSetupNotices } from "../branches/types";
import { repoStore } from "../stores/repoStore";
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
import { isEffortLevel, type EffortLevel } from "../terminal/agentDefaults";
import { maviClient, MAVI_SSH_MODES, onMaviEvents, onMaviStatus, type MaviModeId, type StartRequest } from "./client";
import { FALLBACK_HARNESSES, harnessForRecord, resolveThreadHarnessMeta } from "./harnesses";
import { maviPrefs } from "./prefs.svelte";
import { terminalHolding } from "./terminalGuard";
import { formatMaviError, type MaviError } from "./errors";
import { describeError } from "../ui/copy/describeFailure";
import { isEffortLevel, type EffortLevel } from "../terminal/agentDefaults";
import {
  ownedMaviWorktreeOf,
  readThreadRecords,
  threadStatus,
  titleFrom,
  writeThreadRecords,
  type ThreadRecord,
  type ThreadStatus,
} from "./threads";
import type {
  HarnessDescriptor,
  MaviAttachmentDraft,
  MaviBackend,
  MaviBackendCapabilities,
  MaviEntry,
  MaviHistoryRequest,
  MaviHistoryStatus,
  MaviSummary,
  MaviSummaryEngine,
  MaviTarget,
  SummarizeRequest,
  ThreadState,
  ThreadWorkSummary,
  ToolItem,
} from "./types";

const DEFAULT_LOCAL_MODES: readonly string[] = ["inspect", "ask", "edit", "auto_review", "preapproved", "bypass"];
const DEFAULT_SSH_MODES: readonly string[] = ["inspect", "ask", "edit"];

const FALLBACK_BACKENDS: readonly MaviBackendCapabilities[] = [
  {
    backend: "claude",
    id: "claude",
    label: "Claude Code",
    launcher_id: null,
    installed: true,
    binary: "claude",
    supports_local: true,
    supports_ssh: true,
    supports_resume: true,
    supports_live_mode_switch: true,
    supports_attachments: true,
    local_modes: DEFAULT_LOCAL_MODES,
    ssh_modes: DEFAULT_SSH_MODES,
  },
  {
    backend: "codex",
    id: "codex",
    label: "Codex",
    launcher_id: null,
    installed: true,
    binary: "codex",
    supports_local: true,
    supports_ssh: true,
    supports_resume: true,
    supports_live_mode_switch: true,
    supports_attachments: false,
    local_modes: DEFAULT_LOCAL_MODES,
    ssh_modes: DEFAULT_SSH_MODES,
  },
];

const MAX_CLIENT_TRANSCRIPT_CHARS = 24_000;
const MAX_OPENING_PROMPT_CHARS = 2_000;
const OMITTED_TURNS_MARKER = "[earlier turns omitted]";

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
    let line: string | null = null;
    let isUser = false;
    if (item.kind === "user") {
      // Context shared in from another thread is that thread's, not this one's:
      // naming it keeps a share back from nesting one transcript in another.
      const { contexts, body } = splitSharedContext(item.text);
      const sharedNote = contexts.map((c) => `[shared context from “${c.fromTitle}”]`).join(" ");
      const text = [sharedNote, body.trim()].filter(Boolean).join(" ");
      const attNames =
        item.attachments
          ?.map((a) => (a.kind === "element_context" ? `element context: ${a.name}` : a.name))
          .filter(Boolean) ?? [];
      const attNote = attNames.length > 0 ? `[attached: ${attNames.join(", ")}]` : "";
      if (text) {
        const clipped = text.length > 2000 ? `${text.slice(0, 1999)}…` : text;
        line = attNote ? `User: ${clipped} ${attNote}` : `User: ${clipped}`;
        isUser = true;
      } else if (attNote) {
        line = `User: ${attNote}`;
        isUser = true;
      }
    } else if (item.kind === "assistant") {
      const text = item.text.trim();
      if (text) line = `Assistant: ${text.length > 2000 ? `${text.slice(0, 1999)}…` : text}`;
    } else if (item.kind === "tool") {
      const arg = toolPrimaryArg(item);
      line = arg ? `Tool ${item.name} (${item.status}): ${arg}` : `Tool ${item.name} (${item.status})`;
    } else if (item.kind === "turn_end") {
      if (item.summary?.detail || item.summary?.needsAction) {
        const parts = [`Turn summary [${item.summary.category || (item.ok ? "ok" : "failed")}]`];
        if (item.summary.detail) parts.push(item.summary.detail.trim());
        if (item.summary.needsAction) parts.push(`(needs action: ${item.summary.needsAction.trim()})`);
        line = parts.join(": ");
      } else if (!item.ok) {
        line = `Turn ${item.turn} ended (${item.subtype})`;
      }
    } else if (item.kind === "notice" && item.tone === "error") {
      line = `Notice: ${item.text.trim()}`;
    }
    if (line) entries.push({ line, isUser });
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

/** Maximum number of off-pane timelines kept in memory; older ones evict and replay on reopen. */
export const MAX_OFF_PANE_TIMELINES = 4;

/** Fallback flush interval (ms) when `document.hidden` pauses `requestAnimationFrame`. */
const HIDDEN_FLUSH_MS = 16;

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

export interface MaviComposeOptions {
  newWorktree?: boolean;
  repoPath?: string;
  baseBranch?: string;
  branchName?: string;
  /** Composer attachments (e.g. a browser element screenshot) to stage in the new-thread form. */
  attachments?: readonly MaviAttachmentDraft[];
}

export interface MaviComposeRequest {
  id: number;
  message: string;
  newWorktree: boolean;
  repoPath?: string;
  baseBranch?: string;
  branchName?: string;
  attachments?: readonly MaviAttachmentDraft[];
}

export interface NewThreadWorktree {
  parentRepo: string;
  worktreePath: string;
  branch: string;
  ownedByMavi: boolean;
}

export interface NewThreadOptions {
  target: { kind: "local"; repoPath: string } | { kind: "ssh"; host: string; dir: string };
  backend?: MaviBackend;
  launcherId?: string | null;
  launcherLabel?: string | null;
  mode: MaviModeId;
  acknowledged?: boolean;
  model?: string;
  /** Registry harness id (`claude`, `codex`, `agy`, or `acp:<id>`). */
  harnessId?: string;
  effort?: EffortLevel;
  firstMessage: string;
  attachments?: readonly MaviAttachmentDraft[];
  /** The pane the thread opens in; the focused one when absent. */
  paneId?: string;
  /** Branch checked out when the thread starts (for existing checkouts or new worktrees). */
  branch?: string | null;
  /** Ownership metadata when Mavi created a sibling worktree for this thread. */
  worktree?: NewThreadWorktree;
}

export interface ForgetThreadOptions {
  /** Remove the Mavi-created sibling worktree from disk before forgetting the thread. */
  removeWorktree?: boolean;
  /** Also delete the local `mavi/*` branch after removing the worktree. */
  deleteBranch?: boolean;
  /** Force-remove a dirty worktree (only after explicit user confirmation). */
  forceWorktree?: boolean;
}

export interface ForgetThreadResult {
  ok: boolean;
  forgotten: boolean;
  worktreeRemoved: boolean;
  branchDeleted: boolean;
  dirtyBlocked?: boolean;
  error?: string;
  notices: string[];
}

function isDirtyWorktreeError(message: string): boolean {
  return /modified or untracked|uncommitted|dirty|contains modified|use --force/i.test(message);
}

/** Host startup lifecycle state for MaviView's startup banner and retry coordinator. */
export type MaviHostStatus = "idle" | "connecting" | "ready" | "error";

/** Maximum automatic backoff attempts after an initial host startup failure. */
export const MAX_HOST_AUTO_RETRIES = 2;

/** Initial backoff delay in milliseconds before the first automatic host retry. */
export const HOST_RETRY_BASE_MS = 1000;

export interface DiffMaviOrigin {
  readonly threadKey: string;
  readonly repoPath: string;
}

export type SendToMaviThreadResult =
  | { readonly ok: true; readonly mode: "sent"; readonly queued: boolean }
  | { readonly ok: true; readonly mode: "draft" }
  | { readonly ok: false; readonly mode: "missing" };

function normalizeRepoPath(path: string): string {
  return path.replace(/[\\/]+$/, "");
}

class MaviStore {
  records = $state<ThreadRecord[]>([]);
  harnesses = $state<HarnessDescriptor[]>([...FALLBACK_HARNESSES]);
  harnessesLoaded = $state(false);
  summaries = $state<Record<string, MaviSummary>>({});
  timelines = $state<Record<string, ThreadState>>({});
  backends = $state<MaviBackendCapabilities[]>([...FALLBACK_BACKENDS]);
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
  composeRequest = $state<MaviComposeRequest | null>(null);
  hostStatus = $state<MaviHostStatus>("idle");
  hostError = $state<MaviError | null>(null);
  /** 1-based index of the currently scheduled automatic host retry, or 0 when none is pending. */
  hostRetryAttempt = $state(0);
  /** The Mavi thread that handed off to the Diff tab, for one-click return & comment delivery. */
  diffOrigin = $state<DiffMaviOrigin | null>(null);
  errors = $state<Record<string, MaviError>>({});
  /** Read-only transcript availability for stopped threads loaded without a live session. */
  historyStatus = $state<Record<string, { status: MaviHistoryStatus; reason: string | null }>>({});
  reconfiguring = $state<Record<string, boolean>>({});
  /** Active SSH attachment staging upload progress per thread key. */
  uploading = $state<Record<string, { count: number } | undefined>>({});
  summarizing = $state<Record<string, boolean>>({});
  summaryErrors = $state<Record<string, string>>({});
  #started = false;
  #buffer = new Map<string, MaviEntry[]>();
  #pendingEntries = new Map<string, MaviEntry[]>();
  #flushFrame: number | null = null;
  #flushTimer: ReturnType<typeof setTimeout> | null = null;
  #loading = new Set<string>();
  #flushing = new Set<string>();
  #suppressFlushOnce = new Set<string>();
  #steering = new Set<string>();
  #loads = new Map<string, Promise<void>>();
  #timelineOrder = new Set<string>();
  #init: Promise<void> | null = null;
  #hostRetryTimer: ReturnType<typeof setTimeout> | null = null;
  #hostRetryGeneration = 0;
  #autoRetryCount = 0;

  /**
   * Starts listening and reads what the host already runs. Idempotent; a
   * failed start schedules at most `MAX_HOST_AUTO_RETRIES` bounded backoff
   * retries and re-throws so every caller sees its error.
   */
  init(): Promise<void> {
    if (!this.#init) {
      this.#clearHostRetryTimer();
      this.#init = this.#runInit(true);
    }
    return this.#init;
  }

  /**
   * Cancels any pending automatic retry timer and attempts host startup
   * immediately. Resolves cleanly after updating `hostStatus` and `hostError`.
   */
  async retryHost(): Promise<void> {
    this.cancelHostRetry();
    this.#autoRetryCount = 0;
    this.hostRetryAttempt = 0;
    if (!this.#init) {
      this.#init = this.#runInit(false);
    }
    try {
      await this.#init;
    } catch {
      // `hostStatus` and `hostError` already reflect the failure.
    }
  }

  /** Cancels any pending automatic host retry timers (e.g. on MaviView unmount). */
  cancelHostRetry(): void {
    this.#hostRetryGeneration += 1;
    this.#clearHostRetryTimer();
    this.hostRetryAttempt = 0;
  }

  #clearHostRetryTimer(): void {
    if (this.#hostRetryTimer !== null) {
      clearTimeout(this.#hostRetryTimer);
      this.#hostRetryTimer = null;
    }
  }

  async #runInit(allowAutoRetry: boolean): Promise<void> {
    const generation = this.#hostRetryGeneration;
    this.hostStatus = "connecting";
    try {
      await this.#start();
      this.#clearHostRetryTimer();
      this.#autoRetryCount = 0;
      this.hostRetryAttempt = 0;
      this.hostError = null;
      this.hostStatus = "ready";
    } catch (error) {
      this.#init = null;
      this.hostError = formatMaviError(
        "host",
        { verb: "reach", object: "the Mavi host" },
        error,
        { retryable: true, severity: "error" },
      );
      this.hostStatus = "error";
      if (allowAutoRetry && generation === this.#hostRetryGeneration && this.#autoRetryCount < MAX_HOST_AUTO_RETRIES) {
        const delay = HOST_RETRY_BASE_MS * 2 ** this.#autoRetryCount;
        this.#autoRetryCount += 1;
        this.hostRetryAttempt = this.#autoRetryCount;
        this.#hostRetryTimer = setTimeout(() => {
          this.#hostRetryTimer = null;
          if (generation !== this.#hostRetryGeneration || this.hostStatus === "ready") return;
          this.#init ??= this.#runInit(true);
          void this.#init.catch(() => {});
        }, delay);
      } else if (generation === this.#hostRetryGeneration) {
        this.hostRetryAttempt = 0;
      }
      throw error;
    }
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
      const unlistenEvents = await onMaviEvents((id, entries) => this.#onEntries(id, entries));
      try {
        await onMaviStatus((summary) => this.#onSummary(summary));
      } catch (error) {
        unlistenEvents();
        throw error;
      }
      this.#started = true;
    }
    // When the host cannot be asked, sessions are left as they were: calling
    // them "not running" would invite a second agent on a live conversation.
    void this.refreshHarnesses();
    const live = await maviClient.list();
    void this.refreshBackends();
    const known = new Set(live.map((s) => s.id));
    for (const record of this.records) {
      if (record.sessionId && !known.has(record.sessionId)) {
        delete this.summaries[record.sessionId];
        this.#pendingEntries.delete(record.sessionId);
        record.sessionId = null;
      }
    }
    for (const id of Object.keys(this.summaries)) {
      if (!known.has(id)) delete this.summaries[id];
    }
    for (const summary of live) this.#onSummary(summary);
    this.#persist();
    // Restored panes replay their threads; a load that fails says so in its pane.
    for (const pane of this.panes) {
      const record = pane.key ? this.record(pane.key) : undefined;
      if (record) void this.#ensureLoaded(record);
    }
    if (maviPrefs.autoResumeOnStartup) {
      void this.#autoResumeSaved();
    }
  }

  /**
   * Opt-in startup auto-resume for idle local and SSH threads with saved
   * conversation IDs. Enforces one-process-per-conversation (skips threads
   * moved to or active in a terminal tab), one live local thread per worktree,
   * the `MAX_LIVE` cap, and `MAVI_SSH_MODES` (while letting the Rust host
   * enforce `repository_trust` and `bypass` acknowledgement).
   */
  async #autoResumeSaved(): Promise<void> {
    const MAX_LIVE = 12;
    const norm = (p: string) => p.replace(/[\\/]+$/, "").toLowerCase();
    const liveLocalRoots = new Set<string>();
    let liveCount = 0;
    for (const record of this.records) {
      const summary = this.summaryOf(record);
      if (summary && summary.phase !== "ended") {
        liveCount += 1;
        if (record.target.kind === "local") liveLocalRoots.add(norm(record.target.root));
      }
    }
    const candidates = [...this.records].sort((a, b) => b.lastActivityAt - a.lastActivityAt);
    for (const record of candidates) {
      if (liveCount >= MAX_LIVE) break;
      if (record.sessionId || !record.conversationId || record.movedToTerminalAt) continue;
      if (terminalHolding(record.conversationId)) continue;
      if (record.target.kind === "ssh" && !MAVI_SSH_MODES.includes(record.mode as MaviModeId)) continue;
      if (record.target.kind === "local") {
        const rootKey = norm(record.target.root);
        if (liveLocalRoots.has(rootKey)) continue;
      }
      try {
        await this.resume(record.key, false);
        liveCount += 1;
        if (record.target.kind === "local") liveLocalRoots.add(norm(record.target.root));
      } catch {
        // Untrusted repository, unacknowledged bypass, unreachable SSH host, or
        // missing transcript: leave the thread idle with its cached timeline.
      }
    }
  }

  async refreshBackends(): Promise<MaviBackendCapabilities[]> {
    try {
      const list = await maviClient.backends();
      if (Array.isArray(list) && list.length > 0) {
        this.backends = list;
      }
    } catch {
      /* keep fallback or last known backend list when host is unavailable */
    }
    return this.backends;
  }

  capabilitiesFor(backend: MaviBackend = "claude", launcherId?: string | null): MaviBackendCapabilities | null {
    if (backend === "acp") {
      return (
        this.backends.find((b) => b.backend === "acp" && b.launcher_id === launcherId) ??
        this.backends.find((b) => b.backend === "acp") ??
        null
      );
    }
    return this.backends.find((b) => b.backend === backend) ?? null;
  }

  async refreshHarnesses(): Promise<HarnessDescriptor[]> {
    try {
      const list = await maviClient.harnesses();
      if (Array.isArray(list) && list.length > 0) {
        this.harnesses = list;
        this.harnessesLoaded = true;
      }
    } catch {
      /* keep existing/fallback harnesses when host query is unavailable */
    }
    return this.harnesses;
  }

  harnessOf(record: Pick<ThreadRecord, "harnessId" | "backend" | "launcherId">): HarnessDescriptor {
    return harnessForRecord(record, this.harnesses);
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
    return threadStatus(
      record,
      this.summaryOf(record),
      this.timelines[record.key] ?? null,
      this.isShown(record.key),
      childTabs.waiting(record.key),
    );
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

  /** Marks `key` as the most recently used timeline in the off-pane LRU cache. */
  #touchTimeline(key: string): void {
    this.#timelineOrder.delete(key);
    this.#timelineOrder.add(key);
  }

  /**
   * Evicts the least-recently-used off-pane timelines past `MAX_OFF_PANE_TIMELINES`.
   * Threads shown in any pane or currently replaying in `#loading` / `#loads` are
   * never evicted; evicted timelines replay transparently from `maviClient.events`
   * on reopen, so their frame-batched `#pendingEntries` are dropped with them.
   */
  #evictTimelines(): void {
    const shown = new Set<string>();
    for (const pane of this.panes) {
      if (pane.key) shown.add(pane.key);
    }
    for (const key of this.#loads.keys()) shown.add(key);
    const candidates: string[] = [];
    for (const key of this.#timelineOrder) {
      if (!(key in this.timelines)) {
        this.#timelineOrder.delete(key);
        continue;
      }
      if (shown.has(key) || this.#loading.has(key)) continue;
      candidates.push(key);
    }
    for (const key of Object.keys(this.timelines)) {
      if (!this.#timelineOrder.has(key) && !shown.has(key) && !this.#loading.has(key)) {
        candidates.unshift(key);
      }
    }
    let excess = candidates.length - MAX_OFF_PANE_TIMELINES;
    for (const key of candidates) {
      if (excess <= 0) break;
      delete this.timelines[key];
      this.#buffer.delete(key);
      const record = this.record(key);
      if (record?.sessionId) this.#pendingEntries.delete(record.sessionId);
      this.#timelineOrder.delete(key);
      excess -= 1;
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
    this.#touchTimeline(key);
    this.#persistPanes();
    this.#evictTimelines();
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
    const closedKey = this.panes[index]!.key;
    if (closedKey) this.#touchTimeline(closedKey);
    if (this.panes.length === 1) {
      this.panes[0]!.key = null;
      this.#persistPanes();
      this.#evictTimelines();
      return;
    }
    const remaining = this.panes.filter((p) => p.id !== paneId);
    this.panes = remaining;
    if (this.focusedPaneId === paneId) this.focusedPaneId = remaining[Math.min(index, remaining.length - 1)]!.id;
    this.#persistPanes();
    this.#evictTimelines();
  }

  /** Points a pane at the new-thread form, leaving the thread it showed running. */
  clearPane(paneId: string): void {
    const pane = this.panes.find((p) => p.id === paneId);
    if (!pane || pane.key === null) return;
    const prevKey = pane.key;
    pane.key = null;
    this.#touchTimeline(prevKey);
    this.#persistPanes();
    this.#evictTimelines();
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

  /**
   * Stages browser element context (and optional screenshot) drafts into a
   * thread's composer without ever auto-submitting the turn.
   */
  stageElementContext(
    key: string,
    incoming: readonly MaviAttachmentDraft[],
    note?: string,
  ): { staged: number; dropped: number } {
    const existing = this.draftAttachments[key] ?? [];
    const { items, dropped } = mergeAttachments(existing, incoming);
    this.setDraftAttachments(key, items);
    const cleanNote = note?.trim();
    if (cleanNote) {
      const prevDraft = (this.drafts[key] ?? "").trim();
      this.setDraft(key, prevDraft ? `${prevDraft}\n${cleanNote}` : cleanNote);
    }
    return { staged: Math.max(0, items.length - existing.length), dropped };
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
      if (summary.backend && record.backend !== summary.backend) {
        record.backend = summary.backend;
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
      if (summary.phase !== "ended" && summary.effort && isEffortLevel(summary.effort) && record.effort !== summary.effort) {
        record.effort = summary.effort;
        changed = true;
      }
      if (Number.isFinite(summary.cost_usd) && summary.cost_usd > (record.costUsd ?? 0)) {
        record.costUsd = summary.cost_usd;
        changed = true;
      }
      if (summary.phase !== "ended" && summary.model !== undefined && record.model !== summary.model) {
        record.model = summary.model;
        changed = true;
      }
      if (summary.phase !== "ended" && summary.effort !== undefined) {
        const nextEffort = isEffortLevel(summary.effort) ? summary.effort : null;
        if ((record.effort ?? null) !== nextEffort) {
          record.effort = nextEffort;
          changed = true;
        }
      }
      if (this.isShown(record.key)) {
        record.seenAt = Date.now();
        changed = true;
      }
      // Status lines arrive often; storage is written only when a record moved.
      if (changed) this.#persist();
      if ((summary.phase === "idle" || summary.phase === "ready") && !summary.reconnecting) {
        if (!this.#suppressFlushOnce.delete(record.key)) {
          void this.#flushQueue(record.key);
        }
      }
      if (summary.phase === "ended") {
        this.#suppressFlushOnce.delete(record.key);
        this.#returnQueue(record.key);
      }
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

  #applyBufferedEntries(sessionId: string, entries: MaviEntry[]): void {
    const record = this.recordFor(sessionId);
    if (!record) return;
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

  #flushPendingEntries(): void {
    if (this.#flushFrame !== null) {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(this.#flushFrame);
      this.#flushFrame = null;
    }
    if (this.#flushTimer !== null) {
      clearTimeout(this.#flushTimer);
      this.#flushTimer = null;
    }
    if (this.#pendingEntries.size === 0) return;
    const batch = this.#pendingEntries;
    this.#pendingEntries = new Map();
    for (const [sessionId, entries] of batch) {
      this.#applyBufferedEntries(sessionId, entries);
    }
  }

  #flushPendingForSession(sessionId: string | null | undefined): void {
    if (!sessionId) return;
    const entries = this.#pendingEntries.get(sessionId);
    if (!entries) return;
    this.#pendingEntries.delete(sessionId);
    this.#applyBufferedEntries(sessionId, entries);
  }

  #scheduleEntryFlush(): void {
    const hidden = typeof document !== "undefined" && document.hidden;
    if (hidden) {
      if (this.#flushTimer === null) {
        this.#flushTimer = setTimeout(() => {
          this.#flushTimer = null;
          this.#flushPendingEntries();
        }, HIDDEN_FLUSH_MS);
      }
      return;
    }
    if (this.#flushFrame === null) {
      this.#flushFrame = requestAnimationFrame(() => {
        this.#flushFrame = null;
        this.#flushPendingEntries();
      });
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
    if (typeof requestAnimationFrame === "function") {
      const queued = this.#pendingEntries.get(sessionId);
      if (queued) queued.push(...entries);
      else this.#pendingEntries.set(sessionId, [...entries]);
      this.#scheduleEntryFlush();
      return;
    }
    for (const entry of entries) applyLine(timeline, entry.line, entry.seq, entry.at_ms ?? null);
  }

  /**
   * Opens a thread in a pane (the focused one unless `paneId` names another),
   * replays what the host kept, then follows it live.
   */
  async open(key: string, paneId?: string): Promise<void> {
    this.#place(key, paneId);
    this.#evictTimelines();
    const record = this.record(key);
    if (!record) return;
    if (this.viewing) {
      record.seenAt = Date.now();
      this.#persist();
    }
    await this.#ensureLoaded(record);
  }

  /** Fills a thread's timeline once: live sessions replay, stopped threads load saved history read-only. */
  async #ensureLoaded(record: ThreadRecord): Promise<void> {
    const key = record.key;
    this.#touchTimeline(key);
    if (this.timelines[key]) {
      this.#evictTimelines();
      return;
    }
    if (record.sessionId) {
      await this.#load(record);
      this.#evictTimelines();
      return;
    }
    await this.#loadHistory(record);
    this.#evictTimelines();
  }

  /** Replays a thread's session once at a time: a second caller joins the first. */
  #load(record: ThreadRecord): Promise<void> {
    const running = this.#loads.get(record.key);
    if (running) return running;
    const load = this.#replay(record).finally(() => {
      if (this.#loads.get(record.key) === load) this.#loads.delete(record.key);
    });
    this.#loads.set(record.key, load);
    return load;
  }

  /**
   * Loads a stopped thread read-only, deduplicated per thread key: its saved
   * Claude Code transcript when it has a conversation id, otherwise (or when
   * that transcript is not found) the bounded replay cache.
   */
  #loadHistory(record: ThreadRecord): Promise<void> {
    const running = this.#loads.get(record.key);
    if (running) return running;
    const load = this.#fetchHistory(record).finally(() => {
      if (this.#loads.get(record.key) === load) this.#loads.delete(record.key);
    });
    this.#loads.set(record.key, load);
    return load;
  }

  async #fetchHistory(record: ThreadRecord): Promise<void> {
    if (record.sessionId) return;
    const key = record.key;
    let status: { status: MaviHistoryStatus; reason: string | null } = { status: "absent", reason: null };
    if (record.conversationId) {
      const request: MaviHistoryRequest =
        record.target.kind === "local"
          ? { conversationId: record.conversationId, repoPath: record.target.root }
          : { conversationId: record.conversationId, host: record.target.host, dir: record.target.dir };
      try {
        const history = await maviClient.history(request);
        // Forgotten or resumed while the read-only history request was in flight.
        const current = this.record(key);
        if (!current || current.sessionId) return;
        if (history.status === "found") {
          this.timelines[key] = emptyThread();
          const live = this.timelines[key]!;
          for (const line of history.lines) applyLine(live, line);
          live.conversationId = current.conversationId;
          this.historyStatus[key] = { status: history.status, reason: history.reason };
          return;
        }
        status = { status: history.status, reason: history.reason };
      } catch (error) {
        const current = this.record(key);
        if (!current || current.sessionId) return;
        status = { status: "unavailable", reason: error instanceof Error ? error.message : String(error) };
      }
    }
    // No saved transcript to show: hydrate from the bounded replay cache instead.
    this.timelines[key] = emptyThread();
    this.historyStatus[key] = status;
    const live = this.timelines[key]!;
    try {
      const cached = await maviClient.cachedEvents(key);
      const current = this.record(key);
      // Ignore stale cache hydration if the thread was forgotten or resumed while loading.
      if (!current || current.sessionId || this.timelines[key] !== live) return;
      for (const entry of cached) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
    } catch {
      /* cache missing or unreadable: keep empty timeline */
    }
  }

  async #replay(record: ThreadRecord): Promise<void> {
    if (!record.sessionId) return;
    this.#loading.add(record.key);
    const hadTimeline = Boolean(this.timelines[record.key]);
    const timeline = this.timelines[record.key] ?? emptyThread();
    try {
      const replay = await maviClient.events(record.sessionId, timeline.lastSeq);
      // Forgotten while the replay was on its way: nothing to fill.
      if (!this.record(record.key)) return;
      this.timelines[record.key] = timeline;
      const live = this.timelines[record.key]!;
      for (const entry of replay.entries) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
      this.#onSummary(replay.summary);
      if (this.errors[record.key]?.scope === "replay") delete this.errors[record.key];
    } catch (error) {
      if (!this.record(record.key)) return;
      // Leave `timelines[key]` unset when initial replay fails so `#ensureLoaded`
      // and `retryReplay` can try again instead of trapping an empty timeline.
      if (hadTimeline) this.timelines[record.key] = timeline;
      this.errors[record.key] = formatMaviError(
        "replay",
        { verb: "load", object: "this thread" },
        error,
        { retryable: true },
      );
    } finally {
      this.#loading.delete(record.key);
      const buffered = this.#buffer.get(record.key) ?? [];
      this.#buffer.delete(record.key);
      const live = this.timelines[record.key];
      if (live) for (const entry of buffered) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
      if (!this.paneShowing(record.key)) this.#evictTimelines();
    }
  }

  /** Retries replaying a thread's session history after a replay failure. */
  async retryReplay(key: string): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    if (this.errors[key]?.scope === "replay") delete this.errors[key];
    if (!record.sessionId) return;
    await this.#load(record);
  }

  /** Clears the current error notice for a thread. */
  clearError(key: string): void {
    delete this.errors[key];
  }

  async create(options: NewThreadOptions): Promise<string> {
    // Bound before the first await: focus may move to another pane while the agent starts.
    const paneId = options.paneId ?? this.focusedPaneId;
    const harnessMeta = resolveThreadHarnessMeta({
      harnessId: options.harnessId,
      backend: options.backend,
      launcherId: options.launcherId,
    });
    const backend: MaviBackend = harnessMeta.backend;
    const launcherId = backend === "acp" ? (harnessMeta.launcherId ?? undefined) : undefined;
    const request: StartRequest =
      options.target.kind === "local"
        ? { repoPath: options.target.repoPath, mode: options.mode }
        : { host: options.target.host, dir: options.target.dir, mode: options.mode };
    if (backend !== "claude") request.backend = backend;
    if (launcherId) request.launcherId = launcherId;
    if (options.acknowledged) request.acknowledged = true;
    if (options.model) request.model = options.model;
    if (options.effort) request.effort = options.effort;
    if (options.harnessId || harnessMeta.backend !== "claude") {
      request.harnessId = harnessMeta.harnessId;
      request.backend = harnessMeta.backend;
      if (harnessMeta.launcherId) request.launcherId = harnessMeta.launcherId;
    }
    if (options.effort) request.effort = options.effort;
    // The key exists before the agent does: the host names the agent's tabs by it.
    const threadKey = newKey();
    request.threadKey = threadKey;
    const summary = await maviClient.start(request);
    const target: MaviTarget = summary.target;
    const now = Date.now();
    const resolvedBackend: MaviBackend = summary.backend ?? backend;
    const resolvedLauncherId = summary.launcher_id ?? launcherId ?? null;
    const resolvedLauncherLabel =
      resolvedBackend === "acp"
        ? (options.launcherLabel ?? this.capabilitiesFor("acp", resolvedLauncherId)?.label ?? resolvedLauncherId)
        : null;
    const worktree = options.worktree;
    const branch = worktree?.branch ?? options.branch ?? null;
    const record: ThreadRecord = {
      key: threadKey,
      sessionId: summary.id,
      title: titleFrom(options.firstMessage || fallbackTitleForAttachments(options.attachments)),
      target,
      backend: resolvedBackend,
      ...(resolvedLauncherId ? { launcherId: resolvedLauncherId } : {}),
      ...(resolvedLauncherLabel ? { launcherLabel: resolvedLauncherLabel } : {}),
      mode: options.mode,
      model: options.model ?? null,
      harnessId: harnessMeta.harnessId,
      ...(options.effort ? { effort: options.effort } : {}),
      conversationId: null,
      createdAt: now,
      lastActivityAt: now,
      seenAt: now,
      movedToTerminalAt: null,
      ...(worktree?.parentRepo ? { parentRepo: worktree.parentRepo } : {}),
      ...(worktree?.worktreePath ? { worktreePath: worktree.worktreePath } : {}),
      ...(branch ? { branch } : {}),
      ...(worktree?.ownedByMavi && target.kind === "local" ? { ownedByMavi: true } : {}),
    };
    this.records = [record, ...this.records];
    this.summaries[summary.id] = summary;
    this.timelines[record.key] = emptyThread();
    this.#touchTimeline(record.key);
    this.#persist();
    this.#place(record.key, paneId);
    this.#evictTimelines();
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
      this.errors[record.key] = formatMaviError(
        "send",
        { verb: "send", object: "the message" },
        error,
        { retryable: false },
      );
    }
    return record.key;
  }

  /** Starts a new agent for a record whose agent is not running, resuming its conversation. */
  async resume(key: string, acknowledged = false): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const harnessMeta = resolveThreadHarnessMeta(record);
    const backend: MaviBackend = harnessMeta.backend;
    const base: StartRequest =
      record.target.kind === "local"
        ? { repoPath: record.target.root, mode: record.mode as MaviModeId }
        : { host: record.target.host, dir: record.target.dir, mode: record.mode as MaviModeId };
    if (backend !== "claude") base.backend = backend;
    if (backend === "acp" && record.launcherId) base.launcherId = record.launcherId;
    if (record.conversationId) base.resume = record.conversationId;
    if (record.model) base.model = record.model;
    if (record.effort) base.effort = record.effort;
    if (acknowledged) base.acknowledged = true;
    if (harnessMeta.backend !== "claude" || record.harnessId) {
      base.harnessId = harnessMeta.harnessId;
      base.backend = harnessMeta.backend;
      if (harnessMeta.launcherId) base.launcherId = harnessMeta.launcherId;
    }
    base.threadKey = key;
    delete this.errors[key];
    const previousSessionId = record.sessionId;
    delete this.historyStatus[key];
    const summary = await maviClient.start(base);
    if (previousSessionId && previousSessionId !== summary.id) {
      if (!record.conversationId) this.#flushPendingForSession(previousSessionId);
      else this.#pendingEntries.delete(previousSessionId);
      delete this.summaries[previousSessionId];
    }
    record.sessionId = summary.id;
    this.summaries[summary.id] = summary;
    this.#touchTimeline(key);
    // Drop any in-flight read-only history load so `#load` replays the new live session.
    this.#loads.delete(key);
    if (record.conversationId) {
      // The host seeds the conversation's earlier turns from Claude Code's
      // transcript into the new session, so the timeline is rebuilt from that
      // replay instead of keeping this run's partial copy beside it.
      this.timelines[key] = emptyThread();
      this.#touchTimeline(key);
      await this.#load(record);
    } else {
      if (!this.timelines[key]) this.timelines[key] = emptyThread();
      this.#touchTimeline(key);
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
      const previousSessionId = record.sessionId;
      if (previousSessionId && previousSessionId !== summary.id) {
        delete this.summaries[previousSessionId];
        this.#pendingEntries.delete(previousSessionId);
      }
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
        backend: "claude",
        mode: options.mode,
        model: null,
        harnessId: "claude",
        conversationId: options.conversationId.toLowerCase(),
        createdAt: now,
        lastActivityAt: now,
        seenAt: now,
        movedToTerminalAt: null,
      };
      this.records = [record, ...this.records];
    }
    this.summaries[summary.id] = summary;
    this.timelines[key] = emptyThread();
    this.#touchTimeline(key);
    this.#place(key, paneId);
    this.#evictTimelines();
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
    if (
      summary &&
      (summary.phase === "working" ||
        summary.phase === "approval" ||
        summary.phase === "rate_limited" ||
        summary.phase === "reconnecting" ||
        summary.reconnecting)
    ) {
      this.queues[key] = [...(this.queues[key] ?? []), text];
      this.queuedAttachments[key] = [...(this.queuedAttachments[key] ?? []), items];
      this.#saveUnsent();
      return;
    }
    const shared = this.sharedContext[key] ?? [];
    const outgoing = composeWithSharedContext(text, shared);
    const inputs = toAttachmentInputs(items);
    const trackUpload = record.target.kind === "ssh" && inputs.length > 0;
    if (trackUpload) this.uploading[key] = { count: inputs.length };
    try {
      if (inputs.length > 0) await maviClient.send(record.sessionId, outgoing, inputs);
      else await maviClient.send(record.sessionId, outgoing);
    } finally {
      if (trackUpload) delete this.uploading[key];
    }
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
      // A thread never opened this run has no timeline: replay it first.
      await this.#ensureLoaded(from);
      this.#flushPendingForSession(from.sessionId);
      text = buildClientTranscript(this.timelines[fromKey]);
      this.#evictTimelines();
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

  /** Edits a queued prompt in place without disturbing its attachments or order. */
  updateQueued(key: string, index: number, text: string): void {
    const queue = this.queues[key];
    if (!queue || index < 0 || index >= queue.length) return;
    const trimmed = text.trim();
    const atts = this.queuedAttachments[key]?.[index] ?? [];
    if (!trimmed && atts.length === 0) {
      this.unqueue(key, index);
      return;
    }
    this.queues[key] = queue.map((item, i) => (i === index ? text : item));
    this.#saveUnsent();
  }

  /** Reorders a queued prompt and its lockstep attachments from `fromIndex` to `toIndex`. */
  moveQueued(key: string, fromIndex: number, toIndex: number): void {
    const queue = this.queues[key];
    if (!queue || fromIndex === toIndex) return;
    if (fromIndex < 0 || fromIndex >= queue.length || toIndex < 0 || toIndex >= queue.length) return;
    const nextQueue = [...queue];
    const [movedText] = nextQueue.splice(fromIndex, 1);
    nextQueue.splice(toIndex, 0, movedText!);
    this.queues[key] = nextQueue;

    const queuedAtts = this.queuedAttachments[key];
    if (queuedAtts && queuedAtts.length > 0) {
      const normalized = queue.map((_, i) => queuedAtts[i] ?? []);
      const [movedAtts] = normalized.splice(fromIndex, 1);
      normalized.splice(toIndex, 0, movedAtts!);
      this.queuedAttachments[key] = normalized;
    }
    this.#saveUnsent();
  }

  /**
   * Atomically interrupts the running turn via `cmd_mavi_steer` and dispatches
   * the selected queued item immediately once the host transitions out of
   * `working`/`approval`. Restores the item to the queue on failure.
   */
  async steerQueued(key: string, index: number): Promise<void> {
    if (this.#steering.has(key)) {
      throw new Error("A priority steer is already in progress on this thread.");
    }
    const record = this.record(key);
    if (!record?.sessionId) throw new Error("Resume this thread before steering.");
    const queue = this.queues[key];
    if (!queue || index < 0 || index >= queue.length) return;
    const text = queue[index]!;
    const atts = this.queuedAttachments[key]?.[index] ?? [];
    this.queues[key] = queue.filter((_, i) => i !== index);
    if (this.queuedAttachments[key]) {
      this.queuedAttachments[key] = this.queuedAttachments[key]!.filter((_, i) => i !== index);
    }
    this.#saveUnsent();
    this.#steering.add(key);
    try {
      const shared = this.sharedContext[key] ?? [];
      const outgoing = composeWithSharedContext(text, shared);
      const inputs = toAttachmentInputs(atts);
      if (inputs.length > 0) await maviClient.steer(record.sessionId, outgoing, inputs);
      else await maviClient.steer(record.sessionId, outgoing);
      this.#dropDelivered(key, shared);
      delete this.errors[key];
      this.#saveUnsent();
    } catch (error) {
      const currentQueue = [...(this.queues[key] ?? [])];
      const restoreAt = Math.min(index, currentQueue.length);
      currentQueue.splice(restoreAt, 0, text);
      this.queues[key] = currentQueue;

      const currentAtts = (this.queuedAttachments[key] ?? []).slice();
      while (currentAtts.length < currentQueue.length - 1) currentAtts.push([]);
      currentAtts.splice(restoreAt, 0, atts);
      this.queuedAttachments[key] = currentAtts;

      this.#saveUnsent();
      this.errors[key] = formatMaviError(
        "send",
        { verb: "send", object: "the steering message" },
        error,
        { retryable: false },
      );
      throw error;
    } finally {
      this.#steering.delete(key);
    }
  }

  async #flushQueue(key: string): Promise<void> {
    if (this.#flushing.has(key) || this.#steering.has(key)) return;
    const queue = this.queues[key];
    const record = this.record(key);
    if (!queue?.length || !record?.sessionId) return;
    const summary = this.summaryOf(record);
    if (summary?.phase === "rate_limited") return;
    if (summary?.reconnecting) return;
    // Only between turns: a reconnecting or busy agent keeps the queue intact.
    if (summary && summary.phase !== "idle" && summary.phase !== "ready") return;
    const queuedAtts = this.queuedAttachments[key] ?? [];
    this.#flushing.add(key);
    let trackUpload = false;
    try {
      // All queued messages go as one turn, in the order they were written.
      const text = queue.filter((q) => q.trim().length > 0).join("\n\n");
      const mergedAtts = mergeAttachments([], queuedAtts.flat()).items;
      this.queues[key] = [];
      this.queuedAttachments[key] = [];
      const shared = this.sharedContext[key] ?? [];
      const outgoing = composeWithSharedContext(text, shared);
      const inputs = toAttachmentInputs(mergedAtts);
      trackUpload = record.target.kind === "ssh" && inputs.length > 0;
      if (trackUpload) this.uploading[key] = { count: inputs.length };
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
      this.errors[key] = formatMaviError(
        "send",
        { verb: "send", object: "queued messages" },
        error,
        { retryable: false },
      );
    } finally {
      if (trackUpload) delete this.uploading[key];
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
      const current = this.record(key);
      if (current && current.sessionId === updated.id) {
        const existing = this.summaries[updated.id];
        if (!existing || (existing.phase !== "ended" && updated.last_activity_ms >= existing.last_activity_ms)) {
          this.summaries[updated.id] = updated;
        }
        if (this.summaries[updated.id]?.phase !== "ended") {
          current.mode = updated.mode;
          this.#persist();
        }
      }
      return;
    }
    record.mode = mode;
    this.#persist();
  }

  /**
   * Switches a Claude thread's model and/or reasoning effort in place by
   * stopping the idle agent and relaunching it with `--resume`. Refuses before
   * `conversation_id` is observed or while a turn or background task is active
   * so in-flight work is never silently killed.
   */
  async reconfigure(
    key: string,
    options: { model?: string | null; effort?: EffortLevel | null; acknowledged?: boolean },
  ): Promise<void> {
    const record = this.record(key);
    if (!record) throw new Error("That thread is no longer available.");
    if (this.reconfiguring[key]) throw new Error("Already reconnecting this thread with new settings.");
    const summary = this.summaryOf(record);
    const harnessMeta = resolveThreadHarnessMeta(record);
    if (harnessMeta.backend !== "claude" || (summary && summary.backend !== "claude")) {
      throw new Error("Switching model or effort in place is supported only for Claude Code threads.");
    }
    if (summary && (summary.phase === "working" || summary.phase === "approval")) {
      throw new Error("Wait for the current turn to finish or stop it before changing model or effort.");
    }
    if (summary && summary.background_tasks > 0) {
      throw new Error("Wait for running background tasks to finish before changing model or effort.");
    }
    const conversationId = record.conversationId ?? summary?.conversation_id ?? null;
    if (!conversationId) {
      throw new Error("Wait for the conversation to initialize before changing model or effort.");
    }
    const nextModel = options.model !== undefined ? (options.model?.trim() || null) : (record.model ?? null);
    const nextEffort: EffortLevel | null =
      options.effort !== undefined
        ? (options.effort && isEffortLevel(options.effort) ? options.effort : null)
        : (record.effort ?? null);
    if (nextModel === (record.model ?? null) && nextEffort === (record.effort ?? null)) {
      return;
    }

    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    const liveInBypass = live && record.mode === "bypass";
    this.reconfiguring[key] = true;
    delete this.errors[key];
    try {
      if (live && record.sessionId) {
        await maviClient.stop(record.sessionId);
        const ended = await this.waitForEnd(key, 6000);
        if (!ended) {
          throw new Error("The previous agent session did not stop in time. Try again in a moment.");
        }
      }
      const current = this.record(key);
      if (!current) return;
      const request: StartRequest =
        current.target.kind === "local"
          ? { repoPath: current.target.root, mode: current.mode as MaviModeId }
          : { host: current.target.host, dir: current.target.dir, mode: current.mode as MaviModeId };
      request.resume = conversationId;
      if (nextModel) request.model = nextModel;
      if (nextEffort) request.effort = nextEffort;
      if (current.harnessId) request.harnessId = harnessMeta.harnessId;
      if (current.mode === "bypass" && (options.acknowledged ?? liveInBypass)) {
        request.acknowledged = true;
      }
      request.threadKey = key;

      const nextSummary = await maviClient.start(request);
      const after = this.record(key);
      if (!after) return;
      after.sessionId = nextSummary.id;
      after.conversationId = conversationId;
      after.model = nextModel;
      after.effort = nextEffort;
      this.summaries[nextSummary.id] = nextSummary;
      this.timelines[key] = emptyThread();
      await this.#load(after);
      this.#persist();
    } finally {
      delete this.reconfiguring[key];
    }
  }

  async setModel(key: string, model: string | null): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const normalized = model?.trim() ? model.trim() : null;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if (record.model === normalized && (!live || summary?.model === normalized)) return;
    if (live && record.sessionId) {
      const updated = await maviClient.setModel(record.sessionId, normalized);
      const existing = this.summaries[updated.id];
      if (!existing || (existing.phase !== "ended" && updated.last_activity_ms >= existing.last_activity_ms)) {
        this.summaries[updated.id] = updated;
      }
      const current = this.record(key);
      if (current && current.sessionId === updated.id && this.summaries[updated.id]?.phase !== "ended") {
        current.model = updated.model;
        this.#persist();
      }
      return;
    }
    record.model = normalized;
    this.#persist();
  }

  async setEffort(key: string, effort: EffortLevel): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if ((record.effort ?? null) === effort && (!live || (summary?.effort ?? null) === effort)) return;
    if (live && record.sessionId && summary?.per_turn_effort_active === false) {
      // This agent build cannot switch effort per turn; fall back to an
      // in-place `--resume` restart with the new effort.
      await this.reconfigure(key, { effort });
      return;
    }
    if (live && record.sessionId) {
      const updated = await maviClient.setEffort(record.sessionId, effort);
      const existing = this.summaries[updated.id];
      if (!existing || (existing.phase !== "ended" && updated.last_activity_ms >= existing.last_activity_ms)) {
        this.summaries[updated.id] = updated;
      }
      const current = this.record(key);
      if (current && current.sessionId === updated.id && this.summaries[updated.id]?.phase !== "ended") {
        current.effort = isEffortLevel(updated.effort) ? updated.effort : effort;
        this.#persist();
      }
      return;
    }
    record.effort = effort;
    this.#persist();
  }

  async interrupt(key: string): Promise<void> {
    const record = this.record(key);
    if (record?.sessionId) await maviClient.interrupt(record.sessionId);
  }

  async resumeRateLimit(key: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    this.#suppressFlushOnce.delete(key);
    const updated = await maviClient.resumeRateLimit(record.sessionId);
    this.#onSummary(updated);
  }

  async cancelRateLimit(key: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    // Cancelling auto-resume transitions the session to idle; do not auto-flush
    // messages that were queued while paused.
    this.#suppressFlushOnce.add(key);
    try {
      const updated = await maviClient.cancelRateLimit(record.sessionId);
      this.#onSummary(updated);
    } catch (error) {
      this.#suppressFlushOnce.delete(key);
      throw error;
    }
  }

  async setAutoResume(key: string, enabled: boolean): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    const updated = await maviClient.setAutoResume(record.sessionId, enabled);
    this.#onSummary(updated);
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
      await this.#ensureLoaded(record);
      this.#flushPendingForSession(record.sessionId);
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
        this.summaryErrors[key] = describeError(error, "mavi");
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

  #dropRecord(key: string, record: ThreadRecord | undefined): void {
    // Forgetting a thread drops its bounded disk replay cache too.
    if (record) void maviClient.forgetCache(key).catch(() => {});
    this.records = this.records.filter((r) => r.key !== key);
    delete this.timelines[key];
    delete this.queues[key];
    delete this.queuedAttachments[key];
    delete this.drafts[key];
    delete this.draftAttachments[key];
    delete this.sharedContext[key];
    this.#saveUnsent();
    delete this.errors[key];
    delete this.historyStatus[key];
    delete this.reconfiguring[key];
    delete this.uploading[key];
    delete this.summarizing[key];
    delete this.summaryErrors[key];
    this.#buffer.delete(key);
    this.#timelineOrder.delete(key);
    this.#suppressFlushOnce.delete(key);
    if (this.diffOrigin?.threadKey === key) this.diffOrigin = null;
    if (record?.sessionId) {
      this.#pendingEntries.delete(record.sessionId);
      delete this.summaries[record.sessionId];
    }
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

  forget(key: string, options: ForgetThreadOptions = {}): Promise<ForgetThreadResult> {
    const record = this.record(key);
    const owned = options.removeWorktree ? ownedMaviWorktreeOf(record) : null;
    if (!owned) {
      if (record?.sessionId && this.summaries[record.sessionId]?.phase !== "ended") void maviClient.stop(record.sessionId);
      // Forgetting a thread ends its terminal tabs too; a stop or interrupt does not.
      if (record) {
        childTabs.forget(key);
        void closeThreadChildren(key).catch(() => {});
      }
      this.#dropRecord(key, record);
      return Promise.resolve({
        ok: true,
        forgotten: true,
        worktreeRemoved: false,
        branchDeleted: false,
        notices: [],
      });
    }
    return this.#forgetWithWorktree(key, record!, owned, options);
  }

  async #forgetWithWorktree(
    key: string,
    record: ThreadRecord,
    owned: { readonly parentRepo: string; readonly worktreePath: string; readonly branch: string | null },
    options: ForgetThreadOptions,
  ): Promise<ForgetThreadResult> {
    if (record.sessionId && this.summaries[record.sessionId]?.phase !== "ended") {
      try {
        await maviClient.stop(record.sessionId);
      } catch (error) {
        return {
          ok: false,
          forgotten: false,
          worktreeRemoved: false,
          branchDeleted: false,
          error: `Couldn't stop the thread's agent: ${error instanceof Error ? error.message : String(error)}`,
          notices: [],
        };
      }
      const exited = await this.waitForEnd(key, 5000);
      if (!exited) {
        return {
          ok: false,
          forgotten: false,
          worktreeRemoved: false,
          branchDeleted: false,
          error: "The thread's agent did not exit in time; the worktree and thread were kept.",
          notices: [],
        };
      }
    }

    childTabs.forget(key);
    await closeThreadChildren(key).catch(() => {});

    const target = await repoStore.targetForPath(owned.parentRepo);
    if (!target) {
      return {
        ok: false,
        forgotten: false,
        worktreeRemoved: false,
        branchDeleted: false,
        error: `Couldn't open parent repository ${owned.parentRepo}; the worktree and thread were kept.`,
        notices: [],
      };
    }

    let trusted: string | null;
    try {
      trusted = await repoStore.trustRepo(owned.worktreePath);
    } catch (error) {
      return {
        ok: false,
        forgotten: false,
        worktreeRemoved: false,
        branchDeleted: false,
        error: error instanceof Error ? error.message : String(error),
        notices: [],
      };
    }
    if (!trusted) {
      return {
        ok: false,
        forgotten: false,
        worktreeRemoved: false,
        branchDeleted: false,
        error: "Worktree removal was cancelled because the checkout is not trusted; the thread was kept.",
        notices: [],
      };
    }

    const force = options.forceWorktree === true;
    const removed = await repoStore.removeWorktree(owned.worktreePath, force, target, true);
    if (!removed.ok) {
      const error = removed.error ?? "Couldn't remove the worktree.";
      return {
        ok: false,
        forgotten: false,
        worktreeRemoved: false,
        branchDeleted: false,
        dirtyBlocked: !force && isDirtyWorktreeError(error),
        error,
        notices: [],
      };
    }

    const notices = [...worktreeSetupNotices(removed.output ?? {}, "remove")];
    const stranded = get(repoStore).openTabs.find((tab) => tab.path === owned.worktreePath);
    if (stranded) await repoStore.closeTab(stranded.id);

    let branchDeleted = false;
    if (options.deleteBranch && owned.branch?.startsWith("mavi/")) {
      const deleted = await repoStore.deleteBranch(owned.branch, false, target, true);
      if (deleted.ok) {
        branchDeleted = true;
      } else {
        notices.push(`Branch ${owned.branch} was kept: ${deleted.error ?? "it may have unmerged commits."}`);
      }
    }

    this.#dropRecord(key, record);
    return {
      ok: true,
      forgotten: true,
      worktreeRemoved: true,
      branchDeleted,
      notices,
    };
  }

  /** Records that the conversation now lives in a terminal tab, or no longer does. */
  markMoved(key: string, moved: boolean): void {
    const record = this.record(key);
    if (!record) return;
    if (!!record.movedToTerminalAt === moved) return;
    record.movedToTerminalAt = moved ? Date.now() : null;
    if (moved) void maviClient.forgetCache(key).catch(() => {});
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

  requestCompose(message: string, options: MaviComposeOptions = {}): void {
    const repoPath = options.repoPath?.trim();
    const baseBranch = options.baseBranch?.trim();
    const branchName = options.branchName?.trim();
    this.composeRequest = {
      id: (this.composeRequest?.id ?? 0) + 1,
      message,
      newWorktree: options.newWorktree === true,
      ...(repoPath ? { repoPath } : {}),
      ...(baseBranch ? { baseBranch } : {}),
      ...(branchName ? { branchName } : {}),
      ...(options.attachments?.length ? { attachments: [...options.attachments] } : {}),
    };
  }

  /** Records the originating Mavi thread when opening a file in the Diff tab. */
  setDiffOrigin(threadKey: string, repoPath: string): void {
    const trimmedKey = threadKey.trim();
    const trimmedRepo = repoPath.trim();
    if (!trimmedKey || !trimmedRepo) return;
    this.diffOrigin = { threadKey: trimmedKey, repoPath: trimmedRepo };
  }

  clearDiffOrigin(): void {
    this.diffOrigin = null;
  }

  /**
   * Returns an active (non-ended) local Mavi thread matching `repoPath`,
   * preferring the focused pane's thread and otherwise the most recently active one.
   */
  findActiveThreadForRepo(repoPath: string): ThreadRecord | null {
    const target = normalizeRepoPath(repoPath);
    if (!target) return null;
    const isActiveMatch = (record: ThreadRecord): boolean => {
      if (record.target.kind !== "local") return false;
      if (normalizeRepoPath(record.target.root) !== target) return false;
      const summary = this.summaryOf(record);
      return Boolean(record.sessionId && summary && summary.phase !== "ended");
    };
    const open = this.openKey ? this.record(this.openKey) : undefined;
    if (open && isActiveMatch(open)) return open;
    let best: ThreadRecord | null = null;
    for (const record of this.records) {
      if (!isActiveMatch(record)) continue;
      if (!best || record.lastActivityAt > best.lastActivityAt) best = record;
    }
    return best;
  }

  /**
   * Delivers `text` to an existing Mavi thread via `send` when its session is live,
   * or prefills its composer draft when the thread is ended or delivery fails.
   */
  async sendToMaviThread(threadKey: string, text: string): Promise<SendToMaviThreadResult> {
    const record = this.record(threadKey);
    if (!record) return { ok: false, mode: "missing" };
    const trimmed = text.trim();
    if (!trimmed) return { ok: true, mode: "draft" };
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if (live && summary) {
      const queued = summary.phase === "working" || summary.phase === "approval";
      try {
        await this.send(threadKey, trimmed);
        return { ok: true, mode: "sent", queued };
      } catch {
        // Fall through to prefilling the thread's composer so review feedback is never lost.
      }
    }
    const existing = this.drafts[threadKey]?.trim();
    this.setDraft(threadKey, existing ? `${existing}\n\n${trimmed}` : trimmed);
    return { ok: true, mode: "draft" };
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
