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
  createInMemoryRevocationVersionStore,
  createNoiseRelayTransport,
  createSecureRevocationVersionStore,
  encodeHostStorageKey,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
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

    // Queued send before handshake completion must NOT emit plaintext JSON
    client.requestInboxSnapshot();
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

  it("persists min_revocation_version monotonically, rejects rollbacks, and never bumps on failed tunnelInitiatorNew", async () => {
    const backingStorage = new Map<string, string>();
    const secureStore = createSecureRevocationVersionStore({
      async getItemAsync(key) {
        return backingStorage.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        backingStorage.set(key, value);
      },
    });
    // Seed persisted minimum version 5 for host mac-studio-1
    await secureStore.setMinRevocationVersion("mac-studio-1", 5);

    let currentRevocationResp = {
      version: 4, // Rollback! (< 5)
      issued_at: 1_700_000_000,
      expires_at: 1_900_000_000,
      revoked_device_ids: [] as string[],
      identity_sig_b64: "sig==",
    };
    let shouldRejectInit = false;
    const seenMinVersions: number[] = [];
    let rawSocket: RawCarrierSocketLike | null = null;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
      }),
      revocationVersionStore: secureStore,
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return currentRevocationResp;
        },
      }),
      createRawSocket: () => {
        const sock: RawCarrierSocketLike = {
          send() {},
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
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew(params) {
          seenMinVersions.push(params.min_revocation_version);
          if (shouldRejectInit) {
            throw new Error("BadSignature: forged revocation list");
          }
          return { session_id: "sess-1", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return pt;
        },
        async tunnelDecrypt(_s, ct) {
          return ct;
        },
        async tunnelClose() {},
      },
    });

    // 1. Version 4 < persisted 5 -> rejected BEFORE tunnelInitiatorNew
    const errors1: unknown[] = [];
    const sock1 = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock1.onerror = (e) => errors1.push(e);
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(seenMinVersions).toHaveLength(0);
    expect(String(errors1[0])).toMatch(/rollback detected/i);
    expect(await secureStore.getMinRevocationVersion("mac-studio-1")).toBe(5);

    // 2. Version 8 arrives, but tunnelInitiatorNew rejects (e.g. bad signature) -> persisted MUST stay 5!
    currentRevocationResp = { ...currentRevocationResp, version: 8 };
    shouldRejectInit = true;
    const errors2: unknown[] = [];
    const sock2 = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock2.onerror = (e) => errors2.push(e);
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(seenMinVersions).toEqual([5]);
    expect(String(errors2[0])).toMatch(/BadSignature/i);
    expect(await secureStore.getMinRevocationVersion("mac-studio-1")).toBe(5);

    // 3. Version 7 arrives and tunnelInitiatorNew succeeds -> persisted advances to 7!
    currentRevocationResp = { ...currentRevocationResp, version: 7 };
    shouldRejectInit = false;
    const sock3 = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(seenMinVersions).toEqual([5, 5]);
    expect(await secureStore.getMinRevocationVersion("mac-studio-1")).toBe(7);
    expect(backingStorage.get("waylode.min_revocation_version.mac-studio-1")).toBe("7");
    sock3.close();
  });

  it("serializes crypto.tunnelDecrypt calls under concurrent socket.onmessage bursts", async () => {
    let rawSocket: RawCarrierSocketLike | null = null;
    let inFlightDecrypts = 0;
    let maxConcurrentDecrypts = 0;
    const decryptedOrder: string[] = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 2,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
      }),
      revocationVersionStore: createInMemoryRevocationVersionStore(),
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return validRevocationsResp;
        },
      }),
      createRawSocket: () => {
        const sock: RawCarrierSocketLike = {
          send() {},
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
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "sess-serial", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return pt;
        },
        async tunnelDecrypt(_s, ciphertextB64) {
          inFlightDecrypts += 1;
          maxConcurrentDecrypts = Math.max(maxConcurrentDecrypts, inFlightDecrypts);
          // Deliberately make frame 1 slower than frame 2 to prove serialization.
          const delayMs = ciphertextB64.startsWith("slow:") ? 30 : 2;
          await new Promise((r) => setTimeout(r, delayMs));
          inFlightDecrypts -= 1;
          return ciphertextB64.replace(/^(slow|fast):/, "");
        },
        async tunnelClose() {},
      },
    });

    const sock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onmessage = (ev) => {
      const parsed = JSON.parse(ev.data) as { seq: number };
      decryptedOrder.push(`seq-${parsed.seq}`);
    };
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:2",
        handshake_resp_b64: "resp==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    const mkFrame = (seq: number, prefix: "slow" | "fast") =>
      JSON.stringify({
        v: 1,
        frame_id: `mac-studio-1:2:${seq}`,
        stream_id: "mac-studio-1:2",
        seq,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "control",
        ciphertext_b64: `${prefix}:${utf8ToBase64(JSON.stringify({ type: "ping", seq }))}`,
      });

    // Fire 3 frames synchronously in a single burst (first is slow, second & third are fast).
    rawSocket!.onmessage?.({ data: mkFrame(1, "slow") });
    rawSocket!.onmessage?.({ data: mkFrame(2, "fast") });
    rawSocket!.onmessage?.({ data: mkFrame(3, "fast") });

    await new Promise((r) => setTimeout(r, 80));
    expect(maxConcurrentDecrypts).toBe(1);
    expect(decryptedOrder).toEqual(["seq-1", "seq-2", "seq-3"]);
    sock.close();
  });

  it("uses collision-free host storage keys, rejects malformed persisted floors, and serializes concurrent floor updates", async () => {
    expect(encodeHostStorageKey("alpha:beta")).not.toBe(encodeHostStorageKey("alpha_beta"));
    expect(encodeHostStorageKey("mac-studio-1")).toBe("waylode.min_revocation_version.mac-studio-1");

    // Malformed floor string with trailing garbage must fail closed.
    const corruptedBacking = new Map<string, string>([
      [encodeHostStorageKey("mac-corrupt"), "0junk"],
    ]);
    const corruptStore = createSecureRevocationVersionStore({
      async getItemAsync(key) {
        return corruptedBacking.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        corruptedBacking.set(key, value);
      },
    });
    await expect(corruptStore.getMinRevocationVersion("mac-corrupt")).rejects.toThrow(
      /Corrupted persisted min_revocation_version/i,
    );

    // Concurrent updates with slow higher write vs fast lower write must never lower the persisted floor.
    const backing = new Map<string, string>();
    const store = createSecureRevocationVersionStore({
      async getItemAsync(key) {
        return backing.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        const delayMs = value === "10" ? 25 : 2;
        await new Promise((r) => setTimeout(r, delayMs));
        backing.set(key, value);
      },
    });
    await Promise.all([
      store.setMinRevocationVersion("host-race", 10),
      store.setMinRevocationVersion("host-race", 4),
    ]);
    expect(await store.getMinRevocationVersion("host-race")).toBe(10);
    expect(backing.get(encodeHostStorageKey("host-race"))).toBe("10");
  });

  it("persists revocation floor via crypto secure metadata backend across transport restarts", async () => {
    const nativeKeychain = new Map<string, string>();
    let revVersion = 9;
    const makeTransport = () => {
      let sockRef: RawCarrierSocketLike | null = null;
      const transport = createNoiseRelayTransport({
        relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        getDeviceId: () => "ios-dev-42",
        getHostEpoch: () => 3,
        getPairedHost: () => ({
          hostId: "mac-persist",
          remoteCertJson: '{"version":2,"device_id":"mac-persist"}',
        }),
        fetchImpl: async () => ({
          ok: true,
          status: 200,
          async json() {
            return { ...validRevocationsResp, version: revVersion };
          },
        }),
        createRawSocket: () => {
          const sock: RawCarrierSocketLike = {
            send() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          sockRef = sock;
          return sock;
        },
        crypto: {
          async signRelayRequest() {
            return {
              "X-GitPulse-Device": "ios-dev-42",
              "X-GitPulse-Timestamp": "1700000000000",
              "X-GitPulse-Signature": "sig==",
            };
          },
          async tunnelInitiatorNew() {
            return { session_id: "sess-p", handshake_init_b64: "init==" };
          },
          async tunnelHandshakeComplete(sessionId) {
            return { session_id: sessionId, handshake_hash_b64: "hash==" };
          },
          async tunnelEncrypt(_s, pt) {
            return pt;
          },
          async tunnelDecrypt(_s, ct) {
            return ct;
          },
          async tunnelClose() {},
          async getSecureMetadataItem(key) {
            return nativeKeychain.get(key) ?? null;
          },
          async setSecureMetadataItem(key, value) {
            nativeKeychain.set(key, value);
          },
        },
      });
      return { transport, getRawSocket: () => sockRef };
    };

    // First run persists version 9 to nativeKeychain.
    const run1 = makeTransport();
    const s1 = run1.transport.connectEncrypted("/v1/tunnel/ws?role=client");
    await new Promise((r) => setTimeout(r, 10));
    run1.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(nativeKeychain.get(encodeHostStorageKey("mac-persist"))).toBe("9");
    s1.close();

    // Simulated restart (fresh transport instance): version 8 must be rejected!
    revVersion = 8;
    const run2 = makeTransport();
    const errors: unknown[] = [];
    const s2 = run2.transport.connectEncrypted("/v1/tunnel/ws?role=client");
    s2.onerror = (e) => errors.push(e);
    await new Promise((r) => setTimeout(r, 10));
    run2.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(String(errors[0])).toMatch(/rollback detected/i);
  });

  it("preserves hostEpoch and lastSeq when chunked session_delta or approval_created omits cursor fields", () => {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => ({
          sendEncryptedEvent() {},
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        }),
      },
    });

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 7,
      seq: 42,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });

    // Simulate Rust wire events emitted by chunk_inbox_snapshot (no host_epoch / seq fields).
    client.applyEvent({
      type: "session_delta",
      session: {
        session_key: "sess-chunk-1",
        host_id: "host-1",
        harness: "claude",
        repo_label: "Waylode",
        cwd: "/repo",
        status: "running",
        updated_at_ms: 1_700_000_000_000,
      },
    } as unknown as Parameters<ControlPlaneClient["applyEvent"]>[0]);

    client.applyEvent({
      type: "approval_created",
      ticket: makeTicket("tk-chunk-1"),
    } as unknown as Parameters<ControlPlaneClient["applyEvent"]>[0]);

    const state = client.getState();
    expect(state.hostEpoch).toBe(7);
    expect(state.lastSeq).toBe(42);
    expect(state.sessions).toHaveLength(1);
    expect(state.openTickets).toHaveLength(1);
  });

  it("closes the newly created native handshake session if rollback-floor persistence rejects", async () => {
    let rawSocket: RawCarrierSocketLike | null = null;
    const closedSessions: string[] = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 2,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: JSON.stringify({ device_id: "mac-studio-1" }),
      }),
      revocationVersionStore: {
        async getMinRevocationVersion() {
          return 1;
        },
        async setMinRevocationVersion() {
          throw new Error("Keychain write failed");
        },
      },
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return {
            version: 5,
            issued_at: 1700000000,
            expires_at: 1700003600,
            revoked_device_ids: [],
            identity_sig_b64: "valid-sig==",
          };
        },
      }),
      createRawSocket: () => {
        const sock: RawCarrierSocketLike = {
          send() {},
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
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "leaked-sess-99", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return pt;
        },
        async tunnelDecrypt(_s, ct) {
          return ct;
        },
        async tunnelClose(sessionId) {
          closedSessions.push(sessionId);
        },
      },
    });

    const errors: unknown[] = [];
    const sock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onerror = (e) => errors.push(e);
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 20));

    expect(closedSessions).toEqual(["leaked-sess-99"]);
    expect(String(errors[0])).toMatch(/Keychain write failed/);
  });
});
