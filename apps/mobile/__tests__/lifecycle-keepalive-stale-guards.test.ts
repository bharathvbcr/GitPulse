import fs from "node:fs";
import path from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  ControlPlaneClient,
  KEEPALIVE_INTERVAL_MS,
  KEEPALIVE_TIMEOUT_MS,
  NotConnectedError,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  formatLastSyncedRelative,
  getConnectionStatusCopy,
} from "../src/components/connectionStatusHelpers";
import {
  createAppStateLifecycleHandler,
  DEFAULT_BACKGROUND_SUSPEND_GRACE_MS,
  handleNetworkChangeFailover,
} from "../src/state/ControlPlaneContext";
import type {
  ApprovalTicket,
  SessionSnapshot,
  SignedApprovalDecision,
  SignedSteeringConfirm,
} from "../src/protocol/types";

const MOBILE_ROOT = path.resolve(__dirname, "..");

interface FakeTimer {
  id: number;
  fn: () => void;
  ms: number;
  cleared: boolean;
}

function createClockHarness(initialNowMs = 1_700_000_000_000) {
  let currentNow = initialNowMs;
  let nextTimerId = 1;
  const timers = new Map<number, FakeTimer>();
  const sent: Array<Record<string, unknown>> = [];
  const closeCalls: Array<{ code?: number; reason?: string }> = [];
  const sockets: EncryptedTunnelSocket[] = [];
  let activeSocket: EncryptedTunnelSocket | null = null;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    now: () => currentNow,
    random: () => 0.5,
    scheduleTimer: (fn, ms) => {
      const id = nextTimerId++;
      timers.set(id, { id, fn, ms, cleared: false });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer: (rawId) => {
      const id = rawId as unknown as number;
      const entry = timers.get(id);
      if (entry) {
        entry.cleared = true;
        timers.delete(id);
      }
    },
    transport: {
      protocol: "noise_ik_gptf_v1",
      connectEncrypted() {
        const ws: EncryptedTunnelSocket = {
          sendEncryptedEvent(payload) {
            sent.push(payload);
          },
          close(code, reason) {
            closeCalls.push({ code, reason });
          },
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        activeSocket = ws;
        sockets.push(ws);
        return ws;
      },
    },
  });

  const fireNextTimerWithMs = (expectedMs?: number) => {
    const active = [...timers.values()];
    const match =
      expectedMs === undefined ? active[0] : active.find((t) => t.ms === expectedMs);
    if (!match) {
      throw new Error(
        `No pending timer${expectedMs !== undefined ? ` with ms=${expectedMs}` : ""} (active: ${JSON.stringify(active.map((t) => t.ms))})`,
      );
    }
    timers.delete(match.id);
    currentNow += match.ms;
    match.fn();
  };

  return {
    client,
    sent,
    closeCalls,
    sockets,
    getSocket: () => activeSocket!,
    getActiveTimers: () => [...timers.values()],
    advanceNow: (deltaMs: number) => {
      currentNow += deltaMs;
    },
    fireNextTimerWithMs,
  };
}

function makeSignedDecision(): SignedApprovalDecision {
  return {
    host_id: "host-1",
    ticket_id: "tkt-1",
    input_sha256: "a".repeat(64),
    decision: "allow_once",
    nonce: "nonce-1",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDfakep256sig==",
  };
}

function makeSignedSteering(): SignedSteeringConfirm {
  return {
    host_id: "host-1",
    session_key: "claude:repo:1",
    request_id: "req-1",
    expect_route: "peer_inbox",
    text_sha256: "d".repeat(64),
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_300,
    nonce: "nonce-steer-1",
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDsteering==",
  };
}

function makeSession(key = "claude:repo:1"): SessionSnapshot {
  return {
    session_key: key,
    repo_path: "/Users/dev/GitPulse",
    repo_label: "GitPulse",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "claude",
    title: "Fix mobile lifecycle",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: true,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
  };
}

