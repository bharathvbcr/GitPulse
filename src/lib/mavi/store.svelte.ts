// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Mavi's page-side state: thread records, host summaries, and the timelines
 * of the threads opened in this run. One instance for the app.
 *
 * Live events are applied only to timelines that are loaded (a thread opened
 * at least once this run); every thread's status comes from the host's
 * summary (`mavi-status`), so the rail never has to replay a thread it is not
 * showing.
 */
import { applyLine, carryScratch, continueInNewSession, emptyThread } from "./reduce";
import { fallbackTitleForAttachments, mergeAttachments, toAttachmentInputs } from "./attachments";
import { changedPaths } from "./files";
import {
  MAX_SHARED_BYTES,
  MAX_SHARED_CONTEXTS,
  clipSharedText,
  composeWithSharedContext,
  sharedContextBytes,
  type SharedContext,
  type SharedContextKind,
} from "./sharedContext";
import type { ManviReviewTarget } from "../github/manviReview";
import { isEffortLevel, type EffortLevel } from "../terminal/agentDefaults";
import { childTabs, closeThreadChildren } from "./childTabs.svelte";
import { maviClient, onMaviEvents, onMaviStatus, type MaviModeId, type StartRequest } from "./client";
import {
  backendOf,
  readThreadRecords,
  STATUS_PRIORITY,
  threadStatus,
  titleFrom,
  writeThreadRecords,
  type ThreadRecord,
  type ThreadStatus,
} from "./threads";
import { confirmManviStart } from "./manviThread";
import { maviSummary } from "./summaryFacade.svelte";
import { buildClientTranscript } from "./transcript";
import { attachmentsNote, canResumeConversation, canSteerMidTurn, noSteerNote, providerLabel, steerAttachmentsNote, takesAttachments } from "./providers";
import { acpLaunchers } from "./launchers.svelte";
import {
  childStatus,
  delegationClient,
  isUnfinished,
  onMaviDelegation,
  sortDelegations,
  type DelegateAgent,
  type DelegateRequest,
  type Delegation,
} from "./delegation";
import { isSavedAs } from "./rail";
import type {
  MaviApprovalDecision,
  MaviAttachmentDraft,
  MaviBackend,
  MaviDiscoveredSession,
  MaviEntry,
  MaviHistoryRequest,
  MaviHistoryStatus,
  MaviMcpActionResult,
  MaviSummary,
  MaviSummaryEngine,
  MaviTarget,
  SummarizeRequest,
  ThreadState,
  ThreadWorkSummary,
} from "./types";

export { buildClientTranscript } from "./transcript";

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

/** The longest live lines wait for a frame: a hidden window draws none. */
const FRAME_FALLBACK_MS = 100;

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

/** Starting an agent in a new thread, without sending it anything yet. */
export interface StartThreadOptions {
  target:
    | { kind: "local"; repoPath: string }
    | { kind: "ssh"; host: string; dir: string; runnerId?: string | null; signinAccount?: string | null };
  /** The agent runtime; Claude Code when absent. */
  backend?: MaviBackend;
  /** The custom launcher an `acp` thread runs. */
  launcherId?: string | null;
  mode: MaviModeId;
  acknowledged?: boolean;
  model?: string;
  /** Claude Code threads only. */
  effort?: EffortLevel;
  title: string;
  /** The thread this one continues, when another agent takes over. */
  handedOffFrom?: string;
  /** The model a `manvi` thread runs on, as the person agreed to it. */
  manviTarget?: ManviReviewTarget;
  /** Puts what the thread starts with beside its composer, before it is shown. */
  beforeShown?: (key: string) => void;
  /** The pane the thread opens in; the focused one when absent. */
  paneId?: string;
}

export interface NewThreadOptions extends Omit<StartThreadOptions, "title" | "handedOffFrom" | "beforeShown"> {
  firstMessage: string;
  attachments?: readonly MaviAttachmentDraft[];
  /** Called once the host has taken `firstMessage`; not when the send fails and it waits in the composer. */
  onFirstMessageSent?: () => void;
}

export interface ComposeOptions {
  newWorktree?: boolean;
  /** Called with the message if the new-thread form this opens sends it. */
  onSent?: (message: string) => void;
}

export interface MaviComposeRequest {
  id: number;
  message: string;
  newWorktree: boolean;
  onSent?: (message: string) => void;
}

class MaviStore {
  records = $state<ThreadRecord[]>([]);
  summaries = $state<Record<string, MaviSummary>>({});
  timelines = $state<Record<string, ThreadState>>({});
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
  /** The thread whose change was last opened in Diff, and the checkout it was opened in. */
  diffOrigin = $state<{ key: string; root: string } | null>(null);
  /** Counts requests apart from the current one, which goes once it is taken. */
  #composeId = 0;
  errors = $state<Record<string, string>>({});
  /** Words the pane showing `key` opens its find field on, once. */
  pendingFind = $state<{ key: string; query: string } | null>(null);
  /**
   * Why a thread's session could not be replayed. Its timeline then holds only
   * the lines that arrived live, so it does not count as loaded: opening the
   * thread, or `reload`, replays the session again.
   */
  replayErrors = $state<Record<string, string>>({});
  /** How reading each stopped thread's saved transcript went; absent for a thread whose timeline came from a session. */
  historyStatus = $state<Record<string, { status: MaviHistoryStatus; reason: string | null }>>({});
  summarizing = $state<Record<string, boolean>>({});
  summaryErrors = $state<Record<string, string>>({});
  /** Threads delegated by any thread here, by the host's id. Empty after an app restart: the host keeps none. */
  delegations = $state<Record<string, Delegation>>({});
  /** The agents work can be delegated to, as the host last listed them. */
  delegateAgents = $state<DelegateAgent[]>([]);
  /** Whether the host's list has been read. Until then "no delegations" is not known. */
  delegationsState = $state<"loading" | "ready" | "failed">("loading");
  delegationsError = $state<string | null>(null);
  /** Whether the person turned on the index of saved conversations. The host refuses without it too. */
  conversationIndex = $state(false);
  /** What agents saved for the checkout `savedFor`, once the person asked for the list. */
  savedSessions = $state<readonly MaviDiscoveredSession[]>([]);
  savedFor = $state<string | null>(null);
  savedState = $state<"reading" | "ready" | "partial" | "failed">("ready");
  savedError = $state<string | null>(null);
  #savedSerial = 0;
  /** Counts `mavi-delegation` events, so an answer older than the newest event never overwrites it. */
  #delegationSerial = 0;
  #delegationSeen = new Map<string, number>();
  /** Threads removed from the list this run: their delegations do not bring them back. */
  #forgotten = new Set<string>();
  #delegationsListening = false;
  #started = false;
  #buffer = new Map<string, MaviEntry[]>();
  /** Live lines waiting for the next frame, by session id. */
  #unapplied = new Map<string, MaviEntry[]>();
  #cancelFrame: (() => void) | null = null;
  #loading = new Set<string>();
  #flushing = new Set<string>();
  #reconnecting = new Set<string>();
  /** Text placed in a thread's composer from elsewhere, until a message carries it. */
  #placed = new Map<string, { text: string; onSent?: (message: string) => void }[]>();
  #loads = new Map<string, Promise<void>>();
  #init: Promise<void> | null = null;

