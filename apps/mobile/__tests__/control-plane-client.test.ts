import { describe, expect, it } from "vitest";
import {
  computeReconnectDelayMs,
  ControlPlaneClient,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  base64ToUtf8,
  createNoiseRelayTransport,
  utf8ToBase64,
  type NoiseRelayCryptoFacade,
} from "../src/client/noiseRelayTransport";
import { attachMobileLifecycleListeners } from "../src/state/ControlPlaneContext";
import type { NativeTransportEvent } from "@waylode/crypto";
import type { ApprovalTicket, SessionSnapshot } from "../src/protocol/types";

function makeTicket(id: string): ApprovalTicket {
  return {
    ticket_id: id,
    host_id: "host-1",
    session_id: "cc-sess-1",
    dedup_key: `cc-sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "cargo test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run cargo test",
    repo_label: "Waylode",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
  };
}

function makeAntigravityIdleSession(): SessionSnapshot {
  return {
    session_key: "agy:repo:1",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "antigravity",
    title: "Antigravity IDE Session",
    presence: "idle",
    fully_idle: true,
    capabilities: {
      harness: "antigravity",
      approval_channel: "native_only",
      supports_remote_approval: false,
      supports_active_steering: true,
      supports_idle_wake: false,
      ungated: true,
      queued_steering_ttl_sec: 7200,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
  };
}

function createHarness() {
  const sent: Array<Record<string, unknown>> = [];
  const urls: string[] = [];
  let activeSocket: EncryptedTunnelSocket | null = null;
  let scheduledTimers: Array<{ fn: () => void; ms: number }> = [];

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    now: () => 1_700_000_000_000,
    random: () => 0.5,
    scheduleTimer: (fn, ms) => {
      scheduledTimers.push({ fn, ms });
      return scheduledTimers.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer: () => {
      scheduledTimers = [];
    },
    transport: {
      protocol: "noise_ik_gptf_v1",
      connectEncrypted(url) {
        urls.push(url);
        const ws: EncryptedTunnelSocket = {
          sendEncryptedEvent(payload) {
            sent.push(payload);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        activeSocket = ws;
        return ws;
      },
    },
  });

  return {
    client,
    sent,
    urls,
    getSocket: () => activeSocket!,
    getTimers: () => scheduledTimers,
  };
}

describe("ControlPlaneClient state machine", () => {
  it("handles cursor_gap by requesting snapshot_resync_req and replacing state on inbox_snapshot", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();

    // Initial connect requests snapshot
    expect(sent.some((m) => m.type === "snapshot_resync_req")).toBe(true);
    sent.length = 0;

    // Seed a stale ticket
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 5,
      ticket: makeTicket("tkt-stale"),
    });
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-stale"]);

    // Relay reports cursor_gap
    client.applyEvent({
      type: "cursor_gap",
      current_epoch: 2,
      oldest_available_seq: 40,
      latest_seq: 55,
    });

    expect(client.getState().resyncing).toBe(true);
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().lastSeq).toBe(0);
    expect(sent).toContainEqual({
      type: "snapshot_resync_req",
      after_epoch: 2,
      after_seq: 0,
    });
    expect(client.getState().banners[0]?.kind).toBe("cursor_gap");

    // Authoritative host inbox_snapshot arrives with current open ticket
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 2,
      seq: 55,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [makeTicket("tkt-fresh")],
      probe_gaps: [],
    });

    expect(client.getState().resyncing).toBe(false);
    expect(client.getState().lastSeq).toBe(55);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-fresh"]);
  });

  it("emits a not_applied banner when an approval decision arrives late (Opus P0-1)", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 10,
      ticket: makeTicket("tkt-late"),
    });

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 11,
      ticket_id: "tkt-late",
      host_id: "host-1",
      outcome: "not_applied",
      reason: "User returned to desktop keyboard; prompt released to native terminal.",
      resolved_at: 1_700_000_050,
    });

    expect(client.getState().openTickets).toHaveLength(0);
    const banner = client.getState().banners[0];
    expect(banner?.kind).toBe("not_applied");
    expect(banner?.ticket_id).toBe("tkt-late");
    expect(banner?.message).toContain("User returned to desktop");
  });

  it("supports 2-step preview -> confirm steering and surfaces steering_expired for idle Antigravity", async () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [],
      probe_gaps: [],
    });

    const preview = await client.previewSteering({
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      text: "Check failing test",
    });
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);

    const confirm = await client.confirmSteering({
      request_id: preview.request_id,
      session_key: preview.session_key,
      expect_route: preview.expect_route,
      text: "Check failing test",
      signed: {
        host_id: "host-1",
        session_key: preview.session_key,
        request_id: preview.request_id,
        expect_route: preview.expect_route,
        text_sha256: "e".repeat(64),
        issued_at: 1_700_000_000,
        expires_at: 1_700_000_300,
        nonce: "nonce-agy-1",
        device_id: "ios-device-1",
        sig_p256_der_b64: "MEUCIQDagy==",
      },
    });
    expect(confirm.status).toBe("queued");
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "steering_confirm_req",
        request_id: "req-agy-1",
        expect_route: "queued_next_turn",
        signed: expect.objectContaining({
          text_sha256: "e".repeat(64),
          device_id: "ios-device-1",
        }),
      }),
    );

    // Rejects unsigned or mismatched steering confirm (Opus #23 P1)
    await expect(
      client.confirmSteering({
        request_id: "req-unsigned",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        text: "Injected text",
        signed: undefined as unknown as Parameters<ControlPlaneClient["confirmSteering"]>[0]["signed"],
      }),
    ).rejects.toThrow(/Opus #23 P1/i);

    client.applyEvent({
      type: "steering_expired",
      host_epoch: 1,
      seq: 2,
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      harness: "antigravity",
      message: "Queued steering message expired after 2h TTL without a new turn.",
    });

    expect(client.getState().banners[0]?.kind).toBe("steering_expired");
    expect(client.getState().banners[0]?.session_key).toBe("agy:repo:1");
  });

  it("evicts state and stops reconnecting immediately on close code 4003", () => {
    const { client, getSocket, getTimers } = createHarness();
    client.connect();
    getSocket().onopen?.();
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 1,
      ticket: makeTicket("tkt-1"),
    });

    getSocket().onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "device_revoked" });

    expect(client.getState().connectionState).toBe("revoked");
    expect(client.getState().openTickets).toHaveLength(0);
    expect(getTimers()).toHaveLength(0);
    expect(client.getState().banners[0]?.kind).toBe("revoked");
  });

  it("bounds jittered reconnect backoff strictly inside [250ms, 15000ms]", () => {
    for (let attempt = 0; attempt < 20; attempt++) {
      for (const r of [0, 0.25, 0.5, 0.99, 1]) {
        const delay = computeReconnectDelayMs(attempt, () => r);
        expect(delay).toBeGreaterThanOrEqual(RECONNECT_MIN_MS);
        expect(delay).toBeLessThanOrEqual(RECONNECT_MAX_MS);
      }
    }
  });
  it("closes prior socket on reconnect and ignores stale socket callbacks (zero duplicate timers)", () => {
    const sockets: Array<EncryptedTunnelSocket & { closedCount: number }> = [];
    const timers: Array<{ fn: () => void; ms: number }> = [];

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      scheduleTimer: (fn, ms) => {
        timers.push({ fn, ms });
        return timers.length as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: () => {},
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          const sock: EncryptedTunnelSocket & { closedCount: number } = {
            closedCount: 0,
            sendEncryptedEvent() {},
            close() {
              this.closedCount += 1;
            },
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          sockets.push(sock);
          return sock;
        },
      },
    });

    client.connect();
    expect(sockets).toHaveLength(1);
    const sock1 = sockets[0]!;

    client.connect();
    expect(sockets).toHaveLength(2);
    expect(sock1.closedCount).toBe(1);
    const sock2 = sockets[1]!;

    // Stale close/message/open from sock1 MUST be ignored and must not spawn reconnect timers.
    sock1.onclose?.({ code: 1006, reason: "stale_close" });
    sock1.onmessage?.({
      data: JSON.stringify({
        type: "approval_created",
        host_epoch: 1,
        seq: 1,
        ticket: makeTicket("stale-ticket"),
      }),
    });
    expect(timers).toHaveLength(0);
    expect(client.getState().openTickets).toHaveLength(0);

    // Active sock2 works normally
    sock2.onopen?.();
    expect(client.getState().connectionState).toBe("connected");
  });

  it("wires AppState foreground resume and NetInfo network changes to notifyForeground/notifyNetworkChanged", () => {
    const callbacks: {
      appState: ((state: string) => void) | null;
      netInfo: ((state: { type?: string; isConnected?: boolean; isInternetReachable?: boolean }) => void) | null;
    } = { appState: null, netInfo: null };
    let appStateRemoved = false;
    let netInfoRemoved = false;

    const calls: string[] = [];
    const cleanup = attachMobileLifecycleListeners(
      {
        notifyForeground: () => calls.push("foreground"),
        notifyNetworkChanged: () => calls.push("network"),
      },
      {
        appState: {
          currentState: "active",
          addEventListener(_event, listener) {
            callbacks.appState = listener;
            return {
              remove() {
                appStateRemoved = true;
              },
            };
          },
        },
        netInfo: {
          addEventListener(listener) {
            callbacks.netInfo = listener;
            return () => {
              netInfoRemoved = true;
            };
          },
        },
      },
    );

    // Transition active -> background -> active triggers notifyForeground once
    callbacks.appState?.("background");
    expect(calls).toEqual([]);
    callbacks.appState?.("active");
    expect(calls).toEqual(["foreground"]);

    // Transition inactive -> active also triggers notifyForeground
    callbacks.appState?.("inactive");
    callbacks.appState?.("active");
    expect(calls).toEqual(["foreground", "foreground"]);

    // Initial NetInfo snapshot does not trigger recycle; switching wifi -> cellular does
    callbacks.netInfo?.({ type: "wifi", isConnected: true, isInternetReachable: true });
    expect(calls).toEqual(["foreground", "foreground"]);
    callbacks.netInfo?.({ type: "cellular", isConnected: true, isInternetReachable: true });
    expect(calls).toEqual(["foreground", "foreground", "network"]);

    // Offline transition does not trigger recycle; coming back online does
    callbacks.netInfo?.({ type: "none", isConnected: false, isInternetReachable: false });
    expect(calls).toEqual(["foreground", "foreground", "network"]);
    callbacks.netInfo?.({ type: "wifi", isConnected: true, isInternetReachable: true });
    expect(calls).toEqual(["foreground", "foreground", "network", "network"]);

    cleanup();
    expect(appStateRemoved).toBe(true);
    expect(netInfoRemoved).toBe(true);
  });
});

describe("C1: Native Rust UniFFI transport adapter + Ed25519 signing + HTTPS/WSS enforcement", () => {
  it("enforces non-loopback https:// / wss:// only and allows http:// / ws:// strictly for loopback", () => {
    expect(() => assertSecureRelayUrl("https://relay.gitpulse.dev")).not.toThrow();
    expect(() => assertSecureRelayUrl("wss://relay.gitpulse.dev/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://127.0.0.1:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://127.0.0.1:8080/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://localhost:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://localhost:8080/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://[::1]:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://[::1]:8080/v1/tunnel/ws")).not.toThrow();

    for (const bad of [
      "ws://relay.gitpulse.dev/v1/tunnel/ws",
      "http://relay.gitpulse.dev",
      "ws://192.168.1.10:8080/v1/tunnel/ws",
      "http://127.0.0.2:8080",
      "ws://evil.localhost:8080/v1/tunnel/ws",
      "ftp://relay.gitpulse.dev",
      "",
    ]) {
      expect(() => assertSecureRelayUrl(bad)).toThrow(/SECURITY VIOLATION/i);
    }
  });

  it("delegates WebSocket carrier, Noise IK, heartbeats, epoch bump, and lifecycle callbacks to native Rust UniFFI transport", async () => {
    const calls: string[] = [];
    const sentToRust: string[] = [];
    const timers: Array<{ fn: () => void; ms: number }> = [];
    const nativeBus: { emit: ((ev: NativeTransportEvent) => void) | null } = { emit: null };

    const mockNativeCrypto: NoiseRelayCryptoFacade = {
      async signRelayRequest(method, requestUri) {
        calls.push(`sign:${method}:${requestUri}`);
        return {
          "X-GitPulse-Device": "ios-dev-42",
          "X-GitPulse-Timestamp": "1700000000000",
          "X-GitPulse-Signature": "ed25519SigB64==",
        };
      },
      async transportOpen(params) {
        calls.push(`open:${params.relay_base_url}:${params.host_id}:${params.initial_host_epoch}`);
        return { session_id: "native-sess-1" };
      },
      async transportSendEvent(sessionId, payloadJson) {
        calls.push(`send:${sessionId}`);
        sentToRust.push(payloadJson);
      },
      async transportNotifyForeground(sessionId) {
        calls.push(`fg:${sessionId}`);
      },
      async transportNotifyNetworkChanged(sessionId) {
        calls.push(`net:${sessionId}`);
      },
      async transportUpdateHostEpoch(sessionId, newEpoch) {
        calls.push(`epoch:${sessionId}:${newEpoch}`);
      },
      async transportClose(sessionId) {
        calls.push(`close:${sessionId}`);
      },
      addTransportListener(listener) {
        nativeBus.emit = listener;
        return {
          remove() {
            nativeBus.emit = null;
          },
        };
      },
    };

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 7,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        hostLabel: "Mac Studio",
        relayUrl: "wss://relay.gitpulse.dev",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
        deviceCertJson: '{"version":2,"device_id":"ios-dev-42"}',
      }),
      crypto: mockNativeCrypto,
    });
    expect(transport.managesLifecycle).toBe(true);

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      scheduleTimer: (fn, ms) => {
        timers.push({ fn, ms });
        return timers.length as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: () => {},
      transport,
    });
    client.connect();

    await new Promise((r) => setTimeout(r, 15));
    expect(calls).toContain("open:wss://relay.gitpulse.dev/v1/tunnel/ws:mac-studio-1:7");

    // Native Rust advances state: handshaking -> connected
    nativeBus.emit?.({ session_id: "native-sess-1", kind: "state", state: "handshaking" });
    expect(client.getState().connectionState).toBe("handshaking");

    nativeBus.emit?.({ session_id: "native-sess-1", kind: "state", state: "connected" });
    expect(client.getState().connectionState).toBe("connected");
    expect(sentToRust.some((s) => s.includes("snapshot_resync_req"))).toBe(true);

    // Native Rust delivers decrypted approval_created event
    nativeBus.emit?.({
      session_id: "native-sess-1",
      kind: "message",
      data: JSON.stringify({
        type: "approval_created",
        host_epoch: 7,
        seq: 2,
        ticket: makeTicket("tkt-e2ee-ok"),
      }),
    });
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-e2ee-ok"]);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(2);

    // Epoch bump via cursor_gap resets lastSeq to 0 and notifies native Rust
    nativeBus.emit?.({
      session_id: "native-sess-1",
      kind: "message",
      data: JSON.stringify({
        type: "cursor_gap",
        current_epoch: 8,
        oldest_available_seq: 1,
        latest_seq: 3,
      }),
    });
    expect(client.getState().hostEpoch).toBe(8);
    expect(client.getState().lastSeq).toBe(0);
    expect(calls).toContain("epoch:native-sess-1:8");

    // Lifecycle hooks forward directly to native Rust transport
    client.notifyForeground();
    client.notifyNetworkChanged();
    expect(calls).toContain("fg:native-sess-1");
    expect(calls).toContain("net:native-sess-1");

    // Transient native close does NOT spawn JS reconnect timers (native Rust owns backoff)
    nativeBus.emit?.({ session_id: "native-sess-1", kind: "close", code: 1006, reason: "heartbeat_timeout" });
    expect(client.getState().connectionState).toBe("disconnected");
    expect(timers).toHaveLength(0);

    // Close 4003 permanently revokes
    nativeBus.emit?.({ session_id: "native-sess-1", kind: "close", code: 4003, reason: "device_revoked" });
    expect(client.getState().connectionState).toBe("revoked");
    expect(client.getState().openTickets).toHaveLength(0);
    expect(base64ToUtf8(utf8ToBase64("test"))).toBe("test");
  });

  it("fails closed when transport is plaintext or native transport is unavailable", async () => {
    expect(
      () =>
        new ControlPlaneClient({
          relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
          deviceId: "ios-dev-1",
          transport: {
            connect: () => {
              throw new Error("plaintext");
            },
          } as unknown as ConstructorParameters<typeof ControlPlaneClient>[0]["transport"],
        }),
    ).toThrow(/SECURITY VIOLATION/i);

    expect(
      () =>
        new ControlPlaneClient({
          relayWsBaseUrl: "ws://relay.gitpulse.dev/v1/tunnel/ws",
          deviceId: "ios-dev-1",
          transport: createNoiseRelayTransport({
            relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
            getDeviceId: () => "ios-dev-1",
            getPairedHost: () => null,
            getHostEpoch: () => 0,
          }),
        }),
    ).toThrow(/SECURITY VIOLATION/i);

    const brokenCryptoTransport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "mac-1",
        remoteCertJson: '{"version":2}',
      }),
      // No mock crypto injected -> WaylodeCrypto native module is unavailable in Node/Vitest -> fails closed!
    });

    const closeReasons: string[] = [];
    const sock = brokenCryptoTransport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onclose = (ev) => closeReasons.push(ev.reason ?? "");
    sock.sendEncryptedEvent({ type: "ping", ts_ms: 1 });
    await new Promise((r) => setTimeout(r, 20));
    expect(closeReasons[0]).toBe("native_transport_unavailable");
  });
});
