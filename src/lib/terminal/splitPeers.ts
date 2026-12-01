/**
 * Split peers: tells the backend which terminal sessions share a split group, so the agents in
 * those panes can find each other on the A2A bus (`waylode_agent_peers split="mine"`,
 * `waylode_agent_send to_peer="split:mine"`), and counts the agents a group can reach for its chip.
 *
 * The backend keeps only sessions this app holds for the repository
 * (`cmd_terminal_publish_split_groups`); this side only shapes and paces what it sends.
 */
import { invoke as defaultInvoke } from "../ipc/invoke";
import type { ReconciledPeer } from "../agents/inboxTypes";
import { leafPaneIds, type SplitGroup } from "./splitTree";

/** One group as the backend takes it: backend session ids in pane order. */
export interface SplitPublishGroup {
  groupId: string;
  members: string[];
}

/** Everything one panel publishes. */
export interface SplitPublish {
  sessions: string[];
  groups: SplitPublishGroup[];
}

/** The ids the backend accepts (`split_groups::is_plain_id`). */
const PLAIN_ID = /^[A-Za-z0-9._:@-]{1,128}$/;

export function isPlainId(value: string | null | undefined): value is string {
  return typeof value === "string" && PLAIN_ID.test(value);
}

/**
 * The panel's sessions and its groups of two or more panes that have backend sessions. A pane
 * still waiting for its session is left out until it has one.
 */
export function splitPublishPayload(
  groups: readonly SplitGroup[],
  backendIdByTab: Readonly<Record<string, string | undefined>>,
): SplitPublish {
  const sessions: string[] = [];
  const seen = new Set<string>();
  for (const id of Object.values(backendIdByTab)) {
    if (isPlainId(id) && !seen.has(id)) {
      seen.add(id);
      sessions.push(id);
    }
  }
  const out: SplitPublishGroup[] = [];
  for (const group of groups) {
    if (!isPlainId(group.id)) continue;
    const members: string[] = [];
    for (const paneId of leafPaneIds(group.tree)) {
      const backend = backendIdByTab[paneId];
      if (isPlainId(backend) && !members.includes(backend)) members.push(backend);
    }
    if (members.length >= 2) out.push({ groupId: group.id, members });
  }
  return { sessions, groups: out };
}

/** A stable key for one repository's panel (FNV-1a of its path), so a reload replaces its entry. */
export function panelKeyFor(repoPath: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < repoPath.length; i += 1) {
    hash ^= repoPath.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `panel-${hash.toString(16).padStart(8, "0")}`;
}

/** A peer as the chip counts it. */
export type CountedPeer = Pick<ReconciledPeer, "terminal_session_id"> & { liveness?: string };

/** How many live registered agents each published group's panes hold, by group id. */
export function reachableAgentsByGroup(
  groups: readonly SplitPublishGroup[],
  peers: readonly CountedPeer[],
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const group of groups) {
    const members = new Set(group.members);
    counts[group.groupId] = peers.filter(
      (peer) => peer.liveness === "live" && !!peer.terminal_session_id && members.has(peer.terminal_session_id),
    ).length;
  }
  return counts;
}

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

/** Paces publishes: the latest payload wins, identical ones are not resent, a failure is retried on the next change. */
export function createSplitPublisher(opts: {
  repoPath: string;
  invoke?: Invoke;
  delayMs?: number;
  onError?: (error: unknown) => void;
}) {
  const invoke: Invoke = opts.invoke ?? (defaultInvoke as Invoke);
  const delay = opts.delayMs ?? 250;
  const panelKey = panelKeyFor(opts.repoPath);
  let timer: ReturnType<typeof setTimeout> | null = null;
  let pending: SplitPublish | null = null;
  let lastSent: string | null = null;
  let disposed = false;

  const send = (payload: SplitPublish) => {
    const key = JSON.stringify(payload);
    if (key === lastSent) return Promise.resolve();
    lastSent = key;
    return invoke("cmd_terminal_publish_split_groups", {
      repoPath: opts.repoPath,
      panelKey,
      sessions: payload.sessions,
      groups: payload.groups,
    }).then(
      () => undefined,
      (error: unknown) => {
        if (lastSent === key) lastSent = null;
        opts.onError?.(error);
      },
    );
  };

  return {
    panelKey,
    update(payload: SplitPublish) {
      if (disposed) return;
      pending = payload;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = null;
        const next = pending;
        pending = null;
        if (next) void send(next);
      }, delay);
    },
    /** Withdraws the panel's entry: its panes no longer vouch for any group. */
    dispose() {
      if (disposed) return Promise.resolve();
      disposed = true;
      if (timer) clearTimeout(timer);
      timer = null;
      pending = null;
      return send({ sessions: [], groups: [] });
    },
  };
}
