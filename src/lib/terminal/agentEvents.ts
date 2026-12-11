import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { writable } from "svelte/store";
import { isTauri } from "../platform";
import { isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import type { EventListen } from "./ptyBus";

/** Emitted by `instance::Request::AgentSessionMeta` when `SessionStart` reports session metadata. */
export interface TerminalAgentMetaPayload {
  id: string;
  agent: string;
  conversation_id: string;
  artifact_dir: string | null;
}

/** Emitted when a parent agent session spawns a scoped child PTY (`gitpulse_terminal_spawn`). */
export interface TerminalChildSpawnedPayload {
  id: string;
  parent_session_id: string;
  repo_path: string;
  cwd: string;
  shell: string;
  launcher: string;
  title: string | null;
  /** Omitted by the host when the child has no alias, never `null`. */
  name?: string;
  labels?: Record<string, string>;
  split: boolean;
  /** Which of its parent's split-grid entries this child took; the view sends the highest it has laid out with its next grid report. */
  split_grid_seq?: number;
}

/** Emitted when a live agent session requests opening a repository file in a split pane. */
export interface TerminalOpenFileRequestPayload {
  caller_session_id: string;
  repo_path: string;
  path: string;
  line: number | null;
  column: number | null;
}

/** Emitted when a parent agent session closes a scoped child PTY (`gitpulse_terminal_close`). */
export interface TerminalChildClosedPayload {
  id: string;
  parent_session_id: string;
  repo_path: string;
}

/** Emitted when a `PostToolUse` hook inside a GitPulse PTY modifies a repo file or plan artifact. */
export interface TerminalAgentTouchedFilePayload {
  id: string;
  repo_path: string;
  path: string;
  artifact: boolean;
}

export type SupervisionEventKind =
  | "spawn"
  | "command"
  | "command_result"
  | "exit"
  | "close";

export type TerminalSupervisionEventKind = SupervisionEventKind;

export interface SupervisionGateVerdict {
  decision: string;
  checked: boolean;
  notice?: string;
}

export type TerminalSupervisionGateVerdict = SupervisionGateVerdict;

/** Emitted by `OrchestrationAuditBroker` on `terminal-supervision-event` and replayed by `cmd_terminal_supervision_replay`. */
export interface SupervisionEvent {
  seq: number;
  ts_ms: number;
  kind: SupervisionEventKind;
  repo_path: string;
  parent_session_id: string;
  child_session_id: string;
  launcher: string;
  title?: string;
  child_alias?: string;
  cwd?: string;
  command?: string;
  origin?: string;
  gate_verdict?: SupervisionGateVerdict;
  duration_ms?: number;
  exit_code?: number;
  outcome: string;
}

export type TerminalSupervisionEventPayload = SupervisionEvent;

export interface PanelEventHandlers {
  onChildSpawned?: (payload: TerminalChildSpawnedPayload) => void;
  onChildClosed?: (payload: TerminalChildClosedPayload) => void;
  onOpenFile?: (payload: TerminalOpenFileRequestPayload) => void;
  onTouchedFile?: (payload: TerminalAgentTouchedFilePayload) => void;
  onSupervisionEvent?: (payload: TerminalSupervisionEventPayload) => void;
}

export const MAX_CACHED_AGENT_META = 64;

function validAgentMeta(raw: unknown): TerminalAgentMetaPayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.id !== "string" ||
    !r.id ||
    typeof r.agent !== "string" ||
    typeof r.conversation_id !== "string" ||
    !r.conversation_id
  ) {
    return null;
  }
  return {
    id: r.id,
    agent: r.agent,
    conversation_id: r.conversation_id,
    artifact_dir: typeof r.artifact_dir === "string" && r.artifact_dir.length > 0 ? r.artifact_dir : null,
  };
}

