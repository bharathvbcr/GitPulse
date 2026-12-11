import { writable } from "svelte/store";
import { currentSessionLimit } from "./sessionLimit";
import { identityKey, isCaseInsensitiveFs, type PathIdentityOptions } from "../repos/paths";
import { cleanTabName, type LauncherKind } from "./tabs";
import type { KillOrigin } from "./killOrigin";
import type { EffectiveIsolation } from "../isolation/types";
import { windowSyncBridge, type WindowSyncBridge } from "../windowing/syncBridge";

/**
 * Serializable terminal session metadata synchronized across windows over
 * `BroadcastChannel`. Intentionally omits raw PTY byte streams and local
 * lifecycle callbacks (`close`, `confirmClose`, `reveal`).
 */
export interface RemoteTerminalSessionData {
  key: string;
  repoPath: string;
  checkout?: string;
  family?: string;
  label: string;
  launcher?: LauncherKind;
  status: string;
  sessionId?: string;
  title?: string;
  parentSessionId?: string;
  childAlias?: string;
  isActive?: boolean;
  splitSlot?: number | null;
  attention?: string | null;
  isolation?: EffectiveIsolation;
  taskRunId?: string;
  continuesRunId?: string;
}

export interface TerminalSessionRecord {
  key: string;
  /** Owning window ID for remote sessions synced from another webview. */
  windowId?: string;
  /** True for read-only entries mirrored from another window via BroadcastChannel. */
  readOnly?: boolean;
  /** The repository tab whose panel holds this session: Go to, close and counts. */
  repoPath: string;
  /**
   * The checkout the process runs in, when that is not `repoPath`: an agent
   * hosted in another checkout of the same repository. What a list names.
   */
  checkout?: string;
  /**
   * The repository family of `repoPath`, when a session a reloaded page left
   * running was adopted with one: lets Go to show it in an open checkout of
   * the same repository rather than open a tab for its own.
   */
  family?: string;
  label: string;
  /**
   * What the process is: a shell or an agent CLI. `label` is that kind as
   * display text; surfaces that decide on it (an agent chip) read this.
   * Absent only on a record a caller built without one.
   */
  launcher?: LauncherKind;
  status: string;
  /**
   * The backend's own id for the PTY, once one has started.
   *
   * Absent while a session is still spawning, and absent for good if it never
   * did. It is what a native notification is keyed by, so this is the only
   * bridge from a banner the user clicked back to the tab that raised it —
   * `key` is a renderer invention the backend has never seen.
   */
  sessionId?: string;
  /**
   * What the session is about, when it is about something: the task title of
   * an attempt's terminal or a resumed conversation. "Claude" alone does not
   * say which of three Claude sessions is the one waiting on you.
   */
  title?: string;
  /** Parent backend PTY session id when spawned or granted as an Option A child. */
  parentSessionId?: string;
  /** Parent-scoped alias name when set at spawn or grant time. */
  childAlias?: string;
  /** True when this session is currently focused in its repository's terminal dock. */
  isActive?: boolean;
  /** 1-based visible split slot index when shown in a multi-pane split layout, or null. */
  splitSlot?: number | null;
  /** Urgent agent attention phrase (e.g. "Needs input", "Error") when waiting on the user. */
  attention?: string | null;
  /**
   * The isolation the process runs under, as its spawn (or the backend
   * listing) reported it. Absent when it was started without isolation or
   * nothing has said yet: absent claims nothing.
   */
  isolation?: EffectiveIsolation;
  /** Set when the process is a task attempt's, which a close ends for good. */
  taskRunId?: string;
  /**
   * Set when the process continues an ended attempt's conversation. It names
   * that attempt so the task can list the session, and nothing more: unlike
   * `taskRunId`, closing it ends no attempt.
   */
  continuesRunId?: string;
  /**
   * Stops the process without asking; the tab stays, showing that it ended.
   * `origin` is the route that asked (`killOrigin.ts`): a protected session
   * survives the batch routes, so a caller that closes several names its own.
   * Absent, the close is a direct one.
   */
  close: (origin?: KillOrigin) => Promise<void>;
  /**
   * Asks the panel's question — the one the tab's × asks — and resolves to
   * whether to go ahead: true at once when closing would interrupt nothing,
   * otherwise the person's answer. The Sessions list asks this before
   * `close`, so stopping a working agent from there is never silent. Absent
   * only for a record whose panel wired none.
   */
  confirmClose?: () => Promise<boolean>;
  /**
   * Brings this session on screen inside its own panel: selects its tab in
   * that repository's strip and focuses the terminal.
   *
   * Owned by the panel, not the session, because focusing an xterm that sits
   * behind a hidden tab shows the user nothing. Optional so a record whose
   * panel has not wired one is still listed — a session you cannot jump to is
   * better than a session you cannot see.
   */
  reveal?: () => void;
}

