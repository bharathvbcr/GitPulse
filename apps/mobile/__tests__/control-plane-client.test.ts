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
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import type { ApprovalTicket, SessionSnapshot } from "../src/protocol/types";
import { resolveSteeringHostId } from "../src/state/ControlPlaneContext";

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
    expect(sent).toContainEqual({
      type: "snapshot_resync_req",
      after_epoch: 2,
      after_seq: 5,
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

    const previewPromise = client.previewSteering({
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      text: "Check failing test",
    });
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "steering_preview_req",
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
      }),
    );
    client.applyEvent({
      type: "steering_preview_resp",
      payload: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        delivery_mode: "queued_next_turn",
        queued_ttl_sec: 7200,
      },
    });
    const preview = await previewPromise;
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);

    const confirmPromise = client.confirmSteering({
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
    client.applyEvent({
      type: "steering_confirm_resp",
      payload: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        status: "queued",
        route_used: "queued_next_turn",
        expires_at: 1_700_007_200,
        reason: "Queued (next turn) — 2h TTL.",
      },
    });
    const confirm = await confirmPromise;
    expect(confirm.status).toBe("queued");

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
});

describe("C1: Fail-closed Noise IK E2EE + Ed25519 signing + HTTPS/WSS enforcement", () => {
  const validRevocationsResp = {
    version: 1,
    issued_at: 1_700_000_000,
    expires_at: 1_900_000_000,
    revoked_device_ids: ["revoked-dev-1"],
    identity_sig_b64: "ed25519RevocationSig==",
  };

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

  it("completes 2-step Noise IK bound to <host_id>:<host_epoch>, signs WS/HTTP with Ed25519, encrypts OuterFrames, and rejects plaintext", async () => {
    const capturedHeaders: Array<Record<string, string>> = [];
    const capturedUrls: string[] = [];
    const fetchedHeaders: Array<Record<string, string>> = [];
    const rawSent: string[] = [];
    const tunnelCalls: string[] = [];
    let rawSocket: RawCarrierSocketLike | null = null;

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
      fetchImpl: async (_url, init) => {
        fetchedHeaders.push(init.headers);
        return {
          ok: true,
          status: 200,
          async json() {
            return validRevocationsResp;
          },
        };
      },
      createRawSocket: (url, headers) => {
        capturedUrls.push(url);
        capturedHeaders.push(headers);
        const sock: RawCarrierSocketLike = {
          send(data) {
            rawSent.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSocket = sock;
        return sock;
      },
      crypto: {
        async signRelayRequest(method, requestUri) {
          tunnelCalls.push(`sign:${method}:${requestUri}`);
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "ed25519SigB64==",
          };
        },
        async tunnelInitiatorNew(params) {
          tunnelCalls.push(`init:${params.stream_id}:${params.host_epoch}`);
          expect(params.stream_id).toBe("mac-studio-1:7");
          expect(params.host_epoch).toBe(7);
          return { session_id: "noise-sess-99", handshake_init_b64: "noiseInitPayload==" };
        },
        async tunnelHandshakeComplete(sessionId, msg2B64) {
          tunnelCalls.push(`complete:${sessionId}:${msg2B64}`);
          return { session_id: sessionId, handshake_hash_b64: "hashB64==" };
        },
        async tunnelEncrypt(sessionId, plaintextB64) {
          tunnelCalls.push(`enc:${sessionId}`);
          return `enc(${plaintextB64})`;
        },
        async tunnelDecrypt(sessionId, ciphertextB64) {
          tunnelCalls.push(`dec:${sessionId}`);
          return ciphertextB64.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose(sessionId) {
          tunnelCalls.push(`close:${sessionId}`);
        },
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      transport,
    });
    client.connect();

    await new Promise((r) => setTimeout(r, 15));
    expect(capturedUrls[0]).toBe(
      "wss://relay.gitpulse.dev/v1/tunnel/ws?role=client&after_epoch=0&after_seq=0",
    );
    expect(capturedHeaders[0]).toMatchObject({
      "X-GitPulse-Device": "ios-dev-42",
      "X-GitPulse-Signature": "ed25519SigB64==",
    });

    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(fetchedHeaders[0]).toMatchObject({
      "X-GitPulse-Device": "ios-dev-42",
      "X-GitPulse-Signature": "ed25519SigB64==",
    });
    expect(tunnelCalls).toContain("init:mac-studio-1:7:7");
    expect(client.getState().connectionState).toBe("connecting");

    const initFrame = JSON.parse(rawSent[0]!) as Record<string, unknown>;
    expect(initFrame.type).toBe("noise_ik_init");
    expect(initFrame.stream_id).toBe("mac-studio-1:7");
    expect(initFrame.handshake_init_b64).toBe("noiseInitPayload==");

    // Send before handshake completion must fail closed and NOT emit plaintext JSON
    expect(() => client.requestInboxSnapshot()).toThrow(/Tunnel connection is closed/i);
    await new Promise((r) => setTimeout(r, 10));
    expect(rawSent).toHaveLength(1);

    // Complete Noise IK handshake
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:7",
        handshake_resp_b64: "noiseRespMsg2==",
      }),
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(tunnelCalls).toContain("complete:noise-sess-99:noiseRespMsg2==");
    expect(client.getState().connectionState).toBe("connected");
    // Outbound frames are strictly encrypted GPTF v1 OuterFrames (never raw JSON)
    expect(rawSent.length).toBeGreaterThanOrEqual(2);
    for (const wireFrameRaw of rawSent.slice(1)) {
      expect(wireFrameRaw).not.toContain("snapshot_resync_req");
      const outer = JSON.parse(wireFrameRaw) as Record<string, unknown>;
      expect(outer.v).toBe(1);
      expect(outer.stream_id).toBe("mac-studio-1:7");
      expect(String(outer.ciphertext_b64)).toMatch(/^enc\(/);
    }

    // Plaintext inbound control event must be rejected (never applied to state)
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "approval_created",
        host_epoch: 7,
        seq: 1,
        ticket: makeTicket("forged-plaintext"),
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().openTickets).toHaveLength(0);

    // Encrypted OuterFrame with mismatched stream_id must also be rejected
    const badStreamPlain = JSON.stringify({
      type: "approval_created",
      host_epoch: 7,
      seq: 1,
      ticket: makeTicket("wrong-stream"),
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "other:1",
        stream_id: "mac-studio-1:99",
        seq: 1,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "approval",
        ciphertext_b64: `enc(${utf8ToBase64(badStreamPlain)})`,
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().openTickets).toHaveLength(0);

    // Valid encrypted OuterFrame decrypts & updates state
    const validPlain = JSON.stringify({
      type: "approval_created",
      host_epoch: 7,
      seq: 2,
      ticket: makeTicket("tkt-e2ee-ok"),
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "mac-studio-1:7:2",
        stream_id: "mac-studio-1:7",
        seq: 2,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "approval",
        ciphertext_b64: `enc(${utf8ToBase64(validPlain)})`,
      }),
    });
    await new Promise((r) => setTimeout(r, 15));
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-e2ee-ok"]);
    expect(base64ToUtf8("dGVzdA==")).toBe("test");
  });

  it("fails closed when transport is plaintext, native crypto is unavailable, or signing fails", async () => {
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

    let rawSocketOpened = false;
    const brokenCryptoTransport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "mac-1",
        remoteCertJson: '{"version":2}',
      }),
      createRawSocket: () => {
        rawSocketOpened = true;
        throw new Error("must not open raw socket when native crypto fails");
      },
      // No mock crypto injected -> WaylodeCrypto native module is unavailable in Node/Vitest -> fails closed!
    });

    const closeReasons: string[] = [];
    const sock = brokenCryptoTransport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onclose = (ev) => closeReasons.push(ev.reason ?? "");
    sock.sendEncryptedEvent({ type: "ping", ts_ms: 1 });
    await new Promise((r) => setTimeout(r, 20));
    expect(rawSocketOpened).toBe(false);
    expect(closeReasons[0]).toBe("relay_auth_sign_failed");
  });
});

