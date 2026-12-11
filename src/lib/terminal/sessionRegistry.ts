import { writable } from "svelte/store";
import { currentSessionLimit } from "./sessionLimit";
import { identityKey, isCaseInsensitiveFs, type PathIdentityOptions } from "../repos/paths";
import { cleanTabName, type LauncherKind } from "./tabs";
import type { KillOrigin } from "./killOrigin";
import type { EffectiveIsolation } from "../isolation/types";
import { invoke } from "../ipc/invoke";
import {
  currentWindowLabel,
  isWindowStateHubActive,
  onWindowStateDelta,
  onWindowStateHydrate,
  syncTerminalSlot,
  type TerminalSessionWire,
} from "../sync/windowStateHub";

export interface TerminalSessionRecord {
  key: string;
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

function toWireRecord(record: TerminalSessionRecord): TerminalSessionWire {
  return {
    key: record.key,
    windowLabel: currentWindowLabel(),
    repoPath: record.repoPath,
    ...(record.checkout ? { checkout: record.checkout } : {}),
    ...(record.family ? { family: record.family } : {}),
    label: record.label,
    ...(record.launcher ? { launcher: record.launcher } : {}),
    status: record.status,
    ...(record.sessionId ? { sessionId: record.sessionId } : {}),
    ...(record.title ? { title: record.title } : {}),
    ...(record.parentSessionId ? { parentSessionId: record.parentSessionId } : {}),
    ...(record.childAlias ? { childAlias: record.childAlias } : {}),
    ...(record.isActive !== undefined ? { isActive: record.isActive } : {}),
    ...(record.splitSlot !== undefined ? { splitSlot: record.splitSlot } : {}),
    ...(record.attention !== undefined ? { attention: record.attention } : {}),
    ...(record.isolation ? { isolation: record.isolation } : {}),
    ...(record.taskRunId ? { taskRunId: record.taskRunId } : {}),
    ...(record.continuesRunId ? { continuesRunId: record.continuesRunId } : {}),
  };
}

function fromWireRecord(wire: TerminalSessionWire): TerminalSessionRecord {
  return {
    key: wire.key,
    repoPath: wire.repoPath,
    ...(wire.checkout ? { checkout: wire.checkout } : {}),
    ...(wire.family ? { family: wire.family } : {}),
    label: wire.label,
    ...(wire.launcher ? { launcher: wire.launcher as LauncherKind } : {}),
    status: wire.status,
    ...(wire.sessionId ? { sessionId: wire.sessionId } : {}),
    ...(wire.title ? { title: wire.title } : {}),
    ...(wire.parentSessionId ? { parentSessionId: wire.parentSessionId } : {}),
    ...(wire.childAlias ? { childAlias: wire.childAlias } : {}),
    ...(wire.isActive !== undefined ? { isActive: wire.isActive } : {}),
    ...(wire.splitSlot !== undefined ? { splitSlot: wire.splitSlot } : {}),
    ...(wire.attention !== undefined ? { attention: wire.attention } : {}),
    ...(wire.isolation ? { isolation: wire.isolation } : {}),
    ...(wire.taskRunId ? { taskRunId: wire.taskRunId } : {}),
    ...(wire.continuesRunId ? { continuesRunId: wire.continuesRunId } : {}),
    close: async (origin?: KillOrigin) => {
      if (wire.sessionId) {
        await invoke("cmd_terminal_kill", {
          sessionId: wire.sessionId,
          ...(origin ? { origin } : {}),
        }).catch(() => {});
      }
      if (isWindowStateHubActive()) {
        await syncTerminalSlot({ kind: "release", key: wire.key }).catch(() => {});
      }
    },
  };
}

/** Capacity belongs to the app, including starts and closes still in flight. */
export function createSessionRegistry(options: { syncWithHub?: boolean } = {}) {
  const syncWithHub = options.syncWithHub === true;
  const records = new Map<string, TerminalSessionRecord>();
  const remoteRecords = new Map<string, TerminalSessionRecord>();
  const store = writable<TerminalSessionRecord[]>([]);
  const publish = () => {
    const merged = new Map<string, TerminalSessionRecord>();
    for (const [key, rec] of remoteRecords) {
      merged.set(key, rec);
    }
    for (const [key, rec] of records) {
      merged.set(key, rec);
    }
    store.set([...merged.values()]);
  };

  const applyHubSessions = (entries: readonly TerminalSessionWire[]) => {
    remoteRecords.clear();
    for (const entry of entries) {
      if (!records.has(entry.key)) {
        remoteRecords.set(entry.key, fromWireRecord(entry));
      }
    }
    publish();
  };

  if (syncWithHub) {
    onWindowStateHydrate((snapshot) => {
      applyHubSessions(snapshot.terminalSessions ?? []);
    });
    onWindowStateDelta((delta) => {
      if (delta.terminalSessions !== undefined) {
        applyHubSessions(delta.terminalSessions);
      }
    });
  }

  return {
    subscribe: store.subscribe,
    reserve(record: TerminalSessionRecord) {
      if (records.has(record.key)) throw new Error("This terminal already owns a session slot");
      const limit = currentSessionLimit();
      const total = records.size + remoteRecords.size;
      if (total >= limit) throw new SessionCapacityError(limit);
      const slot = admit(record);
      if (syncWithHub && isWindowStateHubActive()) {
        void syncTerminalSlot({ kind: "reserve", record: toWireRecord(record) }).catch(() => {});
      }
      return slot;
    },
    /**
     * Atomically reserves a terminal slot through Rust's `WindowStateHub` when
     * running in Tauri, ensuring concurrent multi-window reservations never
     * exceed the global limit. Falls back to synchronous `reserve()` outside Tauri.
     */
    async reserveAsync(record: TerminalSessionRecord) {
      if (!syncWithHub || !isWindowStateHubActive()) {
        return this.reserve(record);
      }
      if (records.has(record.key)) throw new Error("This terminal already owns a session slot");
      const response = await syncTerminalSlot({
        kind: "reserve",
        record: toWireRecord(record),
      });
      if (response) {
        if (response.status === "capacityExceeded") {
          throw new SessionCapacityError(response.limit);
        }
        if (response.status === "alreadyReserved") {
          throw new Error("This terminal already owns a session slot");
        }
      }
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
      const slot = admit(record);
      if (syncWithHub && isWindowStateHubActive()) {
        void syncTerminalSlot({ kind: "adopt", record: toWireRecord(record) }).catch(() => {});
      }
      return slot;
    },
  };
  function admit(record: TerminalSessionRecord) {
    remoteRecords.delete(record.key);
    records.set(record.key, record);
    publish();
    let released = false;
    return {
      current(): TerminalSessionRecord | undefined {
        return released ? undefined : (records.get(record.key) ?? record);
      },
      update(status: string) {
        if (released) return;
        const current = records.get(record.key) ?? record;
        if (current.status === status) return;
        records.set(record.key, { ...current, status });
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({ kind: "update", key: record.key, patch: { status } }).catch(() => {});
        }
      },
      retitle(title: string | undefined) {
        if (released) return;
        const cleaned = typeof title === "string" ? cleanTabName(title, 256) : "";
        const normalized = cleaned || undefined;
        const current = records.get(record.key) ?? record;
        if (current.title === normalized) return;
        records.set(record.key, { ...current, title: normalized });
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({
            kind: "update",
            key: record.key,
            patch: { title: normalized ?? null },
          }).catch(() => {});
        }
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
        records.set(record.key, {
          ...current,
          isActive: nextActive,
          splitSlot: nextSplitSlot,
          attention: nextAttention,
        });
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({
            kind: "update",
            key: record.key,
            patch: {
              isActive: nextActive,
              splitSlot: nextSplitSlot,
              attention: nextAttention,
            },
          }).catch(() => {});
        }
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
        records.set(record.key, isolation ? { ...rest, isolation } : rest);
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({
            kind: "update",
            key: record.key,
            patch: { isolation },
          }).catch(() => {});
        }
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
          if (key !== record.key && other.sessionId === sessionId) records.delete(key);
        }
        records.set(record.key, { ...current, sessionId });
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({
            kind: "update",
            key: record.key,
            patch: { sessionId },
          }).catch(() => {});
        }
      },
      release() {
        if (released) return;
        released = true;
        records.delete(record.key);
        publish();
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({ kind: "release", key: record.key }).catch(() => {});
        }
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
        const slot = admit(next);
        if (syncWithHub && isWindowStateHubActive()) {
          void syncTerminalSlot({
            kind: "handOver",
            oldKey: record.key,
            next: toWireRecord(next),
          }).catch(() => {});
        }
        return slot;
      },
    };
  }
}
export const terminalSessions = createSessionRegistry({ syncWithHub: true });
