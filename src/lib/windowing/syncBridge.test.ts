import { describe, expect, it, vi } from "vitest";
import {
  createWindowSyncBridge,
  type BroadcastChannelLike,
  type SyncMessage,
} from "./syncBridge";

/**
 * In-memory BroadcastChannel hub that faithfully mirrors browser semantics:
 * messages posted on one channel are delivered to every *other* open channel
 * on the same name (and optionally echoed back to test self-suppression).
 */
export function createMockBroadcastHub(options: { echoSelf?: boolean } = {}) {
  const channels = new Map<string, Set<{ listener: ((e: { data: unknown }) => void) | null }>>();

  function factory(name: string): BroadcastChannelLike {
    const entry = { listener: null as ((e: { data: unknown }) => void) | null };
    let group = channels.get(name);
    if (!group) {
      group = new Set();
      channels.set(name, group);
    }
    group.add(entry);
    return {
      postMessage(message: unknown) {
        const cloned = structuredClone(message);
        for (const peer of [...(channels.get(name) ?? [])]) {
          if (!options.echoSelf && peer === entry) continue;
          peer.listener?.({ data: cloned });
        }
      },
      addEventListener(_type, listener) {
        entry.listener = listener;
      },
      removeEventListener(_type, listener) {
        if (entry.listener === listener) entry.listener = null;
      },
      close() {
        channels.get(name)?.delete(entry);
        entry.listener = null;
      },
    };
  }

  return { factory };
}

describe("windowSyncBridge", () => {
  it("assigns unique window IDs and degrades gracefully when BroadcastChannel is absent", () => {
    const a = createWindowSyncBridge({
      channelFactory: () => null,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });
    const b = createWindowSyncBridge({
      channelFactory: () => null,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });

    expect(a.windowId).toBeTruthy();
    expect(b.windowId).toBeTruthy();
    expect(a.windowId).not.toBe(b.windowId);
    expect(a.active).toBe(false);

    // Calling post/prune/destroy without a channel is a safe no-op.
    expect(() => a.post({ type: "peer:heartbeat" })).not.toThrow();
    expect(a.pruneExpiredPeers()).toEqual([]);
    expect(() => a.destroy()).not.toThrow();
    b.destroy();
  });

  it("ignores self-originated messages to prevent echo loops", () => {
    const hub = createMockBroadcastHub({ echoSelf: true });
    const receivedA: SyncMessage[] = [];
    const receivedB: SyncMessage[] = [];

    const a = createWindowSyncBridge({
      windowId: "win-a",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });
    const b = createWindowSyncBridge({
      windowId: "win-b",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });

    a.subscribe((msg) => receivedA.push(msg));
    b.subscribe((msg) => receivedB.push(msg));

    a.post({ type: "drafts:update", repo: "/repo", paths: ["a.ts"] });

    expect(receivedA).toEqual([]);
    expect(receivedB).toHaveLength(1);
    expect(receivedB[0]).toMatchObject({
      type: "drafts:update",
      senderId: "win-a",
      repo: "/repo",
      paths: ["a.ts"],
    });

    a.destroy();
    b.destroy();
  });

  it("notifies peers on hello, bye, and missed heartbeat timeout", () => {
    let clock = 1_000;
    const hub = createMockBroadcastHub();
    const hellos: string[] = [];
    const gone: string[] = [];

    const main = createWindowSyncBridge({
      windowId: "main-win",
      role: "main",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
      heartbeatTimeoutMs: 10_000,
      now: () => clock,
    });
    main.onPeerHello((peerId) => hellos.push(peerId));
    main.onPeerGone((peerId) => gone.push(peerId));

    const popout1 = createWindowSyncBridge({
      windowId: "popout-1",
      role: "popout",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
      now: () => clock,
    });
    const popout2 = createWindowSyncBridge({
      windowId: "popout-2",
      role: "popout",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
      now: () => clock,
    });

    expect(hellos).toEqual(["popout-1", "popout-2"]);

    // Explicit departure via announceBye
    popout1.announceBye();
    expect(gone).toEqual(["popout-1"]);

    // Advance clock past heartbeatTimeoutMs without heartbeat from popout-2
    clock += 10_001;
    const expired = main.pruneExpiredPeers();
    expect(expired).toEqual(["popout-2"]);
    expect(gone).toEqual(["popout-1", "popout-2"]);

    popout1.destroy();
    popout2.destroy();
    main.destroy();
  });

  it("announces peer:bye when pagehide or beforeunload fires on window", () => {
    const hub = createMockBroadcastHub();
    const listeners = new Map<string, Set<EventListener>>();
    const origWindow = globalThis.window;
    const fakeWindow = {
      location: { search: "?popout=terminal" },
      addEventListener: vi.fn((type: string, cb: EventListener) => {
        const set = listeners.get(type) ?? new Set();
        set.add(cb);
        listeners.set(type, set);
      }),
      removeEventListener: vi.fn((type: string, cb: EventListener) => {
        listeners.get(type)?.delete(cb);
      }),
    };
    Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });

    try {
      const gone: string[] = [];
      const main = createWindowSyncBridge({
        windowId: "main",
        role: "main",
        channelFactory: hub.factory,
        bindWindowLifecycle: false,
        heartbeatIntervalMs: 0,
      });
      main.onPeerGone((id) => gone.push(id));

      const popout = createWindowSyncBridge({
        windowId: "popout-life",
        role: "popout",
        channelFactory: hub.factory,
        bindWindowLifecycle: true,
        heartbeatIntervalMs: 0,
      });

      // Trigger pagehide
      for (const cb of listeners.get("pagehide") ?? []) {
        cb(new Event("pagehide"));
      }
      expect(gone).toEqual(["popout-life"]);

      popout.destroy();
      main.destroy();
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });
});