/**
 * Session counts per checkout, looked up by checkout identity.
 *
 * `get` and `has` accept any spelling of a checkout — a different case on a
 * case-insensitive volume, a trailing or doubled separator — because the
 * strip and the Agents plane treat those as one checkout (`identityKey`), and
 * a badge that did not would count one checkout as two, or miss it. The
 * entry is named by the first spelling seen, so `keys()` stays a real path.
 */
class RepoSessionCounts extends Map<string, number> {
  private readonly spellings = new Map<string, string>();

  constructor(private readonly options: PathIdentityOptions) {
    super();
  }

  add(path: string): void {
    this.set(path, (this.get(path) ?? 0) + 1);
  }

  override set(path: string, count: number): this {
    const identity = identityKey(path, this.options);
    // A blank or unreadable path names no checkout, so it is not counted.
    if (!identity) return this;
    const spelling = this.spellings.get(identity) ?? path;
    this.spellings.set(identity, spelling);
    return super.set(spelling, count);
  }

  override get(path: string): number | undefined {
    const spelling = this.spellings.get(identityKey(path, this.options));
    return spelling === undefined ? undefined : super.get(spelling);
  }

  override has(path: string): boolean {
    return this.get(path) !== undefined;
  }

  override delete(path: string): boolean {
    const identity = identityKey(path, this.options);
    const spelling = this.spellings.get(identity);
    if (spelling === undefined) return false;
    this.spellings.delete(identity);
    return super.delete(spelling);
  }

  override clear(): void {
    this.spellings.clear();
    super.clear();
  }
}

/**
 * How many live sessions each repository checkout holds.
 *
 * Matched by checkout identity, the rule the repository store and tab strip
 * use (`repos/paths.ts::identityKey`), with the same `caseInsensitive`
 * default the store takes when none is injected. It used to be exact string
 * equality on the claim that every producer hands out one spelling; a task
 * launch's checkout, an adopted session's host path and a tab's path do not
 * always agree, and the badge then counted the wrong repository.
 *
 * Pure and separate from the store so the tab bar's badge can be tested
 * without a PTY, and so "no sessions" is a value rather than a rendering
 * accident: a checkout with none has no entry, never a 0.
 */
export function sessionsByRepo(
  records: readonly Pick<TerminalSessionRecord, "repoPath">[],
  options: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() },
): Map<string, number> {
  const counts = new RepoSessionCounts(options);
  for (const record of records) counts.add(record.repoPath);
  return counts;
}

/**
 * The tab that owns a backend PTY id, or null.
 *
 * Null for an id nothing is running — a banner for a session that has since
 * ended is the ordinary case, not an error, and the caller shows the terminal
 * rather than inventing a tab.
 */
export function sessionByNativeId(
  records: readonly TerminalSessionRecord[],
  sessionId: string,
): TerminalSessionRecord | null {
  if (!sessionId) return null;
  return records.find((record) => record.sessionId === sessionId) ?? null;
}

/**
 * The agent sessions a quit would end: every record that holds a native
 * process (it has an id; an exited session has already released its record)
 * and runs an agent CLI, whether a tab shows it or it was left in Sessions.
 * A plain shell is not counted — its job, if any, is the shell's own.
 */
export function runningAgents<T extends Pick<TerminalSessionRecord, "launcher" | "sessionId">>(records: readonly T[]): T[] {
  return records.filter((record) => Boolean(record.sessionId) && record.launcher !== undefined && record.launcher !== "shell");
}

/**
 * Stops a session from outside its tab — the Sessions list, a task's Agents
 * pane — asking the tab's own question first. Resolves to whether it was
 * stopped, so a declined question is not reported as a stop.
 */
export async function closeWithConfirmation(
  record: Pick<TerminalSessionRecord, "close" | "confirmClose">,
  origin?: KillOrigin,
): Promise<boolean> {
  if (!(await (record.confirmClose?.() ?? true))) return false;
  await (origin ? record.close(origin) : record.close());
  return true;
}

/**
 * A reservation refused because every session slot is taken. Its own type so
 * a caller that can wait (a queued task terminal) tells it apart from a
 * reservation that can never succeed, without matching the sentence.
 */
export class SessionCapacityError extends Error {
  constructor(readonly limit: number) {
    super(`All ${limit} terminal sessions are in use across repositories`);
    this.name = "SessionCapacityError";
  }
}

