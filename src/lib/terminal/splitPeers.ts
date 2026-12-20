// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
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

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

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

/**
 * A key for one mounted panel. Two panels on one repository each get their own entry; a reloaded
 * page gets a new key, and its first publish takes over the sessions it shows (the backend gives
 * each session to the panel that named it last).
 */
export function newPanelKey(
  random: (bytes: Uint8Array<ArrayBuffer>) => Uint8Array = (b) => crypto.getRandomValues(b),
): string {
  const bytes = random(new Uint8Array(new ArrayBuffer(6)));
  return `panel-${Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")}`;
}

/** A peer as the chip counts it. */
export type CountedPeer = Pick<ReconciledPeer, "terminal_session_id"> & { liveness?: string };

/** The live registered peer ids on each terminal session, for the ids that can be addressed. */
export function livePeerIdsByTerminal(
  peers: readonly (CountedPeer & Pick<ReconciledPeer, "peer_id">)[],
): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const peer of peers) {
    const terminal = peer.terminal_session_id;
    if (peer.liveness !== "live" || !isPlainId(terminal) || !isPlainId(peer.peer_id)) continue;
    (out[terminal] ??= []).push(peer.peer_id);
  }
  return out;
}

/** How many panes of each published group run at least one live registered agent, by group id. */
export function reachableAgentsByGroup(
  groups: readonly SplitPublishGroup[],
  peerIdsByTerminal: Readonly<Record<string, readonly string[] | undefined>>,
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const group of groups) {
    counts[group.groupId] = group.members.filter((member) => (peerIdsByTerminal[member]?.length ?? 0) > 0).length;
  }
  return counts;
}

/**
 * Sends the person's message to one agent over the A2A bus (`cmd_worktree_send_message`, a
 * person's message): it reaches the agent through its hooks, never by typing into its pane.
 */
export function messageSplitAgent(params: {
  repoPath: string;
  peerId: string;
  body: string;
  invoke?: Invoke;
}): Promise<unknown> {
  const invoke: Invoke = params.invoke ?? (defaultInvoke as Invoke);
  return invoke("cmd_worktree_send_message", {
    repoPath: params.repoPath,
    fromAgent: "developer",
    toAgent: params.peerId,
    kind: "note",
    body: params.body,
  });
}

/** Paces publishes: the latest payload wins, identical ones are not resent, a failure is retried on the next change. */
export function createSplitPublisher(opts: {
  repoPath: string;
  invoke?: Invoke;
  panelKey?: string;
  delayMs?: number;
  onError?: (error: unknown) => void;
}) {
  const invoke: Invoke = opts.invoke ?? (defaultInvoke as Invoke);
  const delay = opts.delayMs ?? 250;
  const panelKey = opts.panelKey ?? newPanelKey();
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
    /**
     * Stops publishing. The entry stays: the panel's sessions keep running when it unmounts, and
     * whichever panel shows them next claims them.
     */
    dispose() {
      disposed = true;
      if (timer) clearTimeout(timer);
      timer = null;
      pending = null;
    },
  };
}

/**
 * Starts polling agent peers for a panel's split groups while the panel is visible.
 * Hidden panels skip both the initial fetch and the 30-second adaptive timer so
 * background tabs cause zero idle IPC wakeups, and fetch immediately when visible.
 */
export function startSplitPeersPolling(opts: {
  visible: boolean;
  repoPath: string | null;
  groups: readonly SplitPublishGroup[];
  fetchPeers: (
    repoPath: string,
  ) => Promise<{ peers: readonly (CountedPeer & Pick<ReconciledPeer, "peer_id">)[] }>;
  onUpdate: (peerIds: Record<string, string[]>, reach: Record<string, number>) => void;
  onClear: () => void;
  scheduleTimer?: (callback: () => void, intervalMs: number) => () => void;
  soonMs?: number;
  intervalMs?: number;
}): () => void {
  const { visible, repoPath, groups, fetchPeers, onUpdate, onClear } = opts;
  if (!repoPath || groups.length === 0) {
    onClear();
    return () => {};
  }
  if (!visible) {
    return () => {};
  }
  let cancelled = false;
  const load = () =>
    fetchPeers(repoPath).then(
      (snapshot) => {
        if (cancelled) return;
        const byTerminal = livePeerIdsByTerminal(snapshot.peers);
        onUpdate(byTerminal, reachableAgentsByGroup(groups, byTerminal));
      },
      () => {
        if (cancelled) return;
        onClear();
      },
    );
  // Peers register a moment after their pane starts: look again shortly, then now and then.
  const soon = setTimeout(() => void load(), opts.soonMs ?? 1_500);
  const schedule = opts.scheduleTimer ?? createAdaptiveTimer;
  const stopEvery = schedule(() => void load(), opts.intervalMs ?? 30_000);
  void load();
  return () => {
    cancelled = true;
    clearTimeout(soon);
    stopEvery();
  };
}