function validChildSpawned(raw: unknown): TerminalChildSpawnedPayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.id !== "string" ||
    !r.id ||
    typeof r.parent_session_id !== "string" ||
    !r.parent_session_id ||
    typeof r.repo_path !== "string" ||
    !r.repo_path
  ) {
    return null;
  }
  let labels: Record<string, string> | undefined;
  if (r.labels && typeof r.labels === "object" && !Array.isArray(r.labels)) {
    const clean: Record<string, string> = {};
    for (const [k, v] of Object.entries(r.labels as Record<string, unknown>)) {
      if (typeof v === "string") clean[k] = v;
    }
    if (Object.keys(clean).length > 0) labels = clean;
  }
  return {
    id: r.id,
    parent_session_id: r.parent_session_id,
    repo_path: r.repo_path,
    cwd: typeof r.cwd === "string" ? r.cwd : r.repo_path,
    shell: typeof r.shell === "string" ? r.shell : "",
    launcher: typeof r.launcher === "string" && r.launcher ? r.launcher : "shell",
    title: typeof r.title === "string" && r.title.length > 0 ? r.title : null,
    ...(typeof r.name === "string" && r.name ? { name: r.name } : {}),
    ...(labels ? { labels } : {}),
    split: Boolean(r.split),
    ...(typeof r.split_grid_seq === "number" && Number.isSafeInteger(r.split_grid_seq) && r.split_grid_seq > 0
      ? { split_grid_seq: r.split_grid_seq }
      : {}),
  };
}

function validChildClosed(raw: unknown): TerminalChildClosedPayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.id !== "string" ||
    !r.id ||
    typeof r.parent_session_id !== "string" ||
    !r.parent_session_id ||
    typeof r.repo_path !== "string" ||
    !r.repo_path
  ) {
    return null;
  }
  return {
    id: r.id,
    parent_session_id: r.parent_session_id,
    repo_path: r.repo_path,
  };
}

function validOpenFileRequest(raw: unknown): TerminalOpenFileRequestPayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.caller_session_id !== "string" ||
    !r.caller_session_id ||
    typeof r.repo_path !== "string" ||
    !r.repo_path ||
    typeof r.path !== "string" ||
    !r.path
  ) {
    return null;
  }
  return {
    caller_session_id: r.caller_session_id,
    repo_path: r.repo_path,
    path: r.path,
    line: typeof r.line === "number" && Number.isInteger(r.line) && r.line > 0 ? r.line : null,
    column: typeof r.column === "number" && Number.isInteger(r.column) && r.column > 0 ? r.column : null,
  };
}

function validRelativePath(raw: string): boolean {
  if (!raw || raw.length > 4096 || raw.includes("\0")) return false;
  if (raw.startsWith("/") || raw.startsWith("\\") || /^[A-Za-z]:/.test(raw)) return false;
  const parts = raw.split(/[\\/]/);
  return parts.length > 0 && parts.every((seg) => seg.length > 0 && seg !== "." && seg !== "..");
}

function validTouchedFile(raw: unknown): TerminalAgentTouchedFilePayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.id !== "string" ||
    !r.id ||
    typeof r.repo_path !== "string" ||
    !r.repo_path.startsWith("/") ||
    typeof r.path !== "string" ||
    !validRelativePath(r.path) ||
    typeof r.artifact !== "boolean"
  ) {
    return null;
  }
  return {
    id: r.id,
    repo_path: r.repo_path,
    path: r.path,
    artifact: r.artifact,
  };
}

const VALID_SUPERVISION_KINDS = new Set<TerminalSupervisionEventKind>([
  "spawn",
  "command",
  "command_result",
  "exit",
  "close",
]);

