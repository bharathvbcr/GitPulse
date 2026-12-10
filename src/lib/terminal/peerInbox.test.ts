import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const listen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listen(...args) }));

import {
  fetchPeerInboxPending,
  newestWakeFor,
  parsePeerInboxPending,
  parsePeerWake,
  peerWakeMatchesTab,
  peerWakeSender,
  persistPeerAutoWake,
  subscribePeerInbox,
  type PeerWake,
} from "./peerInbox";

const wire = (over: Record<string, unknown> = {}) => ({
  session_id: "term-1",
  provider_session_id: "AAAA-1111",
  peer_id: "agy:term-1",
  from_peer: "claude:other",
  msg_id: "m1",
  repo: "/r",
  ...over,
});

describe("peerInbox", () => {
  beforeEach(() => invoke.mockReset());

  it("reads a wake and refuses a payload that names no message", () => {
    expect(parsePeerWake(wire())).toMatchObject({ msgId: "m1", sessionId: "term-1", fromPeer: "claude:other" });
    expect(parsePeerWake(wire({ msg_id: undefined }))).toBeNull();
    expect(parsePeerWake(null)).toBeNull();
    expect(parsePeerWake("x")).toBeNull();
  });

  it("matches a wake by terminal id or by conversation id regardless of case", () => {
    const wake = parsePeerWake(wire())!;
    expect(peerWakeMatchesTab(wake, { sessionId: "term-1", providerSessionId: null })).toBe(true);
    expect(peerWakeMatchesTab(wake, { sessionId: "term-9", providerSessionId: "aaaa-1111" })).toBe(true);
    expect(peerWakeMatchesTab(wake, { sessionId: "term-9", providerSessionId: "bbbb" })).toBe(false);
    expect(peerWakeMatchesTab(wake, { sessionId: null, providerSessionId: null })).toBe(false);
  });

  it("names the sender, falling back to the peer id", () => {
    expect(peerWakeSender(parsePeerWake(wire())!)).toBe("claude:other");
    expect(peerWakeSender(parsePeerWake(wire({ from_peer: null }))!)).toBe("agy:term-1");
  });

  it("keeps only parseable wakes in a pull and reads the stored auto-wake", () => {
    const pending = parsePeerInboxPending({ wakes: [wire(), { nope: 1 }], auto_wake: true });
    expect(pending.wakes).toHaveLength(1);
    expect(pending.autoWake).toBe(true);
    expect(parsePeerInboxPending(undefined)).toEqual({ wakes: [], autoWake: null });
  });

  it("picks the newest wake that is for the tab", () => {
    const pending = parsePeerInboxPending({
      wakes: [wire({ msg_id: "old" }), wire({ msg_id: "other", session_id: "term-2", provider_session_id: null }), wire({ msg_id: "new" })],
      auto_wake: null,
    });
    expect(newestWakeFor(pending, { sessionId: "term-1", providerSessionId: null })?.msgId).toBe("new");
    expect(newestWakeFor(pending, { sessionId: "none", providerSessionId: null })).toBeNull();
  });

  it("pulls through cmd_peer_inbox_pending with the tab's identifiers", async () => {
    invoke.mockResolvedValue({ wakes: [wire()], auto_wake: false });
    const pending = await fetchPeerInboxPending("term-1", "aaaa-1111", "/r");
    expect(invoke).toHaveBeenCalledWith("cmd_peer_inbox_pending", {
      sessionId: "term-1",
      providerSessionId: "aaaa-1111",
      repoPath: "/r",
    });
    expect(pending.wakes).toHaveLength(1);
    expect(pending.autoWake).toBe(false);
  });

  it("persists the toggle through cmd_peer_set_auto_wake", async () => {
    invoke.mockResolvedValue(true);
    await expect(persistPeerAutoWake("/r", "term-1", true)).resolves.toBe(true);
    expect(invoke).toHaveBeenCalledWith("cmd_peer_set_auto_wake", { repoPath: "/r", sessionId: "term-1", enabled: true });
  });
});

describe("subscribePeerInbox", () => {
  beforeEach(() => {
    listen.mockReset();
    vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("registers one Tauri listen handler across subscribers, parses once per event, and tears down cleanly", async () => {
    let handler: ((event: { payload: unknown }) => void) | null = null;
    const stop = vi.fn();
    listen.mockImplementation(async (_event: string, cb: (event: { payload: unknown }) => void) => {
      handler = cb;
      return stop;
    });

    const receivedA: PeerWake[] = [];
    const receivedB: PeerWake[] = [];
    const unsubA = subscribePeerInbox((wake) => receivedA.push(wake));
    const unsubB = subscribePeerInbox((wake) => receivedB.push(wake));

    expect(listen).toHaveBeenCalledTimes(1);
    expect(listen).toHaveBeenCalledWith("gitpulse-peer-inbox", expect.any(Function));
    await Promise.resolve();

    // Unparseable payload is ignored before notifying subscribers.
    handler!({ payload: { invalid: true } });
    expect(receivedA).toHaveLength(0);
    expect(receivedB).toHaveLength(0);

    // Valid payload fans out the same parsed wake to all subscribers.
    handler!({ payload: wire({ msg_id: "m-shared" }) });
    expect(receivedA).toHaveLength(1);
    expect(receivedB).toHaveLength(1);
    expect(receivedA[0]).toBe(receivedB[0]);
    expect(receivedA[0]?.msgId).toBe("m-shared");

    unsubA();
    expect(stop).not.toHaveBeenCalled();

    handler!({ payload: wire({ msg_id: "m-second" }) });
    expect(receivedA).toHaveLength(1);
    expect(receivedB).toHaveLength(2);

    unsubB();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("isolates throwing and self-unsubscribing subscribers during fanout", async () => {
    let handler: ((event: { payload: unknown }) => void) | null = null;
    const stop = vi.fn();
    listen.mockImplementation(async (_event: string, cb: (event: { payload: unknown }) => void) => {
      handler = cb;
      return stop;
    });

    let selfCalls = 0;
    let siblingCalls = 0;
    let unsubSelf = () => {};

    const unsubThrow = subscribePeerInbox(() => {
      throw new Error("tab handler failed");
    });
    unsubSelf = subscribePeerInbox(() => {
      selfCalls += 1;
      unsubSelf();
    });
    const unsubSibling = subscribePeerInbox(() => {
      siblingCalls += 1;
    });
    await Promise.resolve();

    expect(() => handler!({ payload: wire() })).not.toThrow();
    expect(selfCalls).toBe(1);
    expect(siblingCalls).toBe(1);

    handler!({ payload: wire({ msg_id: "m2" }) });
    expect(selfCalls).toBe(1);
    expect(siblingCalls).toBe(2);

    unsubThrow();
    unsubSibling();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("immediately invokes late-resolving unlisten if the last subscriber unmounts before listen resolves", async () => {
    let resolveListen!: (stop: () => void) => void;
    const stop = vi.fn();
    listen.mockImplementation(
      () =>
        new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        }),
    );

    const unsub = subscribePeerInbox(() => {});
    expect(listen).toHaveBeenCalledTimes(1);
    unsub();
    expect(stop).not.toHaveBeenCalled();

    resolveListen(stop);
    await Promise.resolve();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("is a no-op outside Tauri", () => {
    vi.stubGlobal("window", {});
    const unsub = subscribePeerInbox(() => {});
    expect(listen).not.toHaveBeenCalled();
    expect(() => unsub()).not.toThrow();
  });
});