describe("Fail-closed transport guards and local RPC hooks", () => {
  function createTimerHarness(rpcTimeoutMs = 15_000) {
    const sent: Array<Record<string, unknown>> = [];
    let activeSocket: EncryptedTunnelSocket | null = null;
    let nextTimerId = 1;
    const timers = new Map<number, { fn: () => void; ms: number }>();

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      rpcTimeoutMs,
      now: () => 1_700_000_000_000,
      random: () => 0.5,
      scheduleTimer: (fn, ms) => {
        const id = nextTimerId++;
        timers.set(id, { fn, ms });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        timers.delete(id as unknown as number);
      },
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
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
      timers,
      getSocket: () => activeSocket!,
    };
  }

  function makeSignedApproval(ticketId: string) {
    return {
      host_id: "host-1",
      ticket_id: ticketId,
      input_sha256: "a".repeat(64),
      decision: "allow_once" as const,
      nonce: `nonce-${ticketId}`,
      issued_at: 1_700_000_000,
      expires_at: 1_700_001_800,
      device_id: "ios-device-1",
      sig_p256_der_b64: "MEUCIQDfakep256sig==",
    };
  }

  function makeSignedSteering(requestId: string) {
    return {
      host_id: "host-1",
      session_key: "claude:repo:1",
      request_id: requestId,
      expect_route: "peer_inbox",
      text_sha256: "b".repeat(64),
      issued_at: 1_700_000_000,
      expires_at: 1_700_000_300,
      nonce: `nonce-${requestId}`,
      device_id: "ios-device-1",
      sig_p256_der_b64: "MEUCIQDsteering==",
    };
  }

  it("throws immediately on sendControlFrame when disconnected and rejects in-flight RPCs on socket.onclose", async () => {
    const { client, sent, getSocket } = createTimerHarness();

    // Disconnected before connect()
    expect(() => client.requestInboxSnapshot()).toThrow(/Tunnel connection is closed/i);
    await expect(
      client.previewSteering({
        request_id: "req-offline",
        session_key: "claude:repo:1",
        text: "hello",
      }),
    ).rejects.toThrow(/Tunnel connection is closed/i);
    await expect(client.submitApprovalDecision(makeSignedApproval("tkt-offline"))).rejects.toThrow(
      /Tunnel connection is closed/i,
    );
    expect(sent).toHaveLength(0);

    // Connect and put all 3 RPC types in flight
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    const pPreview = client.previewSteering({
      request_id: "req-inflight-1",
      session_key: "claude:repo:1",
      text: "hello",
    });
    const pConfirm = client.confirmSteering({
      request_id: "req-inflight-2",
      session_key: "claude:repo:1",
      expect_route: "peer_inbox",
      text: "hello",
      signed: makeSignedSteering("req-inflight-2"),
    });
    const pApproval = client.submitApprovalDecision(makeSignedApproval("tkt-inflight-1"));

    // Tunnel drops mid-flight -> all pending promises reject immediately
    getSocket().onclose?.({ code: 1006, reason: "network_drop" });

    await expect(pPreview).rejects.toThrow(/Tunnel connection closed/i);
    await expect(pConfirm).rejects.toThrow(/Tunnel connection closed/i);
    await expect(pApproval).rejects.toThrow(/Tunnel connection closed/i);
  });

  it("resolves submitApprovalDecision with host ApprovalResolvedEvent and rejects on timeout", async () => {
    const { client, timers, getSocket } = createTimerHarness(15_000);
    client.connect();
    getSocket().onopen?.();

    const pApplied = client.submitApprovalDecision(makeSignedApproval("tkt-ok"));
    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 20,
      ticket_id: "tkt-ok",
      host_id: "host-1",
      outcome: "applied",
      applied_decision: "allow_once",
      resolved_by: "ios-device-1",
      resolved_at: 1_700_000_010,
    });
    const resolved = await pApplied;
    expect(resolved.outcome).toBe("applied");
    expect(resolved.applied_decision).toBe("allow_once");
    expect(timers.size).toBe(0);

    // Timeout case
    const pTimeout = client.submitApprovalDecision(makeSignedApproval("tkt-timeout"));
    expect(timers.size).toBe(1);
    const [timerEntry] = [...timers.values()];
    expect(timerEntry!.ms).toBe(15_000);
    timerEntry!.fn();
    await expect(pTimeout).rejects.toThrow(/timed out/i);
  });

  it("revokes device via signed relay REST DELETE /v1/devices/{id} without optimistic pairedDevices write", async () => {
    const restCalls: Array<{ url: string; method: string; headers: Record<string, string> }> = [];
    let shouldFail = false;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 1,
      getPairedHost: () => null,
      fetchImpl: async (url, init) => {
        restCalls.push({ url, method: init.method, headers: init.headers });
        if (shouldFail) {
          return {
            ok: false,
            status: 503,
            async json() {
              return { error: "unavailable", message: "Relay temporarily unavailable" };
            },
          };
        }
        return {
          ok: true,
          status: 204,
          async json() {
            throw new Error("204 No Content must not call json()");
          },
        };
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "ed25519Sig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "s", handshake_init_b64: "i" };
        },
        async tunnelHandshakeComplete() {
          return { session_id: "s", handshake_hash_b64: "h" };
        },
        async tunnelEncrypt() {
          return "c";
        },
        async tunnelDecrypt() {
          return "p";
        },
        async tunnelClose() {},
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      transport,
    });

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      paired_devices: [
        {
          device_id: "old-phone-1",
          name: "Old iPhone",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_900_000_000,
          revoked: false,
        },
      ],
    });

    // Relay 204 succeeds, signed DELETE /v1/devices/old-phone-1 is sent, and local state is NOT optimistically mutated
    await client.revokeDevice("old-phone-1");
    expect(restCalls).toHaveLength(1);
    expect(restCalls[0]!.method).toBe("DELETE");
    expect(restCalls[0]!.url).toBe("https://relay.gitpulse.dev/v1/devices/old-phone-1");
    expect(restCalls[0]!.headers["X-GitPulse-Signature"]).toBe("ed25519Sig==");
    expect(client.getState().pairedDevices[0]!.revoked).toBe(false);

    // Relay error rejects cleanly
    shouldFail = true;
    await expect(client.revokeDevice("old-phone-1")).rejects.toThrow(
      /Relay temporarily unavailable/i,
    );
  });

  it("refuses sendPtyInput when tunnel is disconnected even with valid consent and biometric step-up", () => {
    const { client } = createTimerHarness();
    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 1,
      grant: {
        session_key: "pty:sess:1",
        host_id: "host-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: 1_699_999_990_000,
        expires_at_ms: 1_700_000_060_000,
        audit_id: "aud-1",
      },
    });

    expect(() =>
      client.sendPtyInput("pty:sess:1", "bHMK", 1_699_999_995_000),
    ).toThrow(/Tunnel connection is closed/i);
  });

  it("resolveSteeringHostId uses session.host_id or pairedHost.hostId and throws when neither is present", () => {
    expect(
      resolveSteeringHostId(
        { session_key: "claude:1", host_id: "mac-studio-1" },
        null,
      ),
    ).toBe("mac-studio-1");

    expect(
      resolveSteeringHostId(
        { session_key: "claude:1", host_id: undefined },
        { hostId: "macbook-pro-1", remoteCertJson: "{}" },
      ),
    ).toBe("macbook-pro-1");

    expect(() =>
      resolveSteeringHostId({ session_key: "claude:1", host_id: undefined }, null),
    ).toThrow(/missing host_id/i);
  });
});