export function validSupervisionEvent(raw: unknown): TerminalSupervisionEventPayload | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (
    typeof r.kind !== "string" ||
    !VALID_SUPERVISION_KINDS.has(r.kind as TerminalSupervisionEventKind) ||
    typeof r.repo_path !== "string" ||
    !r.repo_path ||
    typeof r.parent_session_id !== "string" ||
    !r.parent_session_id ||
    typeof r.child_session_id !== "string" ||
    !r.child_session_id
  ) {
    return null;
  }
  let gateVerdict: SupervisionGateVerdict | undefined;
  if (r.gate_verdict && typeof r.gate_verdict === "object") {
    const gv = r.gate_verdict as Record<string, unknown>;
    if (typeof gv.decision === "string" && typeof gv.checked === "boolean") {
      gateVerdict = {
        decision: gv.decision,
        checked: gv.checked,
        ...(typeof gv.notice === "string" && gv.notice.length > 0 ? { notice: gv.notice } : {}),
      };
    }
  }
  return {
    seq: typeof r.seq === "number" && Number.isFinite(r.seq) && r.seq >= 0 ? Math.floor(r.seq) : 0,
    ts_ms: typeof r.ts_ms === "number" && Number.isFinite(r.ts_ms) && r.ts_ms >= 0 ? Math.floor(r.ts_ms) : 0,
    kind: r.kind as SupervisionEventKind,
    repo_path: r.repo_path,
    parent_session_id: r.parent_session_id,
    child_session_id: r.child_session_id,
    launcher: typeof r.launcher === "string" && r.launcher ? r.launcher : "shell",
    ...(typeof r.title === "string" && r.title.length > 0 ? { title: r.title } : {}),
    ...(typeof r.child_alias === "string" && r.child_alias.length > 0 ? { child_alias: r.child_alias } : {}),
    ...(typeof r.cwd === "string" && r.cwd.length > 0 ? { cwd: r.cwd } : {}),
    ...(typeof r.command === "string" && r.command.length > 0 ? { command: r.command } : {}),
    ...(typeof r.origin === "string" && r.origin.length > 0 ? { origin: r.origin } : {}),
    ...(gateVerdict ? { gate_verdict: gateVerdict } : {}),
    ...(typeof r.duration_ms === "number" && Number.isFinite(r.duration_ms) ? { duration_ms: Math.floor(r.duration_ms) } : {}),
    ...(typeof r.exit_code === "number" && Number.isInteger(r.exit_code) ? { exit_code: r.exit_code } : {}),
    outcome: typeof r.outcome === "string" && r.outcome ? r.outcome : "ok",
  };
}

/**
 * Shared O(1) Tauri event router for terminal agent metadata and scoped child
 * terminal orchestration events. Buffers up to `MAX_CACHED_AGENT_META` early
 * `terminal-agent-meta` payloads so a fast `SessionStart` hook is never lost
 * while a session's `spawn` IPC is still returning.
 */
export function createAgentEventBus(listenFn: EventListen) {
  const metaSubscribers = new Map<string, Set<(payload: TerminalAgentMetaPayload) => void>>();
  const cachedMeta = new Map<string, TerminalAgentMetaPayload>();
  const panelSubscribers = new Set<PanelEventHandlers>();
  let unlisteners: Array<() => void> = [];
  let attaching: Promise<void> | null = null;

  const wanted = () => metaSubscribers.size > 0 || panelSubscribers.size > 0;

  function cacheMeta(payload: TerminalAgentMetaPayload) {
    if (cachedMeta.has(payload.id)) cachedMeta.delete(payload.id);
    while (cachedMeta.size >= MAX_CACHED_AGENT_META) {
      const oldest = cachedMeta.keys().next();
      if (oldest.done) break;
      cachedMeta.delete(oldest.value);
    }
    cachedMeta.set(payload.id, payload);
  }

  function ensureAttached(): void {
    if (unlisteners.length > 0 || attaching || !wanted()) return;
    const register = (p: Promise<() => void>) =>
      p.then(
        (release) => {
          if (!wanted()) {
            try {
              release();
            } catch {
              /* ignore dead unlisten */
            }
          } else {
            unlisteners.push(release);
          }
        },
        () => {
          /* ignore unavailable Tauri event listener */
        },
      );
    attaching = Promise.all([
      register(
        listenFn<unknown>("terminal-agent-meta", (event) => {
          const parsed = validAgentMeta(event.payload);
          if (!parsed) return;
          cacheMeta(parsed);
          const set = metaSubscribers.get(parsed.id);
          if (set) for (const fn of set) fn(parsed);
        }),
      ),
      register(
        listenFn<unknown>("terminal-child-spawned", (event) => {
          const parsed = validChildSpawned(event.payload);
          if (!parsed) return;
          for (const sub of panelSubscribers) sub.onChildSpawned?.(parsed);
        }),
      ),
      register(
        listenFn<unknown>("terminal-child-closed", (event) => {
          const parsed = validChildClosed(event.payload);
          if (!parsed) return;
          for (const sub of panelSubscribers) sub.onChildClosed?.(parsed);
        }),
      ),
      register(
        listenFn<unknown>("terminal-open-file-request", (event) => {
          const parsed = validOpenFileRequest(event.payload);
          if (!parsed) return;
          for (const sub of panelSubscribers) sub.onOpenFile?.(parsed);
        }),
      ),
      register(
        listenFn<unknown>("terminal-agent-touched-file", (event) => {
          const parsed = validTouchedFile(event.payload);
          if (!parsed) return;
          for (const sub of panelSubscribers) sub.onTouchedFile?.(parsed);
        }),
      ),
      register(
        listenFn<unknown>("terminal-supervision-event", (event) => {
          const parsed = validSupervisionEvent(event.payload);
          if (!parsed) return;
          for (const sub of panelSubscribers) sub.onSupervisionEvent?.(parsed);
        }),
      ),
    ])
      .then(() => undefined)
      .finally(() => {
        attaching = null;
      });
  }

  function maybeDetach(): void {
    if (wanted()) return;
    const active = unlisteners;
    unlisteners = [];
    for (const release of active) {
      try {
        release();
      } catch {
        /* ignore dead unlisten */
      }
    }
  }

  return {
    subscribeAgentMeta(
      terminalId: string,
      handler: (payload: TerminalAgentMetaPayload) => void,
    ): () => void {
      let set = metaSubscribers.get(terminalId);
      if (!set) {
        set = new Set();
        metaSubscribers.set(terminalId, set);
      }
      set.add(handler);
      ensureAttached();
      const cached = cachedMeta.get(terminalId);
      if (cached) queueMicrotask(() => {
        if (metaSubscribers.get(terminalId)?.has(handler)) handler(cached);
      });
      return () => {
        const current = metaSubscribers.get(terminalId);
        if (current) {
          current.delete(handler);
          if (current.size === 0) metaSubscribers.delete(terminalId);
        }
        maybeDetach();
      };
    },
    forgetAgentMeta(terminalId: string): void {
      cachedMeta.delete(terminalId);
    },
    /**
     * A file an agent outside the terminal changed (a Mavi thread), routed
     * like the native hook's event: open file panes showing it reload, and
     * Follow agent may show it. Validated exactly as a native event is; an
     * id that names no terminal tab is fine, the panels match by repository.
     */
    dispatchTouchedFile(raw: TerminalAgentTouchedFilePayload): boolean {
      const parsed = validTouchedFile(raw);
      if (!parsed) return false;
      for (const sub of panelSubscribers) sub.onTouchedFile?.(parsed);
      return true;
    },
    subscribePanelEvents(handlers: PanelEventHandlers): () => void {
      panelSubscribers.add(handlers);
      ensureAttached();
      return () => {
        panelSubscribers.delete(handlers);
        maybeDetach();
      };
    },
  };
}

