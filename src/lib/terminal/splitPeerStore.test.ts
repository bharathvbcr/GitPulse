import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createSplitPeerStore,
  SPLIT_PEER_POLL_MS,
  SPLIT_PEER_SOON_MS,
  type SplitPeersSnapshot,
} from "./splitPeerStore";

function makeSnapshot(entries: Array<{ terminal: string; peer: string; liveness?: string }>): SplitPeersSnapshot {
  return {
    peers: entries.map((e) => ({
      peer_id: e.peer,
      terminal_session_id: e.terminal,
      liveness: e.liveness ?? "live",
    })) as SplitPeersSnapshot["peers"],
    handoffs: [],
    peers_hidden: 0,
  } as unknown as SplitPeersSnapshot;
}

describe("createSplitPeerStore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("polls only for the active visible repository with split groups and never for hidden tabs", async () => {
    const fetched: string[] = [];
    const timerTicks: Array<() => void> = [];
    let activeTimers = 0;

    const store = createSplitPeerStore({
      fetchPeers: async (repoPath) => {
        fetched.push(repoPath);
        const slug = repoPath.replace(/^\//, "");
        return makeSnapshot([{ terminal: `term-${slug}`, peer: `peer-${slug}` }]);
      },
      createTimer: (tick) => {
        activeTimers += 1;
        timerTicks.push(tick);
        return () => {
          activeTimers -= 1;
        };
      },
    });

    // Hidden panel with split groups must NOT poll.
    const hiddenPanel = store.register({ repoPath: "/repo-hidden", visible: false, hasSplitGroups: true });
    expect(fetched).toEqual([]);
    expect(activeTimers).toBe(0);
    expect(store.activeRepoPath).toBeNull();

    // Visible panel WITHOUT split groups must NOT poll.
    const noSplitPanel = store.register({ repoPath: "/repo-nosplit", visible: true, hasSplitGroups: false });
    expect(fetched).toEqual([]);
    expect(activeTimers).toBe(0);

    // Visible panel WITH split groups polls immediately, once after SPLIT_PEER_SOON_MS, and via adaptive timer.
    const visiblePanel = store.register({ repoPath: "/repo-a", visible: true, hasSplitGroups: true });
    expect(store.activeRepoPath).toBe("/repo-a");
    expect(fetched).toEqual(["/repo-a"]);
    expect(activeTimers).toBe(1);

    await Promise.resolve();
    expect(store.peek("/repo-a")).toEqual({ "term-repo-a": ["peer-repo-a"] });

    vi.advanceTimersByTime(SPLIT_PEER_SOON_MS);
    expect(fetched).toEqual(["/repo-a", "/repo-a"]);

    // Adaptive timer tick polls only "/repo-a".
    timerTicks.at(-1)?.();
    expect(fetched).toEqual(["/repo-a", "/repo-a", "/repo-a"]);

    hiddenPanel.dispose();
    noSplitPanel.dispose();
    visiblePanel.dispose();
    expect(activeTimers).toBe(0);
    expect(store.activeRepoPath).toBeNull();
  });

  it("transfers polling cleanly when switching repository tabs and drops stale responses", async () => {
    const fetched: string[] = [];
    let resolveA!: (snap: SplitPeersSnapshot) => void;
    let activeTimers = 0;

    const store = createSplitPeerStore({
      fetchPeers: (repoPath) => {
        fetched.push(repoPath);
        if (repoPath === "/repo-a") {
          return new Promise<SplitPeersSnapshot>((resolve) => {
            resolveA = resolve;
          });
        }
        return Promise.resolve(makeSnapshot([{ terminal: "term-b", peer: "peer-b" }]));
      },
      createTimer: (_tick, ms) => {
        expect(ms).toBe(SPLIT_PEER_POLL_MS);
        activeTimers += 1;
        return () => {
          activeTimers -= 1;
        };
      },
    });

    const seenA: Array<Record<string, string[]>> = [];
    const seenB: Array<Record<string, string[]>> = [];
    const unsubA = store.subscribeRepo("/repo-a", (peers) => seenA.push(peers));
    const unsubB = store.subscribeRepo("/repo-b", (peers) => seenB.push(peers));

    const panelA = store.register({ repoPath: "/repo-a", visible: true, hasSplitGroups: true });
    const panelB = store.register({ repoPath: "/repo-b", visible: false, hasSplitGroups: true });
    expect(store.activeRepoPath).toBe("/repo-a");
    expect(activeTimers).toBe(1);

    // Switch active tab from A to B while A's fetch is still in flight.
    panelA.update({ repoPath: "/repo-a", visible: false, hasSplitGroups: true });
    panelB.update({ repoPath: "/repo-b", visible: true, hasSplitGroups: true });
    expect(store.activeRepoPath).toBe("/repo-b");
    expect(activeTimers).toBe(1);
    expect(fetched).toEqual(["/repo-a", "/repo-b"]);

    // Late response from A must be ignored after tab switch.
    resolveA(makeSnapshot([{ terminal: "term-a", peer: "peer-a" }]));
    await Promise.resolve();
    await Promise.resolve();
    expect(store.peek("/repo-a")).toEqual({});
    expect(store.peek("/repo-b")).toEqual({ "term-b": ["peer-b"] });
    expect(seenB.at(-1)).toEqual({ "term-b": ["peer-b"] });

    // notifySplitChanged only triggers for the active visible repo.
    store.notifySplitChanged("/repo-a");
    expect(fetched).toEqual(["/repo-a", "/repo-b"]);
    store.notifySplitChanged("/repo-b");
    expect(fetched).toEqual(["/repo-a", "/repo-b", "/repo-b"]);

    // Hiding B stops polling completely.
    panelB.update({ repoPath: "/repo-b", visible: false, hasSplitGroups: true });
    expect(store.activeRepoPath).toBeNull();
    expect(activeTimers).toBe(0);

    unsubA();
    unsubB();
    panelA.dispose();
    panelB.dispose();
  });
});
