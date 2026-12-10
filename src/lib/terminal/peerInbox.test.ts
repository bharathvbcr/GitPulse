import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  fetchPeerInboxPending,
  newestWakeFor,
  parsePeerInboxPending,
  parsePeerWake,
  peerWakeMatchesTab,
  peerWakeSender,
  persistPeerAutoWake,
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
    expect(parsePeerWake(wire())).toMatchObject({
      msgId: "m1",
      sessionId: "term-1",
      fromPeer: "claude:other",
    });
    expect(parsePeerWake(wire({ msg_id: undefined }))).toBeNull();
    expect(parsePeerWake(null)).toBeNull();
    expect(parsePeerWake("x")).toBeNull();
  });

  it("matches a wake by terminal id or by conversation id regardless of case", () => {
    const wake = parsePeerWake(wire())!;
    expect(peerWakeMatchesTab(wake, { sessionId: "term-1", providerSessionId: null })).toBe(true);
    expect(peerWakeMatchesTab(wake, { sessionId: "term-9", providerSessionId: "aaaa-1111" })).toBe(
      true,
    );
    expect(peerWakeMatchesTab(wake, { sessionId: "term-9", providerSessionId: "bbbb" })).toBe(
      false,
    );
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
      wakes: [
        wire({ msg_id: "old" }),
        wire({ msg_id: "other", session_id: "term-2", provider_session_id: null }),
        wire({ msg_id: "new" }),
      ],
      auto_wake: null,
    });
    expect(newestWakeFor(pending, { sessionId: "term-1", providerSessionId: null })?.msgId).toBe(
      "new",
    );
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
    expect(invoke).toHaveBeenCalledWith("cmd_peer_set_auto_wake", {
      repoPath: "/r",
      sessionId: "term-1",
      enabled: true,
    });
  });
});