function toRemoteSessionData(record: TerminalSessionRecord): RemoteTerminalSessionData {
  return {
    key: record.key,
    repoPath: record.repoPath,
    ...(record.checkout !== undefined ? { checkout: record.checkout } : {}),
    ...(record.family !== undefined ? { family: record.family } : {}),
    label: record.label,
    ...(record.launcher !== undefined ? { launcher: record.launcher } : {}),
    status: record.status,
    ...(record.sessionId !== undefined ? { sessionId: record.sessionId } : {}),
    ...(record.title !== undefined ? { title: record.title } : {}),
    ...(record.parentSessionId !== undefined ? { parentSessionId: record.parentSessionId } : {}),
    ...(record.childAlias !== undefined ? { childAlias: record.childAlias } : {}),
    ...(record.isActive !== undefined ? { isActive: record.isActive } : {}),
    ...(record.splitSlot !== undefined ? { splitSlot: record.splitSlot } : {}),
    ...(record.attention !== undefined ? { attention: record.attention } : {}),
    ...(record.isolation !== undefined ? { isolation: record.isolation } : {}),
    ...(record.taskRunId !== undefined ? { taskRunId: record.taskRunId } : {}),
    ...(record.continuesRunId !== undefined ? { continuesRunId: record.continuesRunId } : {}),
  };
}

function toReadOnlyRemoteRecord(
  windowId: string,
  data: RemoteTerminalSessionData,
): TerminalSessionRecord {
  return {
    ...data,
    key: `${windowId}:${data.key}`,
    windowId,
    readOnly: true,
    close: async () => {},
  };
}