export const agentEvents = createAgentEventBus((event, handler) =>
  isTauri() ? listen(event, handler) : Promise.resolve(() => {}),
);

const MAX_PENDING_CHILD_SPAWNS = 32;

/**
 * Boot-level queue of `terminal-child-spawned` events received before a repo's
 * `TerminalPanel` has mounted, consumed once when that panel mounts.
 */
export const pendingChildSpawns = writable<TerminalChildSpawnedPayload[]>([]);

export function consumePendingChildSpawns(
  repoPath: string,
  options: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() },
): TerminalChildSpawnedPayload[] {
  let matched: TerminalChildSpawnedPayload[] = [];
  pendingChildSpawns.update((list) => {
    const keep: TerminalChildSpawnedPayload[] = [];
    for (const item of list) {
      if (sameRepo(item.repo_path, repoPath, options)) matched.push(item);
      else keep.push(item);
    }
    return keep;
  });
  return matched;
}

export function resetPendingChildSpawnsForTests(): void {
  pendingChildSpawns.set([]);
}

/** Subscribes at boot so child spawns occurring before dock mount are buffered. */
export async function installChildSpawnListener(
  listenFn: EventListen = (event, handler) => (isTauri() ? listen(event, handler) : Promise.resolve(() => {})),
): Promise<UnlistenFn> {
  const unSpawn = await listenFn<unknown>("terminal-child-spawned", (event) => {
    const parsed = validChildSpawned(event.payload);
    if (!parsed) return;
    pendingChildSpawns.update((list) => {
      const next = [...list.filter((item) => item.id !== parsed.id), parsed];
      return next.slice(-MAX_PENDING_CHILD_SPAWNS);
    });
  });
  const unClose = await listenFn<unknown>("terminal-child-closed", (event) => {
    const parsed = validChildClosed(event.payload);
    if (!parsed) return;
    pendingChildSpawns.update((list) => list.filter((item) => item.id !== parsed.id));
  });
  return () => {
    unSpawn();
    unClose();
  };
}
