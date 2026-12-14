/**
 * Shared repo-keyed split peer store.
 *
 * `TerminalDock` keeps up to 4 idle LRU panels and all live-session panels
 * mounted across repository tabs. Previously every mounted `TerminalPanel`
 * ran its own 30 s `fetchAgentPeers` adaptive timer without checking its
 * `visible` prop, polling for hidden tabs indefinitely.
 *
 * This store centralises peer polling so only the single active visible
 * repository tab with split groups polls `fetchAgentPeers`, and switching
 * repository tabs transfers polling cleanly.
 */

import { fetchAgentPeers } from "../agents/collaboration";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { livePeerIdsByTerminal } from "./splitPeers";

export type SplitPeersSnapshot = Awaited<ReturnType<typeof fetchAgentPeers>>;

export const SPLIT_PEER_POLL_MS = 30_000;
export const SPLIT_PEER_SOON_MS = 1_500;

export interface SplitPeerConsumerState {
  repoPath: string | null;
  visible: boolean;
  hasSplitGroups: boolean;
}

export interface SplitPeerStoreDeps {
  fetchPeers?: (repoPath: string) => Promise<SplitPeersSnapshot>;
  createTimer?: (tick: () => void, baseMs: number) => () => void;
  pollMs?: number;
  soonMs?: number;
}

type PeerListener = (peerIdsByTerminal: Record<string, string[]>) => void;

const EMPTY_PEERS: Record<string, string[]> = Object.freeze({});

export function createSplitPeerStore(deps: SplitPeerStoreDeps = {}) {
  const fetchPeers = deps.fetchPeers ?? ((repoPath: string) => fetchAgentPeers(repoPath));
  const createTimer = deps.createTimer ?? ((tick: () => void, baseMs: number) => createAdaptiveTimer(tick, baseMs));
  const pollMs = deps.pollMs ?? SPLIT_PEER_POLL_MS;
  const soonMs = deps.soonMs ?? SPLIT_PEER_SOON_MS;

  const consumers = new Map<symbol, SplitPeerConsumerState>();
  const peersByRepo = new Map<string, Record<string, string[]>>();
  const listenersByRepo = new Map<string, Set<PeerListener>>();

  let activeRepo: string | null = null;
  let activeGeneration = 0;
  let soonTimer: ReturnType<typeof setTimeout> | null = null;
  let stopPeriodic: (() => void) | null = null;

  const notifyRepo = (repoPath: string, value: Record<string, string[]>) => {
    const listeners = listenersByRepo.get(repoPath);
    if (!listeners) return;
    for (const listener of [...listeners]) listener(value);
  };

  const stopPolling = () => {
    activeGeneration += 1;
    if (soonTimer !== null) {
      clearTimeout(soonTimer);
      soonTimer = null;
    }
    if (stopPeriodic !== null) {
      stopPeriodic();
      stopPeriodic = null;
    }
    activeRepo = null;
  };

  const loadRepo = (repoPath: string, generation: number) => {
    void fetchPeers(repoPath).then(
      (snapshot) => {
        if (generation !== activeGeneration || activeRepo !== repoPath) return;
        const next = livePeerIdsByTerminal(snapshot.peers);
        peersByRepo.set(repoPath, next);
        notifyRepo(repoPath, next);
      },
      () => {
        if (generation !== activeGeneration || activeRepo !== repoPath) return;
        peersByRepo.set(repoPath, EMPTY_PEERS);
        notifyRepo(repoPath, EMPTY_PEERS);
      },
    );
  };

  const armSoon = (repoPath: string, generation: number) => {
    if (soonTimer !== null) {
      clearTimeout(soonTimer);
      soonTimer = null;
    }
    soonTimer = setTimeout(() => {
      soonTimer = null;
      if (generation !== activeGeneration || activeRepo !== repoPath) return;
      loadRepo(repoPath, generation);
    }, soonMs);
  };

  const startPolling = (repoPath: string) => {
    stopPolling();
    activeRepo = repoPath;
    const generation = activeGeneration;
    loadRepo(repoPath, generation);
    armSoon(repoPath, generation);
    stopPeriodic = createTimer(() => {
      if (generation !== activeGeneration || activeRepo !== repoPath) return;
      loadRepo(repoPath, generation);
    }, pollMs);
  };

  const desiredActiveRepo = (): string | null => {
    for (const state of consumers.values()) {
      if (state.visible && state.hasSplitGroups && state.repoPath) {
        return state.repoPath;
      }
    }
    return null;
  };

  const reconcile = () => {
    const nextRepo = desiredActiveRepo();
    if (nextRepo === activeRepo) return;
    if (nextRepo === null) {
      stopPolling();
      return;
    }
    startPolling(nextRepo);
  };

  return {
    /**
     * Registers a mounted `TerminalPanel` consumer. Call `update` whenever its
     * `repoPath`, `visible`, or `hasSplitGroups` changes, and `dispose` on unmount.
     */
    register(initial: SplitPeerConsumerState) {
      const id = Symbol("split-peer-consumer");
      consumers.set(id, { ...initial });
      reconcile();
      return {
        update(next: SplitPeerConsumerState) {
          if (!consumers.has(id)) return;
          consumers.set(id, { ...next });
          reconcile();
        },
        dispose() {
          if (!consumers.delete(id)) return;
          reconcile();
        },
      };
    },

    /**
     * Nudges the active visible repository's poll when its split layout changes
     * (peers register a moment after a new split pane spawns). No-ops for hidden
     * or non-active repositories.
     */
    notifySplitChanged(repoPath: string) {
      if (!repoPath || repoPath !== activeRepo) return;
      const generation = activeGeneration;
      loadRepo(repoPath, generation);
      armSoon(repoPath, generation);
    },

    /** Subscribes to live peer ids by terminal session for `repoPath`. */
    subscribeRepo(repoPath: string, listener: PeerListener): () => void {
      let set = listenersByRepo.get(repoPath);
      if (!set) {
        set = new Set();
        listenersByRepo.set(repoPath, set);
      }
      set.add(listener);
      listener(peersByRepo.get(repoPath) ?? EMPTY_PEERS);
      return () => {
        const current = listenersByRepo.get(repoPath);
        if (!current) return;
        current.delete(listener);
        if (current.size === 0) listenersByRepo.delete(repoPath);
      };
    },

    /** Current active polling repository path, or `null` when idle/hidden. */
    get activeRepoPath(): string | null {
      return activeRepo;
    },

    /** Current cached peer ids by terminal for `repoPath`. */
    peek(repoPath: string): Record<string, string[]> {
      return peersByRepo.get(repoPath) ?? EMPTY_PEERS;
    },
  };
}

export const splitPeerStore = createSplitPeerStore();