/** Capacity belongs to the app, including starts, closes, and remote windows. */
export function createSessionRegistry(syncBridge: WindowSyncBridge | null = null) {
  const records = new Map<string, TerminalSessionRecord>();
  const remoteRecords = new Map<string, Map<string, TerminalSessionRecord>>();
  const store = writable<TerminalSessionRecord[]>([]);

  function combinedRecords(): TerminalSessionRecord[] {
    const local = [...records.values()];
    if (remoteRecords.size === 0) return local;
    const localNativeIds = new Set(
      local.map((record) => record.sessionId).filter((id): id is string => Boolean(id)),
    );
    const out = [...local];
    for (const windowMap of remoteRecords.values()) {
      for (const remote of windowMap.values()) {
        if (remote.sessionId && localNativeIds.has(remote.sessionId)) continue;
        out.push(remote);
      }
    }
    return out;
  }

  function totalSessionCount(): number {
    return combinedRecords().length;
  }

  const publish = () => store.set(combinedRecords());

  function localSnapshot(): RemoteTerminalSessionData[] {
    return [...records.values()].map(toRemoteSessionData);
  }

  function applyRemoteSnapshot(
    windowId: string,
    sessions: readonly RemoteTerminalSessionData[],
  ): void {
    if (!windowId) return;
    if (sessions.length === 0) {
      if (remoteRecords.delete(windowId)) publish();
      return;
    }
    const next = new Map<string, TerminalSessionRecord>();
    for (const session of sessions) {
      if (!session?.key || !session.repoPath) continue;
      next.set(session.key, toReadOnlyRemoteRecord(windowId, session));
    }
    if (next.size === 0) {
      if (remoteRecords.delete(windowId)) publish();
      return;
    }
    remoteRecords.set(windowId, next);
    publish();
  }

  function upsertRemoteSession(windowId: string, session: RemoteTerminalSessionData): void {
    if (!windowId || !session?.key || !session.repoPath) return;
    const windowMap = remoteRecords.get(windowId) ?? new Map<string, TerminalSessionRecord>();
    windowMap.set(session.key, toReadOnlyRemoteRecord(windowId, session));
    remoteRecords.set(windowId, windowMap);
    publish();
  }

  function removeRemoteSession(windowId: string, key: string): void {
    const windowMap = remoteRecords.get(windowId);
    if (!windowMap || !windowMap.delete(key)) return;
    if (windowMap.size === 0) remoteRecords.delete(windowId);
    publish();
  }

  function clearRemoteWindow(windowId: string): void {
    if (!remoteRecords.delete(windowId)) return;
    publish();
  }

  if (syncBridge) {
    syncBridge.subscribe((message) => {
      if (message.type === "terminal:snapshot") {
        applyRemoteSnapshot(message.senderId, message.sessions);
      } else if (message.type === "terminal:upsert") {
        upsertRemoteSession(message.senderId, message.session);
      } else if (message.type === "terminal:remove") {
        removeRemoteSession(message.senderId, message.key);
      }
    });
    syncBridge.onPeerHello(() => {
      const snapshot = localSnapshot();
      if (snapshot.length > 0) {
        syncBridge.post({ type: "terminal:snapshot", sessions: snapshot });
      }
    });
    syncBridge.onPeerGone((peerId) => {
      clearRemoteWindow(peerId);
    });
  }

  return {
    subscribe: store.subscribe,
    reserve(record: TerminalSessionRecord) {
      if (records.has(record.key)) throw new Error("This terminal already owns a session slot");
      const limit = currentSessionLimit();
      if (totalSessionCount() >= limit) throw new SessionCapacityError(limit);
      return admit(record);
    },
    /**
     * Records a session the host already holds, with no capacity check. The
     * process exists whatever this page's limit says: a limit lowered after it
     * started, or a reload that lost the page's own count, must not hide it.
     * Refusing it left the host running a session nothing listed, and its
     * slot unreachable for Stop. The limit then applies to the next `reserve`,
     * which is refused until sessions are closed.
     */
    adopt(record: TerminalSessionRecord) {
      if (records.has(record.key)) throw new Error("This terminal already owns a session slot");
      return admit(record);
    },
    localSnapshot,
    applyRemoteSnapshot,
    upsertRemoteSession,
    removeRemoteSession,
    clearRemoteWindow,
  };
  function admit(record: TerminalSessionRecord) {
    records.set(record.key, record);
    publish();
    syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(record) });
    let released = false;
    return {
      current(): TerminalSessionRecord | undefined {
        return released ? undefined : (records.get(record.key) ?? record);
      },
      update(status: string) {
        if (released) return;
        const current = records.get(record.key) ?? record;
        if (current.status === status) return;
        const next = { ...current, status };
        records.set(record.key, next);
        publish();
        syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(next) });
      },
      retitle(title: string | undefined) {
        if (released) return;
        const cleaned = typeof title === "string" ? cleanTabName(title, 256) : "";
        const normalized = cleaned || undefined;
        const current = records.get(record.key) ?? record;
        if (current.title === normalized) return;
        const next = { ...current, title: normalized };
        records.set(record.key, next);
        publish();
        syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(next) });
      },
      setPlacement(placement: {
        isActive?: boolean;
        splitSlot?: number | null;
        attention?: string | null;
      }) {
        if (released) return;
        const current = records.get(record.key) ?? record;
        const nextActive = placement.isActive ?? false;
        const nextSplitSlot = placement.splitSlot ?? null;
        const nextAttention = placement.attention?.trim() || null;
        if (
          Boolean(current.isActive) === nextActive &&
          (current.splitSlot ?? null) === nextSplitSlot &&
          (current.attention ?? null) === nextAttention
        ) {
          return;
        }
        const next = {
          ...current,
          isActive: nextActive,
          splitSlot: nextSplitSlot,
          attention: nextAttention,
        };
        records.set(record.key, next);
        publish();
        syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(next) });
      },
      /**
       * Records the isolation the spawn reported. A restart is a new process,
       * so null clears what the previous one ran under.
       */
      setIsolation(isolation: EffectiveIsolation | null) {
        if (released) return;
        const current = records.get(record.key) ?? record;
        if ((current.isolation ?? null) === isolation) return;
        const { isolation: _previous, ...rest } = current;
        const next = isolation ? { ...rest, isolation } : rest;
        records.set(record.key, next);
        publish();
        syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(next) });
      },
      /**
       * Records the backend id once the PTY has one.
       *
       * One record per native session: any other record holding this id
       * gives way. A session a reloaded page left running is adopted as a
       * record of its own, and a task tab can take that same process over
       * through its own launch path ("Open terminal"), never through the
       * adopted record. Without this the session was listed twice, held
       * two slots against the shared limit, and the stale row's Close
       * stopped the live tab's process.
       */
      identify(sessionId: string) {
        if (released || !sessionId) return;
        const current = records.get(record.key) ?? record;
        if (current.sessionId === sessionId) return;
        for (const [key, other] of records) {
          if (key !== record.key && other.sessionId === sessionId) {
            records.delete(key);
            syncBridge?.post({ type: "terminal:remove", key });
          }
        }
        const next = { ...current, sessionId };
        records.set(record.key, next);
        publish();
        syncBridge?.post({ type: "terminal:upsert", session: toRemoteSessionData(next) });
      },
      release() {
        if (released) return;
        released = true;
        records.delete(record.key);
        publish();
        syncBridge?.post({ type: "terminal:remove", key: record.key });
      },
      /**
       * Gives this slot to another record, in one step: no capacity check,
       * because no slot is added, and no moment where the slot is free for
       * another tab to take. How a tab whose view went away hands its
       * still-running process to Sessions.
       */
      handOver(next: TerminalSessionRecord) {
        if (released) throw new Error("This terminal no longer owns a session slot");
        if (next.key !== record.key && records.has(next.key)) throw new Error("This terminal already owns a session slot");
        released = true;
        records.delete(record.key);
        if (next.key !== record.key) {
          syncBridge?.post({ type: "terminal:remove", key: record.key });
        }
        return admit(next);
      },
    };
  }
}
export const terminalSessions = createSessionRegistry(windowSyncBridge);