  /**
   * Starts listening and reads host session metadata without replaying pane
   * timelines. Idempotent; a failed start can be tried again, and every caller
   * sees its error.
   *
   * Used by `MaviBridge` and background surfaces so cold launch issues zero
   * `cmd_mavi_events` IPCs while Mavi is closed. If `viewing` is already true
   * when metadata finishes loading, restored panes are hydrated immediately.
   */
  initMetadata(): Promise<void> {
    this.#init ??= this.#startMetadata().catch((error) => {
      this.#init = null;
      throw error;
    });
    return this.#init;
  }

  /**
   * Replays timelines for all currently restored panes on demand. Called when
   * `MaviView` becomes visible (`setViewing(true)`) so cold start never pays
   * for event log replay while Mavi is closed.
   */
  hydrateVisiblePanes(): Promise<void> {
    const loads: Promise<void>[] = [];
    for (const pane of this.panes) {
      const record = pane.key ? this.record(pane.key) : undefined;
      if (record) loads.push(this.#ensureLoaded(record));
    }
    return Promise.all(loads).then(() => undefined);
  }

  /**
   * Starts metadata and replays restored panes. Kept for callers/tests that
   * expect both steps together; passive boot callers should use `initMetadata()`.
   */
  async init(): Promise<void> {
    await this.initMetadata();
    void this.hydrateVisiblePanes();
  }

  async #startMetadata(): Promise<void> {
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
    // After the sessions, so a child's session is known when its record is linked.
    await this.refreshDelegations();
    this.#persist();
    // If Mavi is already on screen when metadata finishes, replay visible panes now.
    if (this.viewing) {
      void this.hydrateVisiblePanes();
    }
  }

  setConversationIndex(on: boolean): void {
    this.conversationIndex = on;
    if (!on) this.closeSaved();
  }

  /** Reads what agents saved for `repoPath` into the index and lists it. Only for a click: it reads conversations. */
  async listSaved(repoPath: string): Promise<void> {
    if (!this.conversationIndex) return;
    const serial = ++this.#savedSerial;
    this.savedFor = repoPath;
    this.savedSessions = [];
    this.savedState = "reading";
    this.savedError = null;
    try {
      const found = await maviClient.discoverSessions({ repoPath, refresh: true });
      if (serial !== this.#savedSerial) return;
      this.savedSessions = found.sessions;
      this.savedState = found.partial ? "partial" : "ready";
    } catch (error) {
      if (serial !== this.#savedSerial) return;
      this.savedState = "failed";
      this.savedError = error instanceof Error ? error.message : String(error);
    }
  }

  closeSaved(): void {
    this.#savedSerial += 1;
    this.savedFor = null;
    this.savedSessions = [];
    this.savedState = "ready";
    this.savedError = null;
  }

  /**
   * The thread of a conversation saved outside Mavi, made as a stopped one when
   * there is none. No agent starts: that is the thread's own Resume, with the
   * checks every resume has.
   */
  threadForSaved(session: MaviDiscoveredSession): string | null {
    const root = session.repoRoot;
    if (!root) return null;
    const known = this.records.find((r) => isSavedAs(r, session));
    if (known) return known.key;
    const record: ThreadRecord = {
      key: newKey(),
      sessionId: null,
      title: session.title.slice(0, 200) || "Untitled thread",
      target: { kind: "local", root },
      mode: "ask",
      model: null,
      conversationId: session.backend === "claude" ? session.resumeId.toLowerCase() : session.resumeId,
      createdAt: session.updatedAtMs,
      lastActivityAt: session.updatedAtMs,
      seenAt: Date.now(),
      movedToTerminalAt: null,
      ...(session.backend === "claude" ? {} : { backend: session.backend }),
    };
    this.records = [record, ...this.records];
    this.#persist();
    return record.key;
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

  /** What the thread shows: a terminal tab its agent started that waits on the person counts as the thread waiting. */
  status(record: ThreadRecord): ThreadStatus {
    return this.#statusWith(record, childTabs.waiting(record.key));
  }

  /** The status of the thread's own agent alone. Its terminal tabs announce themselves, so toasts read this one. */
  ownStatus(record: ThreadRecord): ThreadStatus {
    return this.#statusWith(record, 0);
  }

  #statusWith(record: ThreadRecord, waitingChildren: number): ThreadStatus {
    const open = this.isShown(record.key);
    const base = threadStatus(record, this.summaryOf(record), this.timelines[record.key] ?? null, open, waitingChildren);
    return record.delegationId ? childStatus(base, this.delegations[record.delegationId] ?? null, record.seenAt, open) : base;
  }

  /** What `key` delegated, as the host knows it: needing the person first, then running, then finished. */
  delegationsFor(key: string): Delegation[] {
    return sortDelegations(Object.values(this.delegations).filter((d) => d.parent_key === key));
  }

  /** `key`'s delegated threads that have not settled: ending `key` ends these too. */
  unfinishedDelegations(key: string): Delegation[] {
    return Object.values(this.delegations).filter((d) => d.parent_key === key && isUnfinished(d));
  }

  /**
   * Whether `key` may have delegated threads this page does not know of: the
   * host's list has not been read. Only a local thread that is not itself
   * delegated can have any.
   */
  delegationsUnknown(key: string): boolean {
    const record = this.record(key);
    return this.delegationsState !== "ready" && record?.target.kind === "local" && !record.parentKey;
  }

  /** The delegation a child thread belongs to, while the host still knows it. */
  delegationOf(record: Pick<ThreadRecord, "delegationId">): Delegation | null {
    return record.delegationId ? (this.delegations[record.delegationId] ?? null) : null;
  }

  /** Child threads of `key` the host no longer tracks (it was restarted since). */
  untrackedChildren(key: string): ThreadRecord[] {
    return this.records.filter((r) => r.parentKey === key && !this.delegationOf(r));
  }

  /** Delegations with no thread of their own yet: still queued, or failed before a worktree existed. */
  delegationsWithoutThread(): Delegation[] {
    return Object.values(this.delegations).filter((d) => !this.record(d.child_key) && !this.#forgotten.has(d.child_key));
  }

  /**
   * Reads what the host knows about delegations and which agents it can
   * delegate to. Never throws: threads work without it, and the panel says
   * what could not be read.
   */
  async refreshDelegations(): Promise<void> {
    const issued = this.#delegationSerial;
    try {
      if (!this.#delegationsListening) {
        await onMaviDelegation((delegation) => {
          this.#delegationSerial += 1;
          this.#delegationSeen.set(delegation.id, this.#delegationSerial);
          this.#onDelegation(delegation);
        });
        this.#delegationsListening = true;
      }
      const list = await delegationClient.list();
      this.delegateAgents = [...(list?.agents ?? [])];
      for (const delegation of list?.delegations ?? []) this.#acceptDelegation(delegation, issued);
      this.delegationsState = "ready";
      this.delegationsError = null;
    } catch (error) {
      this.delegationsState = "failed";
      this.delegationsError = error instanceof Error ? error.message : String(error);
    }
  }

  /** Applies a command's answer, unless an event about the same delegation came after the call went out. */
  #acceptDelegation(delegation: Delegation, issued: number): Delegation {
    if ((this.#delegationSeen.get(delegation.id) ?? 0) <= issued) this.#onDelegation(delegation);
    return this.delegations[delegation.id] ?? delegation;
  }

  #onDelegation(delegation: Delegation): void {
    // Its parent left the list: the host is ending it, and nothing here shows it.
    if (this.#forgotten.has(delegation.parent_key)) return;
    const before = this.delegations[delegation.id] ?? null;
    this.delegations[delegation.id] = delegation;
    // A finished child removed from the list and then sent another message is
    // at work again, and its requests can only be answered in a thread. One
    // removed while it ran is being stopped, and stays away.
    if (before && !isUnfinished(before) && isUnfinished(delegation)) this.#forgotten.delete(delegation.child_key);
    this.#adoptChild(delegation, before);
  }

  /**
   * Keeps a delegated thread's record: made once the host has given it a
   * worktree, in the rail but in no pane and without taking focus, since the
   * person did not ask to look at it.
   */
  #adoptChild(delegation: Delegation, before: Delegation | null): void {
    if (!delegation.worktree || this.#forgotten.has(delegation.child_key)) return;
    const record = this.record(delegation.child_key);
    if (!record) {
      this.records = [
        {
          key: delegation.child_key,
          sessionId: delegation.session_id,
          title: delegation.title || titleFrom(delegation.task),
          target: { kind: "local", root: delegation.worktree },
          mode: delegation.mode,
          model: delegation.model,
          conversationId: delegation.conversation_id,
          createdAt: delegation.created_at_ms,
          lastActivityAt: delegation.finished_at_ms ?? delegation.started_at_ms ?? delegation.created_at_ms,
          seenAt: delegation.created_at_ms,
          movedToTerminalAt: null,
          ...(delegation.backend === "claude" ? {} : { backend: delegation.backend, launcherId: delegation.launcher_id }),
          parentKey: delegation.parent_key,
          delegationId: delegation.id,
        },
        ...this.records,
      ];
      this.#persist();
      return;
    }
    let changed = false;
    if (delegation.conversation_id && record.conversationId !== delegation.conversation_id) {
      record.conversationId = delegation.conversation_id;
      changed = true;
    }
    // The host starts a new session when it sends a settled child another
    // message. A session the person started here themselves is left alone, also
    // once it has ended: only a move the host makes is followed.
    const next = delegation.session_id;
    const current = this.summaryOf(record);
    const live = !!current && current.phase !== "ended";
    if (next && next !== record.sessionId && (!record.sessionId || (before ? before.session_id !== next : !live))) {
      record.sessionId = next;
      changed = true;
      const timeline = this.timelines[record.key];
      if (timeline) {
        if (backendOf(record) === "claude" && record.conversationId) this.timelines[record.key] = emptyThread();
        else continueInNewSession(timeline);
        void this.#load(record);
      }
    }
    if (changed) this.#persist();
  }

  /** Starts a thread for `request.parent_key`'s work. Throws what the host refused with. */
  async delegate(request: DelegateRequest): Promise<Delegation> {
    const issued = this.#delegationSerial;
    return this.#acceptDelegation(await delegationClient.delegate(request), issued);
  }

  async messageDelegation(id: string, text: string, interrupt: boolean): Promise<void> {
    const issued = this.#delegationSerial;
    this.#acceptDelegation(await delegationClient.message(id, text, interrupt), issued);
  }

  async stopDelegation(id: string): Promise<void> {
    const issued = this.#delegationSerial;
    this.#acceptDelegation(await delegationClient.stop(id), issued);
  }

  /** Sends a held result to the parent's agent, on the person's word. */
  async deliverDelegation(id: string): Promise<void> {
    const issued = this.#delegationSerial;
    this.#acceptDelegation(await delegationClient.deliver(id), issued);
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

  /** Puts the person's own words after what a thread's draft already holds. */
  addToDraft(key: string, words: string): void {
    const added = words.trim();
    if (!added || !this.record(key)) return;
    const draft = this.drafts[key]?.trim();
    this.setDraft(key, draft ? `${draft}\n\n${added}` : added);
  }

  /**
   * Adds `text` to a thread's unsent draft, for the person to send. Text placed
   * before and still there word for word is replaced, so placing the same
   * review again never doubles it. `onSent` is called with the message once the
   * host takes one that still holds the text. False when the thread is gone.
   */
  placeInDraft(key: string, text: string, onSent?: (message: string) => void): boolean {
    const added = text.trim();
    if (!this.record(key) || !added) return false;
    const draft = this.drafts[key]?.trim() ?? "";
    const placed = this.#placed.get(key) ?? [];
    // After a restart a kept draft can hold the text without it being known as placed.
    const before = [...placed.map((p) => p.text).reverse(), added].find((text) => draft.includes(text));
    if (before) {
      const at = draft.indexOf(before);
      this.setDraft(key, draft.slice(0, at) + added + draft.slice(at + before.length));
    } else this.setDraft(key, draft ? `${draft}\n\n${added}` : added);
    // Text no longer in the draft may be queued, and still counts when it goes out.
    this.#placed.set(key, [...placed.filter((p) => p.text !== before && p.text !== added), { text: added, onSent }]);
    return true;
  }

  /** The host took `sent`: whoever placed text that is in it learns so, once. */
  #tellPlaced(key: string, sent: string): void {
    const placed = this.#placed.get(key);
    if (!placed) return;
    this.#placed.set(key, placed.filter((p) => !sent.includes(p.text)));
    for (const p of placed) if (sent.includes(p.text)) p.onSent?.(sent);
  }

  /**
   * The thread a diff of `root`'s uncommitted changes was opened from, while it
   * can still be sent a message here: not one whose conversation moved to a
   * terminal tab, nor one that ended with nothing to resume.
   */
  diffThread(root: string | null): ThreadRecord | null {
    const origin = this.diffOrigin;
    const norm = (p: string) => p.replace(/[\\/]+$/, "");
    if (!origin || !root || norm(origin.root) !== norm(root)) return null;
    const record = this.record(origin.key);
    if (!record || record.movedToTerminalAt !== null) return null;
    const summary = this.summaryOf(record);
    const live = summary !== null && summary.phase !== "ended";
    return live || record.conversationId ? record : null;
  }

  /** The composer's attachments for a thread changed. */
  setDraftAttachments(key: string, attachments: readonly MaviAttachmentDraft[]): void {
    if (attachments.length > 0) this.draftAttachments[key] = [...attachments];
    else delete this.draftAttachments[key];
  }

  #onSummary(summary: MaviSummary): void {
    // The host sends a status after the lines it sums up: keep that order.
    if (this.#unapplied.has(summary.id)) this.#applyWaiting();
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
      if (summary.phase !== "ended" && (!record.backend || summary.model !== null) && record.model !== summary.model) {
        record.model = summary.model;
        changed = true;
      }
      if (summary.capabilities && JSON.stringify(record.capabilities) !== JSON.stringify(summary.capabilities)) {
        record.capabilities = summary.capabilities;
        changed = true;
      }
      const nextEffort = summary.effort && isEffortLevel(summary.effort) ? summary.effort : undefined;
      if (summary.phase !== "ended" && !record.backend && record.effort !== nextEffort) {
        if (nextEffort) record.effort = nextEffort;
        else delete record.effort;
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
    if (!this.timelines[record.key]) return;
    const waiting = this.#unapplied.get(sessionId);
    if (waiting) waiting.push(...entries);
    else this.#unapplied.set(sessionId, [...entries]);
    this.#applyOnFrame();
  }

  /**
   * Applies waiting lines once per frame: several threads streaming at once,
   * or batches that piled up while the page was busy, cost one update.
   */
  #applyOnFrame(): void {
    if (this.#cancelFrame) return;
    if (typeof requestAnimationFrame !== "function") {
      this.#applyWaiting();
      return;
    }
    const apply = () => this.#applyWaiting();
    const frame = requestAnimationFrame(apply);
    const timer = setTimeout(apply, FRAME_FALLBACK_MS);
    this.#cancelFrame = () => {
      cancelAnimationFrame(frame);
      clearTimeout(timer);
    };
  }

  /** Applies waiting lines now. Call before reading a timeline outside the page, or moving its thread to another session. */
  #applyWaiting(): void {
    this.#cancelFrame?.();
    this.#cancelFrame = null;
    const waiting = [...this.#unapplied];
    this.#unapplied.clear();
    for (const [sessionId, entries] of waiting) {
      const record = this.recordFor(sessionId);
      const timeline = record && this.timelines[record.key];
      if (!timeline) continue;
      for (const entry of entries) applyLine(timeline, entry.line, entry.seq, entry.at_ms ?? null);
    }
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

  /**
   * Fills a thread's timeline once: live events reach only timelines that
   * exist. A thread with no session reads Claude Code's saved transcript,
   * without starting an agent; one that could not be read is tried again, and
   * so is a session whose replay failed.
   */
  async #ensureLoaded(record: ThreadRecord): Promise<void> {
    const key = record.key;
    const retry = record.sessionId ? this.replayErrors[key] !== undefined : this.historyStatus[key]?.status === "unavailable";
    if (this.timelines[key] && !retry) return;
    if (record.sessionId) {
      await this.#load(record);
      return;
    }
    if (record.conversationId && !record.backend) {
      await this.#loadHistory(record);
      return;
    }
    this.timelines[key] = emptyThread();
    // Codex and ACP ids name nothing in Claude Code's store.
    if (record.conversationId) {
      this.historyStatus[key] = { status: "absent", reason: "Saved transcripts can be read only for Claude Code threads." };
    }
  }

  /** Tries again to load a thread whose replay or saved transcript could not be read. */
  async reload(key: string): Promise<void> {
    const record = this.record(key);
    if (record) await this.#ensureLoaded(record);
  }

  /** The reader has read a thread's error. */
  clearError(key: string): void {
    delete this.errors[key];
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

  /** Reads a stopped thread's saved transcript once at a time, as `#load` does a session. */
  #loadHistory(record: ThreadRecord): Promise<void> {
    const running = this.#loads.get(record.key);
    if (running) return running;
    const load = this.#fetchHistory(record).finally(() => {
      if (this.#loads.get(record.key) === load) this.#loads.delete(record.key);
    });
    this.#loads.set(record.key, load);
    return load;
  }

  /** The thread has a session now: `#load` must replay it, not join a transcript read still on its way. */
  #leaveHistory(key: string): void {
    delete this.historyStatus[key];
    delete this.replayErrors[key];
    this.#loads.delete(key);
  }

  async #fetchHistory(record: ThreadRecord): Promise<void> {
    if (!record.conversationId || record.sessionId) return;
    const key = record.key;
    const request: MaviHistoryRequest =
      record.target.kind === "local"
        ? { conversationId: record.conversationId, repoPath: record.target.root }
        : {
            conversationId: record.conversationId,
            host: record.target.host,
            dir: record.target.dir,
            ...(record.target.runner_id ? { runnerId: record.target.runner_id } : {}),
          };
    try {
      const history = await maviClient.history(request);
      // Forgotten or resumed while the transcript was on its way: the session's replay fills it.
      const current = this.record(key);
      if (!current || current.sessionId) return;
      this.timelines[key] = emptyThread();
      const timeline = this.timelines[key]!;
      for (const line of history.lines) applyLine(timeline, line);
      this.historyStatus[key] = { status: history.status, reason: history.reason };
    } catch (error) {
      const current = this.record(key);
      if (!current || current.sessionId) return;
      this.timelines[key] = emptyThread();
      this.historyStatus[key] = {
        status: "unavailable",
        reason: error instanceof Error ? error.message : String(error),
      };
    }
  }

  async #replay(record: ThreadRecord): Promise<void> {
    if (!record.sessionId) return;
    this.#applyWaiting();
    this.#loading.add(record.key);
    // After a failed replay the timeline holds only later lines: it is built
    // again from the first one, and stays on screen until that works.
    const again = this.replayErrors[record.key] !== undefined;
    const timeline = (again ? undefined : this.timelines[record.key]) ?? emptyThread();
    let filled = false;
    try {
      const replay = await maviClient.events(record.sessionId, timeline.lastSeq);
      // Forgotten while the replay was on its way: nothing to fill.
      if (!this.record(record.key)) return;
      // A thread's first replay can be thousands of lines, and each write
      // through `$state` costs: they go into a plain copy, shown once. Items
      // already on screen stay the same objects and get the few lines a new
      // session starts with in place.
      const next = timeline.items.length > 0 ? timeline : ($state.snapshot(timeline) as ThreadState);
      if (next !== timeline) carryScratch(timeline, next);
      for (const entry of replay.entries) applyLine(next, entry.line, entry.seq, entry.at_ms ?? null);
      this.timelines[record.key] = next;
      if (next !== timeline) carryScratch(next, this.timelines[record.key]!);
      delete this.replayErrors[record.key];
      filled = true;
      this.#onSummary(replay.summary);
    } catch (error) {
      if (!this.record(record.key)) return;
      const message = error instanceof Error ? error.message : String(error);
      // A timeline that goes on from an earlier session has its history already;
      // building it again would lose that.
      if (!filled && (again || timeline.items.length === 0)) this.replayErrors[record.key] = message;
      else this.errors[record.key] = message;
      this.timelines[record.key] ??= timeline;
    } finally {
      this.#loading.delete(record.key);
      const buffered = this.#buffer.get(record.key) ?? [];
      this.#buffer.delete(record.key);
      const live = this.timelines[record.key];
      if (live) for (const entry of buffered) applyLine(live, entry.line, entry.seq, entry.at_ms ?? null);
    }
  }

  /** Starts an agent and its thread, and shows it in a pane. Nothing is sent to it. */
  async startThread(options: StartThreadOptions): Promise<string> {
    // Bound before the first await: focus may move to another pane while the agent starts.
    const paneId = options.paneId ?? this.focusedPaneId;
    const request: StartRequest =
      options.target.kind === "local"
        ? { repoPath: options.target.repoPath, mode: options.mode }
        : {
            host: options.target.host,
            dir: options.target.dir,
            mode: options.mode,
            ...(options.target.runnerId ? { runnerId: options.target.runnerId } : {}),
            ...(options.target.signinAccount ? { signinAccount: options.target.signinAccount } : {}),
          };
    if (options.acknowledged) request.acknowledged = true;
    if (options.model) request.model = options.model;
    if (options.effort) request.effort = options.effort;
    const backend = options.backend ?? "claude";
    if (backend !== "claude") request.backend = backend;
    if (backend === "acp" && options.launcherId) request.launcherId = options.launcherId;
    if (backend === "manvi") request.manviTarget = options.manviTarget;
    // The key exists before the agent does: the host names the agent's tabs by it.
    const threadKey = newKey();
    request.threadKey = threadKey;
    const summary = await maviClient.start(request);
    const target: MaviTarget = summary.target;
    const now = Date.now();
    const record: ThreadRecord = {
      key: threadKey,
      sessionId: summary.id,
      title: options.title,
      target,
      mode: options.mode,
      model: options.model ?? null,
      ...(options.effort ? { effort: options.effort } : {}),
      conversationId: null,
      createdAt: now,
      lastActivityAt: now,
      seenAt: now,
      movedToTerminalAt: null,
      ...(backend === "claude" ? {} : { backend, launcherId: request.launcherId ?? null }),
      ...(request.signinAccount ? { signinAccount: request.signinAccount } : {}),
      ...(options.handedOffFrom ? { handedOffFrom: options.handedOffFrom } : {}),
    };
    this.records = [record, ...this.records];
    if (options.handedOffFrom) {
      const source = this.record(options.handedOffFrom);
      if (source) source.handedOffTo = threadKey;
    }
    this.summaries[summary.id] = summary;
    this.timelines[record.key] = emptyThread();
    this.#persist();
    // Before a pane shows it: a composer reads its draft once, when it mounts.
    options.beforeShown?.(threadKey);
    this.#place(record.key, paneId);
    // Anything the agent printed before the record existed (a startup hook).
    await this.#load(record);
    return threadKey;
  }

  async create(options: NewThreadOptions): Promise<string> {
    const { firstMessage, attachments, onFirstMessageSent, ...start } = options;
    const key = await this.startThread({ ...start, title: titleFrom(firstMessage || fallbackTitleForAttachments(attachments)) });
    try {
      await this.send(key, firstMessage, attachments);
      onFirstMessageSent?.();
    } catch (error) {
      // The thread exists either way: a retry from the form would start a
      // second agent (and, with a new worktree, a second worktree). The
      // message waits in the thread's composer with the reason beside it.
      if (firstMessage) this.drafts[key] = firstMessage;
      if (attachments?.length) this.draftAttachments[key] = [...attachments];
      this.#saveUnsent();
      this.errors[key] = error instanceof Error ? error.message : String(error);
    }
    return key;
  }

  /** Starts a new agent for a record whose agent is not running, resuming its conversation. */
  async resume(key: string, acknowledged = false): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const base: StartRequest =
      record.target.kind === "local"
        ? { repoPath: record.target.root, mode: record.mode as MaviModeId }
        : {
            host: record.target.host,
            dir: record.target.dir,
            mode: record.mode as MaviModeId,
            ...(record.target.runner_id ? { runnerId: record.target.runner_id } : {}),
            ...(record.signinAccount ? { signinAccount: record.signinAccount } : {}),
          };
    const backend = backendOf(record);
    if (backend !== "claude") base.backend = backend;
    if (backend === "acp" && record.launcherId) base.launcherId = record.launcherId;
    if (backend === "manvi") {
      // Its model may have been changed since, so it is shown again.
      const target = await confirmManviStart();
      if (!target) return;
      base.manviTarget = target;
    }
    const caps = this.summaryOf(record)?.capabilities ?? record.capabilities;
    const resumes = !!record.conversationId && canResumeConversation(backend, caps);
    if (resumes) base.resume = record.conversationId!;
    if (record.model) base.model = record.model;
    if (record.effort) base.effort = record.effort;
    if (acknowledged) base.acknowledged = true;
    base.threadKey = key;
    delete this.errors[key];
    const summary = await maviClient.start(base);
    // The ended session's last lines, before its id is replaced.
    this.#applyWaiting();
    record.sessionId = summary.id;
    if (summary.target.kind === "ssh") {
      // Its saved runner may have been removed, or added again under a new id. An
      // account belongs to a saved runner, so it goes with the runner.
      record.target = summary.target;
      if (!summary.target.runner_id) delete record.signinAccount;
    }
    this.#leaveHistory(key);
    this.summaries[summary.id] = summary;
    // Only Claude Code's transcript is replayed; a Codex thread continues its
    // conversation, but what it said before is only what this page kept.
    if (resumes && backend === "claude") {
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
        text: resumes
          ? "Resumed this conversation."
          : timeline.items.length > 0 && !canResumeConversation(backend, caps)
            ? "Started a new agent for this thread. It has not read the messages above."
            : "Started a new agent for this thread.",
      });
      if (!resumes) record.conversationId = null;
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
        backendOf(r) === "claude" &&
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
        backendOf(r) === "claude" &&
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
      this.#leaveHistory(key);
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
    const caps = summary?.capabilities ?? record.capabilities;
    // Refused here rather than queued: the host would refuse the whole turn later.
    if (items.length > 0 && !takesAttachments(backendOf(record), caps)) {
      throw new Error(attachmentsNote(providerLabel(backendOf(record), record.launcherId, acpLaunchers.profiles)));
    }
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
    this.#tellPlaced(key, text);
    delete this.errors[key];
    this.#dropDelivered(key, shared);
  }

  /**
   * Steers an in-flight turn on a backend that accepts mid-turn input (Codex).
   * If the turn finished just before or during the RPC, falls back to a normal
   * send when the session is now idle/ready; otherwise rethrows so drafts and
   * shared context stay intact.
   */
  async steer(key: string, text: string, attachments?: readonly MaviAttachmentDraft[]): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) throw new Error("Resume this thread before sending.");
    const backend = backendOf(record);
    const label = providerLabel(backend, record.launcherId, acpLaunchers.profiles);
    const items = [...(attachments ?? [])];
    if (!canSteerMidTurn(backend)) {
      throw new Error(noSteerNote(label));
    }
    const summary = this.summaries[record.sessionId];
    if (summary?.phase === "approval") {
      throw new Error("Answer the pending approval request before steering this turn.");
    }
    if (summary && (summary.phase === "idle" || summary.phase === "ready")) {
      await this.send(key, text, items);
      return;
    }
    if (items.length > 0) throw new Error(steerAttachmentsNote(label));
    const shared = this.sharedContext[key] ?? [];
    const outgoing = composeWithSharedContext(text, shared);
    try {
      await maviClient.steer(record.sessionId, outgoing);
    } catch (error) {
      const latest = this.summaries[record.sessionId];
      if (latest && (latest.phase === "idle" || latest.phase === "ready")) {
        await maviClient.send(record.sessionId, outgoing);
      } else {
        throw error;
      }
    }
    this.#tellPlaced(key, text);
    delete this.errors[key];
    this.#dropDelivered(key, shared);
  }

  /**
   * Promotes a queued message to steer the running turn immediately. Restores
   * the message at its original position in the queue if steering fails.
   */
  async steerQueued(key: string, index: number): Promise<void> {
    const record = this.record(key);
    const queue = this.queues[key];
    if (!record?.sessionId || !queue || index < 0 || index >= queue.length) return;
    const text = queue[index] ?? "";
    const atts = this.queuedAttachments[key]?.[index] ?? [];
    const backend = backendOf(record);
    const label = providerLabel(backend, record.launcherId, acpLaunchers.profiles);
    if (!canSteerMidTurn(backend)) {
      throw new Error(noSteerNote(label));
    }
    if (atts.length > 0) throw new Error(steerAttachmentsNote(label));
    this.queues[key] = queue.filter((_, i) => i !== index);
    const queuedAtts = this.queuedAttachments[key];
    if (queuedAtts) {
      this.queuedAttachments[key] = queuedAtts.filter((_, i) => i !== index);
    }
    this.#saveUnsent();
    try {
      await this.steer(key, text, atts);
    } catch (error) {
      const currentQueue = this.queues[key] ?? [];
      const currentAtts = this.queuedAttachments[key] ?? currentQueue.map(() => []);
      const restoreAt = Math.min(index, currentQueue.length);
      const nextQueue = [...currentQueue];
      nextQueue.splice(restoreAt, 0, text);
      const nextAtts = currentQueue.map((_, i) => currentAtts[i] ?? []);
      nextAtts.splice(restoreAt, 0, [...atts]);
      this.queues[key] = nextQueue;
      this.queuedAttachments[key] = nextAtts;
      this.#saveUnsent();
      this.errors[key] = error instanceof Error ? error.message : String(error);
      throw error;
    }
  }

  /** A thread's timeline, replayed from the host first if this run has not shown it. */
  async loadTimeline(key: string): Promise<ThreadState | null> {
    const record = this.record(key);
    if (!record) return null;
    await this.#ensureLoaded(record);
    return this.timelines[key] ?? null;
  }

  /** Holds context beside a thread's composer, to go with its next message. */
  holdContext(key: string, context: Omit<SharedContext, "id" | "createdAt">): void {
    const held: SharedContext = { ...context, id: newKey(), createdAt: Date.now() };
    this.sharedContext[key] = [...(this.sharedContext[key] ?? []), held];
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
      // A thread never opened this run has no timeline: fill it first.
      await this.#ensureLoaded(from);
      this.#applyWaiting();
      text = buildClientTranscript(this.timelines[fromKey]);
      if (!text.trim()) {
        const why = this.historyStatus[fromKey]?.reason;
        return { ok: false, reason: why ? `“${from.title}” has nothing to share: ${why}` : `“${from.title}” has no conversation to share yet.` };
      }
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

  /** Rewrites a queued message in place, keeping its attachments and its turn in the order. */
  editQueued(key: string, index: number, text: string): void {
    const queue = this.queues[key];
    if (!queue || index < 0 || index >= queue.length) return;
    const next = text.trim();
    if (!next && !this.queuedAttachments[key]?.[index]?.length) {
      this.unqueue(key, index);
      return;
    }
    this.queues[key] = queue.map((item, i) => (i === index ? next : item));
    this.#saveUnsent();
  }

  /** Moves a queued message, with its attachments, to another place in the order. */
  moveQueued(key: string, from: number, to: number): void {
    const queue = this.queues[key];
    if (!queue || from === to || queue[from] === undefined || queue[to] === undefined) return;
    const move = <T>(list: readonly T[]): T[] => {
      const next = [...list];
      next.splice(to, 0, ...next.splice(from, 1));
      return next;
    };
    const atts = this.queuedAttachments[key] ?? [];
    this.queuedAttachments[key] = move(queue.map((_, i) => atts[i] ?? []));
    this.queues[key] = move(queue);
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
      this.#tellPlaced(key, text);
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

  async answer(key: string, requestId: string, decision: MaviApprovalDecision, message?: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    await maviClient.answer(record.sessionId, requestId, decision, message);
  }

  async revokeRule(key: string, ruleId: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    const rules = await maviClient.revokeRule(record.sessionId, ruleId);
    const thread = this.timelines[key];
    if (thread) thread.sessionRules = rules;
  }

  async clearRules(key: string): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    const rules = await maviClient.clearRules(record.sessionId);
    const thread = this.timelines[key];
    if (thread) thread.sessionRules = rules;
  }

  /** Dispatches a live MCP control action (`reload_plugins` or `reconnect`) to a running session. */
  async mcpAction(
    key: string,
    action: "reload_plugins" | "reconnect",
    serverName?: string,
  ): Promise<MaviMcpActionResult> {
    const record = this.record(key);
    if (!record?.sessionId) {
      return { ok: false, requiresRestart: true, message: "This thread's agent is not running." };
    }
    return await maviClient.mcpAction(record.sessionId, action, serverName);
  }

  async setMode(key: string, mode: MaviModeId, acknowledged = false): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if (record.mode === mode && (!live || summary?.mode === mode)) return;
    if (live && record.sessionId) {
      const updated = await maviClient.setMode(record.sessionId, mode, acknowledged);
      const current = this.#takeSwitched(key, updated);
      if (current) {
        current.mode = updated.mode;
        this.#persist();
      }
      return;
    }
    record.mode = mode;
    this.#persist();
  }

  /** Changes a Claude Code thread's model; `null` is the agent's own default. */
  async setModel(key: string, model: string | null): Promise<void> {
    const record = this.record(key);
    if (!record) return;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    if (record.model === model && (!live || summary?.model === model)) return;
    if (live && record.sessionId) {
      const updated = await maviClient.setModel(record.sessionId, model);
      const current = this.#takeSwitched(key, updated);
      if (current) {
        current.model = updated.model;
        this.#persist();
      }
      return;
    }
    record.model = model;
    this.#persist();
  }

  /** Changes a Claude Code thread's reasoning effort; `null` is the agent's own default. */
  async setEffort(key: string, effort: EffortLevel | null): Promise<void> {
    const record = this.record(key);
    if (!record || record.backend) return;
    const summary = this.summaryOf(record);
    const live = Boolean(record.sessionId && summary && summary.phase !== "ended");
    const next = effort ?? undefined;
    if (record.effort === next && (!live || (summary?.effort ?? undefined) === next)) return;
    if (live && record.sessionId) {
      const updated = await maviClient.setEffort(record.sessionId, effort);
      const current = this.#takeSwitched(key, updated);
      if (current) {
        const confirmedEffort = updated.effort && isEffortLevel(updated.effort) ? updated.effort : undefined;
        if (confirmedEffort) current.effort = confirmedEffort;
        else delete current.effort;
        this.#persist();
      }
      return;
    }
    if (next) record.effort = next;
    else delete record.effort;
    this.#persist();
  }

  /**
   * Keeps the summary a live switch answered with, unless a newer one or the
   * thread's end came first. Returns the record while it still runs that
   * session.
   */
  #takeSwitched(key: string, updated: MaviSummary): ThreadRecord | undefined {
    const existing = this.summaries[updated.id];
    if (!existing || (existing.phase !== "ended" && updated.last_activity_ms >= existing.last_activity_ms)) {
      this.summaries[updated.id] = updated;
    }
    const current = this.record(key);
    return current && current.sessionId === updated.id && this.summaries[updated.id]?.phase !== "ended" ? current : undefined;
  }

  async interrupt(key: string): Promise<void> {
    const record = this.record(key);
    if (record?.sessionId) await maviClient.interrupt(record.sessionId);
  }

  /** Whether a thread at its usage limit continues by itself after it, this once. */
  async setResume(key: string, wanted: boolean): Promise<void> {
    const record = this.record(key);
    if (!record?.sessionId) return;
    const answer = wanted ? maviClient.scheduleResume : maviClient.cancelResume;
    this.#takeSwitched(key, await answer(record.sessionId));
  }

  async stop(key: string): Promise<void> {
    const record = this.record(key);
    if (record?.sessionId) await maviClient.stop(record.sessionId);
  }

  async reconnect(key: string): Promise<void> {
    const record = this.record(key);
    const id = record?.sessionId;
    if (!id || this.#reconnecting.has(id)) return;
    this.#reconnecting.add(id);
    try {
      const summary = await maviClient.reconnect(id);
      this.#onSummary(summary);
    } finally {
      this.#reconnecting.delete(id);
    }
  }

  /** Re-triggers reconnect for every SSH thread parked in `disconnected` (e.g. on wake or `online`). */
  reconnectDisconnected(): void {
    for (const record of this.records) {
      const summary = this.summaryOf(record);
      if (summary?.phase === "disconnected") {
        void this.reconnect(record.key).catch(() => {
          /* next wake or manual Reconnect will retry */
        });
      }
    }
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
      // A thread never opened this run has no timeline: fill it first.
      await this.#ensureLoaded(record);
      this.#applyWaiting();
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
    this.#forgotten.add(key);
    // Threads it delegated end with it, the queued ones too. Asked when the
    // list could not be read as well: the host then knows better than we do.
    const delegated = Object.values(this.delegations).filter((d) => d.parent_key === key);
    if (delegated.length > 0 || this.delegationsUnknown(key)) {
      void delegationClient.forget(key).catch(() => {});
      for (const delegation of delegated) delete this.delegations[delegation.id];
    }
    const own = record ? this.delegationOf(record) : null;
    if (own && isUnfinished(own)) void delegationClient.stop(own.id).catch(() => {});
    if (record?.sessionId && this.summaries[record.sessionId]?.phase !== "ended") void maviClient.stop(record.sessionId);
    // Forgetting a thread ends its terminal tabs too; a stop or interrupt does not.
    if (record) {
      childTabs.forget(key);
      void closeThreadChildren(key).catch(() => {});
    }
    this.records = this.records.filter((r) => r.key !== key);
    delete this.timelines[key];
    delete this.queues[key];
    delete this.queuedAttachments[key];
    delete this.drafts[key];
    delete this.draftAttachments[key];
    delete this.sharedContext[key];
    this.#saveUnsent();
    delete this.errors[key];
    delete this.replayErrors[key];
    delete this.historyStatus[key];
    delete this.summarizing[key];
    delete this.summaryErrors[key];
    this.#buffer.delete(key);
    this.#placed.delete(key);
    if (this.diffOrigin?.key === key) this.diffOrigin = null;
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
    this.#applyWaiting();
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
    void this.hydrateVisiblePanes();
  }

  /** Who is told when a text they placed is sent, by that text. */
  readonly #owed = new Map<string, (message: string) => void>();

  /**
   * Tells whoever placed a text that is in `sent` that it went out. A form
   * opened without a request may hold the draft their text is in: the request
   * ended when the first form took it.
   */
  readonly tellOwed = (sent: string): void => {
    for (const [text, told] of [...this.#owed]) {
      if (!text || !sent.includes(text)) continue;
      this.#owed.delete(text);
      told(sent);
    }
  };

  requestCompose(message: string, options: ComposeOptions = {}): void {
    this.#composeId += 1;
    // The form adds this below what is unsent, so whoever filled it before is
    // still owed the call; each looks for its own words in what is sent. The
    // same words placed again are one text, and are counted by one caller.
    if (options.onSent) this.#owed.set(message.trim(), options.onSent);
    const owed = [...this.#owed.values()];
    this.composeRequest = {
      id: this.#composeId,
      message,
      newWorktree: options.newWorktree === true,
      onSent: owed.length > 1 ? (sent) => { for (const told of owed) told(sent); } : owed[0],
    };
  }

  /**
   * Ends a compose request once a form has it. The request outlives the page,
   * which unmounts whenever another view shows: left here, it was handed to
   * the form again on every return, over whatever thread should show. A newer
   * request that replaced it meanwhile is kept.
   */
  takeCompose(id: number): void {
    if (this.composeRequest?.id === id) this.composeRequest = null;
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

maviSummary.register({
  diffThread: (root) => maviStore.diffThread(root),
  attention: () => maviStore.attention(),
  summaries: () =>
    maviStore.records
      .map((record) => maviStore.summaryOf(record))
      .filter((summary): summary is MaviSummary => summary !== null),
  liveThreads: () =>
    maviStore.records
      .filter((record) => {
        const phase = maviStore.summaryOf(record)?.phase;
        return !!phase && phase !== "ended";
      })
      .map((record) => ({
        key: record.key,
        title: record.title,
        status: maviStore.status(record),
      }))
      .sort((a, b) => STATUS_PRIORITY.indexOf(a.status) - STATUS_PRIORITY.indexOf(b.status))
      .slice(0, 6),
});
