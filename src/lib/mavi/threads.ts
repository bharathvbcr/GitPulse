// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Thread records: what the page remembers about a Mavi thread across
 * launches, and the status a thread shows in the rail.
 *
 * A record outlives the agent process. The host's session ends with the app
 * (or when stopped); the record keeps the conversation id, so the thread can
 * be resumed with `--resume`. The timeline itself is not persisted: it is the
 * agent's view of the person's files, and Claude Code keeps the real
 * transcript. A resumed thread says so instead of pretending to remember.
 */
import { isEffortLevel, isPermissionMode, type EffortLevel } from "../terminal/agentDefaults";
import type {
  MaviBackend,
  MaviCapabilities,
  MaviPhase,
  MaviSummary,
  MaviTarget,
  ThreadState,
  ThreadWorkSummary,
  TimelineItem,
} from "./types";

export const THREADS_STORAGE_KEY = "gitpulse.mavi.threads.v1";
export const MAX_THREAD_RECORDS = 500;
/** How many of them keep their work summary, the one long field: page storage is small. */
const MAX_STORED_SUMMARIES = 60;

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const EXTERNAL_SESSION_ID_RE = /^[0-9a-zA-Z._:@/-]{6,160}$/;

function parseConversationId(value: unknown, backend: MaviBackend | undefined): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (UUID_RE.test(trimmed)) return trimmed;
  // Other agents may name a conversation by something that is not a UUID; Claude Code conversations are always canonical UUIDs.
  if (backend && backend !== "claude" && EXTERNAL_SESSION_ID_RE.test(trimmed)) {
    return trimmed;
  }
  return null;
}

export interface ThreadRecord {
  /** Stable across resumes; the host's session id changes on each start. */
  readonly key: string;
  sessionId: string | null;
  title: string;
  /** Where it runs, as the host answered its last start. */
  target: MaviTarget;
  mode: string;
  model: string | null;
  /** The reasoning effort it starts with; absent for the agent's own default. */
  effort?: EffortLevel;
  conversationId: string | null;
  readonly createdAt: number;
  lastActivityAt: number;
  /** When the person last had this thread open. */
  seenAt: number;
  /**
   * When the conversation was moved to a terminal tab ("Continue in
   * terminal"). While set, Mavi does not start an agent for it on its own:
   * the conversation belongs to the terminal until it is brought back.
   */
  movedToTerminalAt: number | null;
  workSummary?: ThreadWorkSummary | null;
  /** Which agent runs it. Absent on records from before there was a choice: Claude Code ({@link backendOf}). */
  readonly backend?: MaviBackend;
  /** The custom launcher profile an ACP thread runs; sent again on every start. */
  readonly launcherId?: string | null;
  /** The Mac sign-in account picked for an ssh thread; sent again on every start. */
  signinAccount?: string;
  /** The thread that delegated this one, and the host's id for that delegation. */
  readonly parentKey?: string | null;
  readonly delegationId?: string | null;
  /** The other side of "Continue with another agent": where this came from, and where it went on. */
  readonly handedOffFrom?: string | null;
  handedOffTo?: string | null;
  /** Last reported runtime capabilities for this thread's backend (used to remember ACP resume support after stop). */
  capabilities?: MaviCapabilities;
}

/** The agent a record's thread runs. */
export function backendOf(record: Pick<ThreadRecord, "backend">): MaviBackend {
  return record.backend ?? "claude";
}

/**
 * The provider fields worth storing. `null` for a backend this build does not
 * know: resuming such a thread as Claude Code would be a different agent.
 */
function parseProvider(r: Record<string, unknown>): Pick<ThreadRecord, "backend" | "launcherId"> | null {
  if (r.backend === undefined || r.backend === null || r.backend === "claude") return {};
  if (r.backend === "codex" || r.backend === "manvi") return { backend: r.backend };
  if (r.backend === "acp") {
    return { backend: "acp", launcherId: typeof r.launcherId === "string" && r.launcherId ? r.launcherId.slice(0, 64) : null };
  }
  return null;
}

/** Links to other threads; a missing one is simply absent, as on older records. */
function parseLinks(r: Record<string, unknown>): Partial<ThreadRecord> {
  const out: Record<string, string> = {};
  for (const field of ["parentKey", "delegationId", "handedOffFrom", "handedOffTo"] as const) {
    const value = r[field];
    if (typeof value === "string" && value && value.length <= 200) out[field] = value;
  }
  return out;
}

