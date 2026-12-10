import { describe, expect, it } from "vitest";
import {
  RECONNECT_MIN_MS,
  TunnelSessionSupervisor,
  WS_CLOSE_HANDSHAKE_TIMEOUT,
  WS_CLOSE_HEARTBEAT_TIMEOUT,
  WS_CLOSE_REVOKED,
  type SupervisedSocket,
  type SupervisedSocketCallbacks,
} from "../src/index";

interface MockSocket extends SupervisedSocket {
  readonly generation: number;
  readonly epoch: number | undefined;
  readonly callbacks: SupervisedSocketCallbacks;
  readonly pings: number[];
  closedWith: { code?: number; reason?: string } | null;
}

class DeterministicTimers {
  private nextId = 1;
  public readonly active = new Map<number, { fn: () => void; ms: number }>();

  setTimeout(fn: () => void, ms: number): number {
    const id = this.nextId++;
    this.active.set(id, { fn, ms });
    return id;
  }

  clearTimeout(handle: unknown): void {
    this.active.delete(handle as number);
  }

  fireNext(): number | null {
    const first = this.active.entries().next();
    if (first.done) return null;
    const [id, entry] = first.value;
    this.active.delete(id);
    entry.fn();
    return entry.ms;
  }
}

describe("TunnelSessionSupervisor", () => {
  it("enforces strict generation guards across overlapping connect, AppState resume, and network triggers", () => {
    const timers = new DeterministicTimers();
    const sockets: MockSocket[] = [];
    const opens: number[] = [];
    const messages: string[] = [];
    const errors: unknown[] = [];
    const closes: Array<{ code: number; reason: string; gen: number }> = [];

    const supervisor = new TunnelSessionSupervisor<MockSocket>({
      timers,
      handshakeTimeoutMs: 5_000,
      heartbeatIntervalMs: 0,
      openSocket(epoch, callbacks, generation) {
        const sock: MockSocket = {
          generation,
          epoch,
          callbacks,
          pings: [],
          closedWith: null,
          close(code, reason) {
            this.closedWith = { code, reason };
          },
        };
        sockets.push(sock);
        return sock;
      },
      onOpen: (_s, gen) => opens.push(gen),
      onMessage: (raw) => messages.push(raw),
      onError: (err) => errors.push(err),
      onClose: (code, reason, _willReconnect, gen) =>
        closes.push({ code, reason, gen }),
    });

    supervisor.connect();
    expect(supervisor.getGeneration()).toBe(1);
    expect(sockets).toHaveLength(1);
    expect(timers.active.size).toBe(1);

    // Overlapping AppState resume supersedes gen 1 and closes socket 0 cleanly.
    supervisor.handleAppStateChange("active");
    expect(supervisor.getGeneration()).toBe(2);
    expect(sockets[0].closedWith).toEqual({ code: 1000, reason: "superseded" });
    expect(sockets).toHaveLength(2);
    expect(timers.active.size).toBe(1);

    // Overlapping network change supersedes gen 2 and closes socket 1 cleanly.
    supervisor.handleNetworkChange(true);
    expect(supervisor.getGeneration()).toBe(3);
    expect(sockets[1].closedWith).toEqual({ code: 1000, reason: "superseded" });
    expect(sockets).toHaveLength(3);
    expect(timers.active.size).toBe(1);

    // Late callbacks from superseded sockets (gen 1 & gen 2) MUST be discarded.
    sockets[0].callbacks.onOpen();
    sockets[0].callbacks.onMessage('{"type":"stale"}');
    sockets[0].callbacks.onError(new Error("stale-err"));
    sockets[0].callbacks.onClose(1006, "stale-close");
    sockets[1].callbacks.onClose(WS_CLOSE_REVOKED, "stale-revoked");

    expect(opens).toEqual([]);
    expect(messages).toEqual([]);
    expect(errors).toEqual([]);
    expect(closes).toEqual([]);
    expect(supervisor.isRevoked()).toBe(false);
    expect(supervisor.getActiveSocket()).toBe(sockets[2]);
    expect(timers.active.size).toBe(1);

    // Active generation (gen 3) events are processed normally.
    sockets[2].callbacks.onOpen();
    sockets[2].callbacks.onMessage('{"type":"ok"}');
    expect(opens).toEqual([3]);
    expect(messages).toEqual(['{"type":"ok"}']);
    expect(timers.active.size).toBe(0);
  });

  it("discovers host_epoch before opening and discards stale in-flight discovery promises", async () => {
    const timers = new DeterministicTimers();
    const sockets: MockSocket[] = [];
    const discoveredEpochs: number[] = [];
    const resolvers: Array<(v: number | null) => void> = [];

    const supervisor = new TunnelSessionSupervisor<MockSocket>({
      timers,
      handshakeTimeoutMs: 0,
      heartbeatIntervalMs: 0,
      discoverEpoch: () =>
        new Promise<number | null>((resolve) => {
          resolvers.push(resolve);
        }),
      onEpochDiscovered: (ep) => discoveredEpochs.push(ep),
      openSocket(epoch, callbacks, generation) {
        const sock: MockSocket = {
          generation,
          epoch,
          callbacks,
          pings: [],
          closedWith: null,
          close(code, reason) {
            this.closedWith = { code, reason };
          },
        };
        sockets.push(sock);
        return sock;
      },
    });

    supervisor.connect();
    supervisor.connect(); // Supersedes gen 1 while discovery #1 is in flight
    expect(resolvers).toHaveLength(2);

    // Stale discovery #1 resolves after gen 2 started -> must be ignored.
    resolvers[0]!(99);
    await Promise.resolve();
    expect(sockets).toHaveLength(0);
    expect(discoveredEpochs).toEqual([]);

    // Active discovery #2 resolves with epoch 5 -> opens socket with epoch 5.
    resolvers[1]!(5);
    await Promise.resolve();
    expect(discoveredEpochs).toEqual([5]);
    expect(sockets).toHaveLength(1);
    expect(sockets[0].epoch).toBe(5);
    expect(sockets[0].generation).toBe(2);
  });

  it("falls back gracefully when discoverEpoch rejects or returns null", async () => {
    const sockets: MockSocket[] = [];
    const supervisor = new TunnelSessionSupervisor<MockSocket>({
      handshakeTimeoutMs: 0,
      heartbeatIntervalMs: 0,
      discoverEpoch: async () => {
        throw new Error("404 not found");
      },
      openSocket(epoch, callbacks, generation) {
        const sock: MockSocket = {
          generation,
          epoch,
          callbacks,
          pings: [],
          closedWith: null,
          close(code, reason) {
            this.closedWith = { code, reason };
          },
        };
        sockets.push(sock);
        return sock;
      },
    });

    supervisor.connect();
    await new Promise((r) => setTimeout(r, 5));
    expect(sockets).toHaveLength(1);
    expect(sockets[0].epoch).toBeUndefined();
  });

  it("recycles half-open sockets on handshake timeout and heartbeat pong timeout", () => {
    const timers = new DeterministicTimers();
    const sockets: MockSocket[] = [];
    const closes: Array<{ code: number; reason: string }> = [];
    let nowMs = 1_000;

    const supervisor = new TunnelSessionSupervisor<MockSocket>({
      timers,
      now: () => nowMs,
      random: () => 0,
      handshakeTimeoutMs: 2_000,
      heartbeatIntervalMs: 5_000,
      heartbeatTimeoutMs: 3_000,
      sendPing: (sock, ts) => sock.pings.push(ts),
      openSocket(epoch, callbacks, generation) {
        const sock: MockSocket = {
          generation,
          epoch,
          callbacks,
          pings: [],
          closedWith: null,
          close(code, reason) {
            this.closedWith = { code, reason };
          },
        };
        sockets.push(sock);
        return sock;
      },
      onClose: (code, reason) => closes.push({ code, reason }),
    });

    // 1. Handshake timeout recycles socket and schedules reconnect.
    supervisor.connect();
    expect(timers.fireNext()).toBe(2_000);
    expect(sockets[0].closedWith).toEqual({
      code: WS_CLOSE_HANDSHAKE_TIMEOUT,
      reason: "handshake_timeout",
    });
    expect(closes[0]).toEqual({
      code: WS_CLOSE_HANDSHAKE_TIMEOUT,
      reason: "handshake_timeout",
    });

    // Fire reconnect backoff -> opens socket 1.
    expect(timers.fireNext()).toBe(RECONNECT_MIN_MS);
    expect(sockets).toHaveLength(2);

    // Open socket 1 -> clears handshake timer, arms heartbeat interval (5_000ms).
    sockets[1].callbacks.onOpen();
    expect(timers.active.size).toBe(1);

    // Fire heartbeat interval -> sends ping and arms pong timeout (3_000ms).
    nowMs = 6_000;
    expect(timers.fireNext()).toBe(5_000);
    expect(sockets[1].pings).toEqual([6_000]);
    expect(timers.active.size).toBe(1);

    // Inbound message clears pong timeout and reschedules heartbeat interval.
    sockets[1].callbacks.onMessage('{"type":"pong","ts_ms":6000}');
    expect(timers.active.size).toBe(1);

    // Next heartbeat fires, then pong deadline expires without response -> recycles!
    nowMs = 11_000;
    expect(timers.fireNext()).toBe(5_000);
    expect(sockets[1].pings).toEqual([6_000, 11_000]);
    expect(timers.fireNext()).toBe(3_000);
    expect(sockets[1].closedWith).toEqual({
      code: WS_CLOSE_HEARTBEAT_TIMEOUT,
      reason: "heartbeat_timeout",
    });
    expect(closes[1]).toEqual({
      code: WS_CLOSE_HEARTBEAT_TIMEOUT,
      reason: "heartbeat_timeout",
    });
    // Exactly one reconnect timer pending.
    expect(timers.active.size).toBe(1);
  });

  it("never reconnects after close code 4003 (WS_CLOSE_REVOKED)", () => {
    const timers = new DeterministicTimers();
    const sockets: MockSocket[] = [];
    const revoked: string[] = [];

    const supervisor = new TunnelSessionSupervisor<MockSocket>({
      timers,
      handshakeTimeoutMs: 5_000,
      heartbeatIntervalMs: 5_000,
      heartbeatTimeoutMs: 3_000,
      openSocket(epoch, callbacks, generation) {
        const sock: MockSocket = {
          generation,
          epoch,
          callbacks,
          pings: [],
          closedWith: null,
          close(code, reason) {
            this.closedWith = { code, reason };
          },
        };
        sockets.push(sock);
        return sock;
      },
      onRevoked: (r) => revoked.push(r),
    });

    supervisor.connect();
    sockets[0].callbacks.onOpen();
    sockets[0].callbacks.onClose(WS_CLOSE_REVOKED, "device_revoked");

    expect(supervisor.isRevoked()).toBe(true);
    expect(revoked).toEqual(["device_revoked"]);
    expect(timers.active.size).toBe(0);

    // Subsequent connect, AppState resume, network change, or epoch reconnect are no-ops.
    supervisor.connect();
    supervisor.handleAppStateChange("active");
    supervisor.handleNetworkChange(true);
    supervisor.reconnectForEpoch(10);
    expect(sockets).toHaveLength(1);
    expect(timers.active.size).toBe(0);
  });
});