function makeTicket(id = "tkt-1"): ApprovalTicket {
  return {
    ticket_id: id,
    host_id: "host-1",
    session_id: "sess-1",
    dedup_key: `sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "git status" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Check git status",
    repo_label: "GitPulse",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
  };
}

describe("Fail-fast offline write guards & resync recovery", () => {
  it("throws NotConnectedError and posts an offline banner for submitApprovalDecision, confirmSteering, sendPtyInput, and revokeDevice when disconnected", async () => {
    const { client, sent } = createClockHarness();
    const now = 1_700_000_000_000;

    // Seed a valid PTY consent grant so sendPtyInput passes Opus P0-7 and hits the offline guard
    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 1,
      grant: {
        session_key: "claude:repo:1",
        host_id: "host-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: now - 1_000,
        expires_at_ms: now + 60_000,
        audit_id: "aud-1",
      },
    });

    expect(() => client.submitApprovalDecision(makeSignedDecision())).toThrow(NotConnectedError);
    expect(client.getState().banners[0]?.kind).toBe("offline");

    await expect(
      client.confirmSteering({
        request_id: "req-1",
        session_key: "claude:repo:1",
        expect_route: "peer_inbox",
        text: "Run tests",
        signed: makeSignedSteering(),
      }),
    ).rejects.toBeInstanceOf(NotConnectedError);
    expect(client.getState().banners[0]?.kind).toBe("offline");

    expect(() => client.sendPtyInput("claude:repo:1", "bHMK", now)).toThrow(NotConnectedError);
    expect(client.getState().banners[0]?.kind).toBe("offline");

    await expect(client.revokeDevice("other-device")).rejects.toBeInstanceOf(NotConnectedError);
    expect(client.getState().banners[0]?.kind).toBe("offline");

    expect(sent).toHaveLength(0);
  });

  it("requestInboxSnapshot while disconnected leaves resyncing false and triggers reconnect unless revoked", () => {
    const { client, sockets, sent } = createClockHarness();

    expect(client.getState().connectionState).toBe("disconnected");
    client.requestInboxSnapshot();
    expect(client.getState().resyncing).toBe(false);
    expect(client.getState().connectionState).toBe("connecting");
    expect(sockets).toHaveLength(1);
    expect(sent).toHaveLength(0);

    // Calling again while connecting does not open a second socket or stick resyncing=true
    client.requestInboxSnapshot();
    expect(client.getState().resyncing).toBe(false);
    expect(sockets).toHaveLength(1);

    // Once revoked, requestInboxSnapshot does not reconnect
    sockets[0]!.onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "revoked" });
    expect(client.getState().connectionState).toBe("revoked");
    client.requestInboxSnapshot();
    expect(client.getState().resyncing).toBe(false);
    expect(sockets).toHaveLength(1);
  });
});

describe("Keepalive ping/pong probes and half-open socket recovery", () => {
  it("replies to inbound ping frames with matching pong ts_ms", () => {
    const { client, sent, getSocket } = createClockHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    getSocket().onmessage?.({
      data: JSON.stringify({ type: "ping", ts_ms: 1_700_000_123_456 }),
    });

    expect(sent).toContainEqual({
      type: "pong",
      ts_ms: 1_700_000_123_456,
    });
  });

  it("sends periodic ping every 25s and closes half-open socket within 10s if no pong arrives", () => {
    const { client, sent, closeCalls, getSocket, getActiveTimers, fireNextTimerWithMs } =
      createClockHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    // 25s keepalive timer should be armed
    expect(getActiveTimers().map((t) => t.ms)).toEqual([KEEPALIVE_INTERVAL_MS]);

    // Fire 25s ping timer
    fireNextTimerWithMs(KEEPALIVE_INTERVAL_MS);
    expect(sent).toEqual([{ type: "ping", ts_ms: 1_700_000_025_000 }]);

    // 10s timeout timer should now be armed
    expect(getActiveTimers().map((t) => t.ms)).toEqual([KEEPALIVE_TIMEOUT_MS]);

    // Fire 10s timeout without receiving pong -> closes socket and schedules reconnect
    fireNextTimerWithMs(KEEPALIVE_TIMEOUT_MS);
    expect(closeCalls).toContainEqual({ code: 4000, reason: "keepalive_timeout" });
    expect(client.getState().connectionState).toBe("disconnected");
    expect(client.getState().resyncing).toBe(false);
    expect(getActiveTimers()).toHaveLength(1); // reconnect backoff timer
  });

  it("cancels keepalive timeout when pong arrives and clears all timers on disconnect", () => {
    const { client, sent, closeCalls, getSocket, getActiveTimers, fireNextTimerWithMs } =
      createClockHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    fireNextTimerWithMs(KEEPALIVE_INTERVAL_MS);
    expect(sent).toHaveLength(1);
    expect(getActiveTimers().map((t) => t.ms)).toEqual([KEEPALIVE_TIMEOUT_MS]);

    // Pong arrives before 10s timeout
    getSocket().onmessage?.({
      data: JSON.stringify({ type: "pong", ts_ms: 1_700_000_025_000 }),
    });
    expect(closeCalls).toHaveLength(0);
    expect(client.getState().connectionState).toBe("connected");
    expect(getActiveTimers().map((t) => t.ms)).toEqual([KEEPALIVE_INTERVAL_MS]);

    // Explicit disconnect clears all timers
    client.disconnect();
    expect(getActiveTimers()).toHaveLength(0);
  });
});

describe("lastSyncedAtMs tracking", () => {
  it("updates lastSyncedAtMs on inbox_snapshot and state-mutating events and preserves it across disconnect", () => {
    const { client, getSocket, advanceNow } = createClockHarness(1_700_000_000_000);
    expect(client.getState().lastSyncedAtMs).toBeNull();

    client.connect();
    getSocket().onopen?.();

    advanceNow(1_000);
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeSession()],
      open_tickets: [],
      probe_gaps: [],
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_001_000);

    advanceNow(5_000);
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 2,
      ticket: makeTicket("tkt-sync"),
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_006_000);

    client.disconnect();
    expect(client.getState().connectionState).toBe("disconnected");
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_006_000);
  });
});

describe("AppState 5s background suspend/resume lifecycle", () => {
  it("cancels suspend if app returns to active within 5s and requests fresh snapshot", () => {
    const timers = new Map<number, { fn: () => void; ms: number }>();
    let nextId = 1;
    let connState: "connected" | "disconnected" | "revoked" = "connected";
    const connect = vi.fn(() => {
      connState = "connected";
    });
    const disconnect = vi.fn(() => {
      connState = "disconnected";
    });
    const requestInboxSnapshot = vi.fn();

    const controller = createAppStateLifecycleHandler({
      client: {
        getState: () => ({ connectionState: connState }) as ReturnType<ControlPlaneClient["getState"]>,
        connect,
        disconnect,
        requestInboxSnapshot,
      },
      hasPairedHost: () => true,
      scheduleTimer: (fn, ms) => {
        const id = nextId++;
        timers.set(id, { fn, ms });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        timers.delete(id as unknown as number);
      },
    });

    controller.handleAppStateChange("background");
    expect([...timers.values()].map((t) => t.ms)).toEqual([DEFAULT_BACKGROUND_SUSPEND_GRACE_MS]);

    // User returns before 5s grace expires
    controller.handleAppStateChange("active");
    expect(timers.size).toBe(0);
    expect(disconnect).not.toHaveBeenCalled();
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
  });

  it("disconnects cleanly after 5s in background and reconnects on foreground resume", () => {
    const timers = new Map<number, { fn: () => void; ms: number }>();
    let nextId = 1;
    let connState: "connected" | "disconnected" | "revoked" = "connected";
    const connect = vi.fn(() => {
      connState = "connected";
    });
    const disconnect = vi.fn(() => {
      connState = "disconnected";
    });
    const requestInboxSnapshot = vi.fn();

    const controller = createAppStateLifecycleHandler({
      client: {
        getState: () => ({ connectionState: connState }) as ReturnType<ControlPlaneClient["getState"]>,
        connect,
        disconnect,
        requestInboxSnapshot,
      },
      hasPairedHost: () => true,
      scheduleTimer: (fn, ms) => {
        const id = nextId++;
        timers.set(id, { fn, ms });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        timers.delete(id as unknown as number);
      },
    });

    controller.handleAppStateChange("background");
    const graceTimer = [...timers.values()][0]!;
    timers.clear();
    graceTimer.fn();

    expect(disconnect).toHaveBeenCalledTimes(1);
    expect(connState).toBe("disconnected");

    // Return to foreground -> reconnects
    controller.handleAppStateChange("active");
    expect(connect).toHaveBeenCalledTimes(1);
    expect(connState).toBe("connected");

    // Dispose clears any pending timer
    controller.handleAppStateChange("background");
    expect(timers.size).toBe(1);
    controller.dispose();
    expect(timers.size).toBe(0);
  });

  it("does not reconnect on resume when unpaired and handles OS-suspended timers via wall-clock elapsed time", () => {
    let connState: "connected" | "disconnected" | "revoked" = "connected";
    let nowMs = 1_700_000_000_000;
    let paired = false;
    const connect = vi.fn(() => {
      connState = "connected";
    });
    const disconnect = vi.fn(() => {
      connState = "disconnected";
    });
    const requestInboxSnapshot = vi.fn();

    const controller = createAppStateLifecycleHandler({
      client: {
        getState: () => ({ connectionState: connState }) as never,
        connect,
        disconnect,
        requestInboxSnapshot,
      },
      hasPairedHost: () => paired,
      now: () => nowMs,
      scheduleTimer: () => 1 as unknown as ReturnType<typeof setTimeout>,
      clearTimer: () => {},
    });

    // Unpaired: background past grace -> active must NOT call connect()
    controller.handleAppStateChange("background");
    nowMs += DEFAULT_BACKGROUND_SUSPEND_GRACE_MS + 1_000;
    controller.handleAppStateChange("active");
    expect(connect).not.toHaveBeenCalled();

    // Paired: background -> OS freezes JS so timer never fires, wall clock advances >= graceMs -> active disconnects stale socket and reconnects
    paired = true;
    connState = "connected";
    controller.handleAppStateChange("background");
    nowMs += DEFAULT_BACKGROUND_SUSPEND_GRACE_MS + 500;
    controller.handleAppStateChange("active");
    expect(disconnect).toHaveBeenCalledTimes(1);
    expect(connect).toHaveBeenCalledTimes(1);
  });
});

describe("Network reachability failover (handleNetworkChangeFailover)", () => {
  it("disconnects and reconnects on Wi-Fi to cellular switch and normalizes mixed-case interface names", () => {
    const client = {
      connect: vi.fn(),
      disconnect: vi.fn(),
      requestInboxSnapshot: vi.fn(),
    };

    const next = handleNetworkChangeFailover({
      previous: { isConnected: true, interfaceType: "WIFI" },
      next: { isConnected: true, interfaceType: "CELLULAR" },
      hasPairedHost: true,
      currentConnection: "connected",
      client,
    });

    expect(next).toEqual({ isConnected: true, interfaceType: "cellular" });
    expect(client.disconnect).toHaveBeenCalledTimes(1);
    expect(client.connect).toHaveBeenCalledTimes(1);

    // Equivalent mixed-case report from a second provider must not interrupt connecting setup
    client.disconnect.mockClear();
    client.connect.mockClear();
    handleNetworkChangeFailover({
      previous: { isConnected: true, interfaceType: "WIFI" },
      next: { isConnected: true, interfaceType: "wifi" },
      hasPairedHost: true,
      currentConnection: "connecting",
      client,
    });
    expect(client.disconnect).not.toHaveBeenCalled();
    expect(client.connect).not.toHaveBeenCalled();
  });

  it("disconnects immediately when network drops offline and never reconnects while backgrounded or revoked", () => {
    const client = {
      connect: vi.fn(),
      disconnect: vi.fn(),
      requestInboxSnapshot: vi.fn(),
    };

    // Network drops offline -> tears down active socket so offline write guards activate immediately
    handleNetworkChangeFailover({
      previous: { isConnected: true, interfaceType: "wifi" },
      next: { isConnected: false, interfaceType: "none" },
      hasPairedHost: true,
      currentConnection: "connected",
      client,
    });
    expect(client.disconnect).toHaveBeenCalledTimes(1);
    expect(client.connect).not.toHaveBeenCalled();

    // Backgrounded app must not reopen relay on network change
    client.disconnect.mockClear();
    handleNetworkChangeFailover({
      previous: { isConnected: false, interfaceType: "none" },
      next: { isConnected: true, interfaceType: "cellular" },
      hasPairedHost: true,
      currentConnection: "disconnected",
      isBackgrounded: true,
      client,
    });
    expect(client.connect).not.toHaveBeenCalled();

    // Active app reconnects when network returns from offline
    handleNetworkChangeFailover({
      previous: { isConnected: false, interfaceType: "NONE" },
      next: { isConnected: true, interfaceType: "CELLULAR" },
      hasPairedHost: true,
      currentConnection: "disconnected",
      client,
    });
    expect(client.connect).toHaveBeenCalledTimes(1);

    // Revoked device never reconnects
    client.connect.mockClear();
    handleNetworkChangeFailover({
      previous: { isConnected: false, interfaceType: "NONE" },
      next: { isConnected: true, interfaceType: "WIFI" },
      hasPairedHost: true,
      currentConnection: "revoked",
      client,
    });
    expect(client.connect).not.toHaveBeenCalled();
  });
});

describe("Keepalive send-failure recovery", () => {
  it("closes stale socket and schedules reconnect if sending ping throws", () => {
    let nextTimerId = 1;
    const timers = new Map<number, { fn: () => void; ms: number }>();
    const closeCalls: Array<{ code?: number; reason?: string }> = [];
    let socket: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      random: () => 0.5,
      scheduleTimer: (fn, ms) => {
        const id = nextTimerId++;
        timers.set(id, { fn, ms });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (rawId) => {
        timers.delete(rawId as unknown as number);
      },
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          const ws: EncryptedTunnelSocket = {
            sendEncryptedEvent(payload) {
              if (payload.type === "ping") {
                throw new Error("socket already closed");
              }
            },
            close(code, reason) {
              closeCalls.push({ code, reason });
            },
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          socket = ws;
          return ws;
        },
      },
    });

    client.connect();
    socket!.onopen?.();
    expect(client.getState().connectionState).toBe("connected");

    const pingEntry = [...timers.entries()].find(([, t]) => t.ms === KEEPALIVE_INTERVAL_MS);
    expect(pingEntry).toBeDefined();
    timers.delete(pingEntry![0]);
    pingEntry![1].fn();

    expect(closeCalls).toEqual([{ code: 4000, reason: "keepalive_send_failed" }]);
    expect(client.getState().connectionState).toBe("disconnected");
    expect(timers.size).toBe(1);
  });
});

describe("Stale-state banner copy and screen integration", () => {
  it("formats relative last-synced timestamps and produces accurate connection status copy", () => {
    const now = 1_700_000_300_000;
    expect(formatLastSyncedRelative(null, now)).toBe("never");
    expect(formatLastSyncedRelative(now - 2_000, now)).toBe("just now");
    expect(formatLastSyncedRelative(now - 45_000, now)).toBe("45s ago");
    expect(formatLastSyncedRelative(now - 4 * 60_000, now)).toBe("4m ago");
    expect(formatLastSyncedRelative(now - 2 * 3_600_000, now)).toBe("2h ago");

    expect(getConnectionStatusCopy("connected", now - 10_000, now)).toBeNull();

    const disconnected = getConnectionStatusCopy("disconnected", now - 4 * 60_000, now)!;
    expect(disconnected.title).toBe("Relay Disconnected");
    expect(disconnected.message).toContain("Last synced 4m ago");
    expect(disconnected.showReconnect).toBe(true);
    expect(disconnected.reconnectDisabled).toBe(false);

    const connecting = getConnectionStatusCopy("connecting", now - 60_000, now)!;
    expect(connecting.reconnectDisabled).toBe(true);
    expect(connecting.reconnectLabel).toBe("Connecting…");

    const revoked = getConnectionStatusCopy("revoked", now - 60_000, now)!;
    expect(revoked.tone).toBe("danger");
    expect(revoked.showReconnect).toBe(false);
  });

  it("renders ConnectionStatusBanner on all four screens and blocks offline dispatched-to-host claims", () => {
    const screens = [
      "app/index.tsx",
      "app/sessions/[key].tsx",
      "app/approvals/[ticketId].tsx",
      "app/pty/[sessionKey].tsx",
    ];
    for (const rel of screens) {
      const src = fs.readFileSync(path.join(MOBILE_ROOT, rel), "utf8");
      expect(src, `${rel} must render ConnectionStatusBanner`).toContain(
        "<ConnectionStatusBanner />",
      );
    }

    const approvalSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/approvals/[ticketId].tsx"),
      "utf8",
    );
    expect(approvalSrc).toContain("const isOffline = state.connectionState !== \"connected\"");
    expect(approvalSrc).toContain("outcome.signed_decision && !isOffline");
    expect(approvalSrc).toContain("Offline. Reconnect to the relay before signing.");
  });
});