function parseCapabilities(value: unknown): MaviCapabilities | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const c = value as Record<string, unknown>;
  if (
    typeof c.attachments !== "boolean" ||
    typeof c.image_attachments !== "boolean" ||
    typeof c.live_mode !== "boolean" ||
    typeof c.live_model !== "boolean" ||
    typeof c.resume !== "boolean"
  ) {
    return undefined;
  }
  const parseList = (list: unknown): string[] | undefined =>
    Array.isArray(list)
      ? list
          .filter((item): item is string => typeof item === "string" && item.trim().length > 0)
          .slice(0, 64)
          .map((item) => item.slice(0, 160))
      : undefined;
  const available_models = parseList(c.available_models);
  const available_modes = parseList(c.available_modes);
  return {
    attachments: c.attachments,
    image_attachments: c.image_attachments,
    live_mode: c.live_mode,
    live_model: c.live_model,
    resume: c.resume,
    ...(available_models && available_models.length > 0 ? { available_models } : {}),
    ...(available_modes && available_modes.length > 0 ? { available_modes } : {}),
  };
}

function parseWorkSummary(value: unknown): ThreadWorkSummary | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const s = value as Record<string, unknown>;
  if (typeof s.text !== "string" || !s.text.trim()) return undefined;
  if (typeof s.model !== "string" || typeof s.engine !== "string") return undefined;
  const warnings = Array.isArray(s.warnings)
    ? s.warnings
        .filter((w): w is string => typeof w === "string" && w.trim().length > 0)
        .slice(0, 4)
        .map((w) => w.slice(0, 500))
    : [];
  return {
    text: s.text.slice(0, 8000),
    model: s.model.slice(0, 200),
    engine: s.engine.slice(0, 40),
    createdAt: typeof s.createdAt === "number" && Number.isFinite(s.createdAt) ? s.createdAt : 0,
    ...(typeof s.truncated === "boolean" ? { truncated: s.truncated } : {}),
    ...(warnings.length > 0 ? { warnings } : {}),
  };
}

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function isTarget(value: unknown): value is MaviTarget {
  if (!value || typeof value !== "object") return false;
  const t = value as Record<string, unknown>;
  if (t.kind === "local") return typeof t.root === "string" && t.root.length > 0;
  if (t.kind === "ssh") {
    return (
      typeof t.host === "string" &&
      typeof t.dir === "string" &&
      (t.runner_id === undefined || t.runner_id === null || typeof t.runner_id === "string")
    );
  }
  return false;
}

/** Field-wise defensive parse: an unusable record is dropped, not repaired. */
export function readThreadRecords(storage: StorageLike | null): ThreadRecord[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(THREADS_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const out: ThreadRecord[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== "object") continue;
      const r = item as Record<string, unknown>;
      if (typeof r.key !== "string" || !isTarget(r.target)) continue;
      const provider = parseProvider(r);
      if (!provider) continue;
      const workSummary = parseWorkSummary(r.workSummary);
      const capabilities = parseCapabilities(r.capabilities);
      out.push({
        key: r.key,
        // Kept so a reloaded page reattaches to an agent that is still running;
        // `MaviStore.init` drops it when the host no longer has that session
        // (it never survives an app relaunch).
        sessionId: typeof r.sessionId === "string" && r.sessionId.startsWith("mavi-") ? r.sessionId : null,
        title: typeof r.title === "string" ? r.title.slice(0, 200) : "Untitled thread",
        target: r.target,
        mode: typeof r.mode === "string" && isPermissionMode(r.mode) ? r.mode : "ask",
        model: typeof r.model === "string" ? r.model : null,
        ...(isEffortLevel(r.effort) ? { effort: r.effort } : {}),
        conversationId: parseConversationId(r.conversationId, provider.backend),
        createdAt: typeof r.createdAt === "number" ? r.createdAt : 0,
        lastActivityAt: typeof r.lastActivityAt === "number" ? r.lastActivityAt : 0,
        seenAt: typeof r.seenAt === "number" ? r.seenAt : 0,
        movedToTerminalAt: typeof r.movedToTerminalAt === "number" ? r.movedToTerminalAt : null,
        ...(workSummary ? { workSummary } : {}),
        ...(capabilities ? { capabilities } : {}),
        ...provider,
        ...(r.target.kind === "ssh" && typeof r.signinAccount === "string" && r.signinAccount
          ? { signinAccount: r.signinAccount.slice(0, 64) }
          : {}),
        ...parseLinks(r),
      });
      if (out.length >= MAX_THREAD_RECORDS) break;
    }
    return out;
  } catch {
    return [];
  }
}

/**
 * The records worth keeping, newest first. A thread and the threads it
 * delegated are kept or dropped together, dated by the newest of them: a
 * parent that is kept never loses its children to the bound, and children do
 * not push out the parent that explains them. Only a family larger than the
 * whole bound is trimmed, oldest children first.
 */
