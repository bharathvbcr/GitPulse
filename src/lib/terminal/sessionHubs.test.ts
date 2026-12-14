import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import type { PeerWake } from "./peerInbox";
import { createPeerInboxHub, createThemeObserverHub } from "./sessionHubs";

describe("createThemeObserverHub", () => {
  it("creates one MutationObserver across N subscribers and disconnects when N reaches zero", () => {
    let created = 0;
    let observed = 0;
    let disconnected = 0;
    let triggerMutation: MutationCallback | undefined;
    const fakeTarget = {} as Node;

    const hub = createThemeObserverHub({
      getTarget: () => fakeTarget,
      createObserver: (cb) => {
        created += 1;
        triggerMutation = cb;
        return {
          observe(_target, options) {
            observed += 1;
            expect(options).toEqual({ attributes: true, attributeFilter: ["class", "style"] });
          },
          disconnect() {
            disconnected += 1;
          },
        };
      },
    });

    const hits = [0, 0, 0, 0];
    const unsubs = hits.map((_, index) => hub.subscribe(() => { hits[index] += 1; }));

    expect(created).toBe(1);
    expect(observed).toBe(1);
    expect(disconnected).toBe(0);
    expect(hub.subscriberCount).toBe(4);
    expect(hub.active).toBe(true);

    (triggerMutation as MutationCallback)([], {} as MutationObserver);
    expect(hits).toEqual([1, 1, 1, 1]);

    // Unsubscribing first 3 leaves the shared observer active.
    unsubs[0]();
    unsubs[1]();
    unsubs[2]();
    expect(disconnected).toBe(0);
    expect(hub.subscriberCount).toBe(1);

    // Idempotent duplicate unsubscribe does not tear down early.
    unsubs[0]();
    expect(disconnected).toBe(0);

    // Final unsubscribe disconnects the observer cleanly.
    unsubs[3]();
    expect(disconnected).toBe(1);
    expect(hub.subscriberCount).toBe(0);
    expect(hub.active).toBe(false);
  });
});

describe("createPeerInboxHub", () => {
  it("registers one gitpulse-peer-inbox listener for N subscribers and cleans up when N reaches zero", async () => {
    let listenCalls = 0;
    let unlistenCalls = 0;
    let emitEvent: ((event: { payload: unknown }) => void) | undefined;

    const hub = createPeerInboxHub({
      isTauri: () => true,
      listen: async (eventName, handler) => {
        expect(eventName).toBe("gitpulse-peer-inbox");
        listenCalls += 1;
        emitEvent = handler;
        return () => {
          unlistenCalls += 1;
        };
      },
    });

    const received: PeerWake[][] = [[], [], []];
    const unsubs = received.map((bucket) => hub.subscribe((wake) => bucket.push(wake)));
    await Promise.resolve();

    expect(listenCalls).toBe(1);
    expect(unlistenCalls).toBe(0);
    expect(hub.subscriberCount).toBe(3);

    (emitEvent as (event: { payload: unknown }) => void)({
      payload: {
        msg_id: "m-1",
        peer_id: "peer-1",
        from_peer: "reviewer",
        session_id: "pty-2",
        provider_session_id: null,
      },
    });
    expect(received.map((b) => b.length)).toEqual([1, 1, 1]);
    expect(received[0][0].msgId).toBe("m-1");

    unsubs[0]();
    unsubs[1]();
    expect(unlistenCalls).toBe(0);

    unsubs[2]();
    expect(unlistenCalls).toBe(1);
    expect(hub.subscriberCount).toBe(0);
    expect(hub.active).toBe(false);
  });

  it("cleans up the listener if all subscribers leave before listen() resolves", async () => {
    let resolveListen!: (stop: () => void) => void;
    const stopSpy = vi.fn();

    const hub = createPeerInboxHub({
      isTauri: () => true,
      listen: () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    });

    const unsub = hub.subscribe(() => {});
    unsub();
    expect(hub.subscriberCount).toBe(0);

    resolveListen(stopSpy);
    await Promise.resolve();
    expect(stopSpy).toHaveBeenCalledTimes(1);
  });

  it("wires TerminalSession.svelte to the shared theme and peer-inbox hubs", () => {
    const source = readFileSync(new URL("../components/TerminalSession.svelte", import.meta.url), "utf8");
    expect(source).toContain("subscribeThemeMutations(");
    expect(source).toContain("subscribePeerInbox(");
    expect(source).not.toContain("new MutationObserver(applyTheme)");
    expect(source).not.toContain('listen("gitpulse-peer-inbox"');
  });
});