export function boundedRecords(records: readonly ThreadRecord[], max = MAX_THREAD_RECORDS): ThreadRecord[] {
  if (records.length <= max) return [...records].sort((a, b) => b.lastActivityAt - a.lastActivityAt);
  const keys = new Set(records.map((r) => r.key));
  const families = new Map<string, ThreadRecord[]>();
  for (const record of records) {
    // Delegation is one level deep, so the parent is the family's root.
    const root = record.parentKey && keys.has(record.parentKey) ? record.parentKey : record.key;
    const family = families.get(root) ?? [];
    family.push(record);
    families.set(root, family);
  }
  const newest = (family: readonly ThreadRecord[]) => Math.max(...family.map((r) => r.lastActivityAt));
  const kept: ThreadRecord[] = [];
  for (const [root, family] of [...families].sort((a, b) => newest(b[1]) - newest(a[1]))) {
    const room = max - kept.length;
    if (room <= 0) break;
    if (family.length <= room) kept.push(...family);
    else if (kept.length === 0) {
      const ordered = [...family].sort((a, b) => Number(b.key === root) - Number(a.key === root) || b.lastActivityAt - a.lastActivityAt);
      kept.push(...ordered.slice(0, max));
    }
  }
  return kept.sort((a, b) => b.lastActivityAt - a.lastActivityAt);
}

export function writeThreadRecords(storage: StorageLike | null, records: readonly ThreadRecord[]): void {
  if (!storage) return;
  try {
    const kept = boundedRecords(records).map((record, i) =>
      i < MAX_STORED_SUMMARIES ? record : { ...record, workSummary: undefined },
    );
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify(kept));
  } catch {
    /* storage full or disabled: the rail still works for this run */
  }
}

/** A short title from the first message. */
export function titleFrom(text: string): string {
  const line = text.split("\n").map((l) => l.trim()).find(Boolean) ?? "";
  const clean = line.replace(/\s+/g, " ");
  return clean.length > 64 ? `${clean.slice(0, 63)}…` : clean || "Untitled thread";
}

export function targetLabel(target: MaviTarget): string {
  if (target.kind === "ssh") return `${target.host}:${target.dir}`;
  const parts = target.root.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? target.root;
}

/**
 * What the rail shows for a thread, most urgent first. One status per thread;
 * the order is the order a person should attend to them.
 */
export type ThreadStatus =
  | "needs_you"
  | "working"
  | "failed"
  | "review"
  | "done"
  | "idle"
  | "background"
  | "not_running";

export const STATUS_PRIORITY: readonly ThreadStatus[] = [
  "needs_you",
  "working",
  "failed",
  "review",
  "done",
  "background",
  "idle",
  "not_running",
];

export const STATUS_LABEL: Record<ThreadStatus, string> = {
  needs_you: "Needs you",
  working: "Working",
  failed: "Failed",
  review: "Ready for review",
  done: "Done",
  background: "Background task",
  idle: "Idle",
  not_running: "Not running",
};

export function threadStatus(
  record: Pick<ThreadRecord, "seenAt">,
  summary: Pick<MaviSummary, "phase" | "last_activity_ms" | "background_tasks" | "exit_ok"> &
    Partial<Pick<MaviSummary, "last_turn">> | null,
  state: Pick<ThreadState, "items"> | null,
  open: boolean,
  /** Terminal tabs the thread's agent started that wait on the person. */
  waitingChildren = 0,
): ThreadStatus {
  if (waitingChildren > 0) return "needs_you";
  if (!summary) return "not_running";
  const phase: MaviPhase = summary.phase;
  if (phase === "approval" || phase === "disconnected") return "needs_you";
  if (phase === "working") return "working";
  const unseen = !open && summary.last_activity_ms > record.seenAt;
  if (phase === "ended") {
    return !summary.exit_ok && unseen ? "failed" : "not_running";
  }
  let lastEnd: TimelineItem | undefined;
  if (state) {
    // Backward by index: copying the proxied list would subscribe to all of it.
    for (let i = state.items.length - 1; i >= 0; i--) {
      if (state.items[i]!.kind === "turn_end") {
        lastEnd = state.items[i];
        break;
      }
    }
  }
  if (unseen && lastEnd && lastEnd.kind === "turn_end") {
    if (!lastEnd.ok && !lastEnd.interrupted) return "failed";
    if (lastEnd.summary?.category === "review_ready" || lastEnd.summary?.needsAction) return "review";
    return "done";
  }
  // A thread no page has replayed this run: the host's own account of the turn.
  if (unseen && !lastEnd && summary.last_turn === "failed") return "failed";
  if (unseen && phase === "idle") return "done";
  if (summary.background_tasks > 0) return "background";
  return "idle";
}

/** Status tone for the dot. */
export function statusTone(status: ThreadStatus): "warn" | "accent" | "danger" | "ok" | "muted" {
  switch (status) {
    case "needs_you":
      return "warn";
    case "working":
    case "background":
      return "accent";
    case "failed":
      return "danger";
    case "review":
    case "done":
      return "ok";
    default:
      return "muted";
  }
}
