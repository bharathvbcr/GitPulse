import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  computeReconnectDelayMs,
  ControlPlaneClient,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type ControlPlaneTransport,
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
import { resolveAuthoritativeHostId } from "../src/state/ControlPlaneContext";

const MOBILE_ROOT = path.resolve(__dirname, "..");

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

function createHarness(transportOverrides: Partial<ControlPlaneTransport> = {}) {
  const sent: Array<Record<string, unknown>> = [];
  const urls: string[] = [];
  let activeSocket: EncryptedTunnelSocket | null = null;
  const scheduledTimers = new Map<number, { fn: () => void; ms: number }>();
  let nextTimerId = 1;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    rpcTimeoutMs: 5_000,
    now: () => 1_700_000_000_000,
    random: () => 0.5,
    scheduleTimer: (fn, ms) => {
      const id = nextTimerId++;
      scheduledTimers.set(id, { fn, ms });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer: (id) => {
      scheduledTimers.delete(id as unknown as number);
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
      ...transportOverrides,
    },
  });

  return {
    client,
    sent,
    urls,
    getSocket: () => activeSocket!,
    getTimers: () => Array.from(scheduledTimers.values()),
    flushNextTimer: () => {
      const first = scheduledTimers.entries().next();
      if (first.done) return null;
      const [id, entry] = first.value;
      scheduledTimers.delete(id);
      entry.fn();
      return entry.ms;
    },
  };
}

describe("ControlPlaneClient state machine & wire.rs contract", () => {
  it("handles cursor_gap by requesting canonical snapshot_resync_req and replacing state on inbox_snapshot", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();

    // Initial connect requests snapshot with canonical { type: "snapshot_resync_req", request_id }
    expect(sent).toHaveLength(1);
    expect(sent[0]).toEqual({
      type: "snapshot_resync_req",
      request_id: "resync_1",
    });
    sent.length = 0;

    // Seed a stale ticket (canonical approval_created has no cursor fields)
    client.applyEvent({
      type: "approval_created",
      ticket: makeTicket("tkt-stale"),
    });
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-stale"]);
    expect(client.getState().hostEpoch).toBe(0);
    expect(client.getState().lastSeq).toBe(0);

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
      request_id: "resync_2",
    });
    expect(client.getState().banners[0]?.kind).toBe("cursor_gap");

    // Authoritative host inbox_snapshot arrives matching wire.rs (`open_approvals`, `host_id`, `generated_at_ms`)
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "mac-studio-1",
      host_epoch: 2,
      seq: 55,
      sessions: [makeAntigravityIdleSession()],
      open_approvals: [makeTicket("tkt-fresh")],
      generated_at_ms: 1_700_000_000_000,
    });

    expect(client.getState().resyncing).toBe(false);
    expect(client.getState().hostId).toBe("mac-studio-1");
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().lastSeq).toBe(55);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-fresh"]);
  });

  it("emits a not_applied banner from canonical approval_resolved without mutating cursor (Opus P0-1)", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 3,
      seq: 10,
      sessions: [],
      open_approvals: [makeTicket("tkt-late")],
      generated_at_ms: 1_700_000_000_000,
    });

    client.applyEvent({
      type: "approval_resolved",
      resolved: {
        ticket_id: "tkt-late",
        host_id: "host-1",
        outcome: "not_applied",
        reason: "User returned to desktop keyboard; prompt released to native terminal.",
        resolved_at: 1_700_000_050,
      },
    });

    expect(client.getState().openTickets).toHaveLength(0);
    expect(client.getState().hostEpoch).toBe(3);
    expect(client.getState().lastSeq).toBe(10);
    const banner = client.getState().banners[0];
    expect(banner?.kind).toBe("not_applied");
    expect(banner?.ticket_id).toBe("tkt-late");
    expect(banner?.message).toContain("User returned to desktop");
  });

  it("sends wrapped steering_preview_req/steering_confirm_req and resolves only on matching host responses", async () => {
    const { client, sent, getSocket, flushNextTimer } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_approvals: [],
      generated_at_ms: 1_700_000_000_000,
    });

    // Step 1: previewSteering sends wrapped steering_preview_req and awaits host steering_preview_resp
    const previewPromise = client.previewSteering({
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      text: "Check failing test",
    });
    expect(sent).toContainEqual({
      type: "steering_preview_req",
      req: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        text: "Check failing test",
      },
    });

    // Simulate real host wire frame arriving over tunnel
    getSocket().onmessage?.({
      data: JSON.stringify({
        type: "steering_preview_resp",
        resp: {
          request_id: "req-agy-1",
          session_key: "agy:repo:1",
          expect_route: "queued_next_turn",
          delivery_mode: "queued_next_turn",
          queued_ttl_sec: 7200,
          confirm_token: "ctok-1",
        },
      }),
    });
    const preview = await previewPromise;
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);
    expect(preview.confirm_token).toBe("ctok-1");

    // Step 2: confirmSteering sends wrapped steering_confirm_req and awaits host steering_confirm_resp
    const confirmPromise = client.confirmSteering({
      request_id: preview.request_id,
      session_key: preview.session_key,
      expect_route: preview.expect_route,
      text: "Check failing test",
      confirm_token: preview.confirm_token,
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
    expect(sent).toContainEqual({
      type: "steering_confirm_req",
      req: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        text: "Check failing test",
        confirm_token: "ctok-1",
        signed: expect.objectContaining({
          text_sha256: "e".repeat(64),
          device_id: "ios-device-1",
        }),
      },
    });

    getSocket().onmessage?.({
      data: JSON.stringify({
        type: "steering_confirm_resp",
        resp: {
          request_id: "req-agy-1",
          session_key: "agy:repo:1",
          status: "queued",
          route_used: "queued_next_turn",
          expires_at: 1_700_007_200,
          reason: "Queued in host mailbox",
        },
      }),
    });
    const confirm = await confirmPromise;
    expect(confirm.status).toBe("queued");
    expect(confirm.route_used).toBe("queued_next_turn");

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

    // Rejects pending preview on timeout
    const timeoutPromise = client.previewSteering({
      request_id: "req-timeout",
      session_key: "agy:repo:1",
      text: "Will time out",
    });
    expect(flushNextTimer()).toBe(5_000);
    await expect(timeoutPromise).rejects.toThrow(/timed out/i);

    // Canonical steering_expired frame emits banner without mutating cursor
    client.applyEvent({
      type: "steering_expired",
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      expired_at: 1_700_007_200,
    });
    expect(client.getState().hostEpoch).toBe(1);
    expect(client.getState().lastSeq).toBe(1);
    expect(client.getState().banners[0]?.kind).toBe("steering_expired");
    expect(client.getState().banners[0]?.session_key).toBe("agy:repo:1");
  });

  it("streams pty_output via data_b64 and emits pty_input with consent_grant_id after Desktop consent + biometric step-up", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    const receivedChunks: Array<{ sessionKey: string; dataB64: string }> = [];
    const unsub = client.subscribePtyOutput((sessionKey, dataB64) => {
      receivedChunks.push({ sessionKey, dataB64 });
    });

    getSocket().onmessage?.({
      data: JSON.stringify({
        type: "pty_output",
        session_key: "claude:repo:1",
        chunk_seq: 1,
        data_b64: utf8ToBase64("hello terminal\n"),
      }),
    });
    expect(receivedChunks).toEqual([
      { sessionKey: "claude:repo:1", dataB64: utf8ToBase64("hello terminal\n") },
    ]);
    unsub();

    // Blocked without Desktop consent (Opus P0-7)
    expect(() =>
      client.sendPtyInput("claude:repo:1", utf8ToBase64("ls\n"), 1_700_000_000_000),
    ).toThrow(/Opus P0-7/i);
    expect(sent).toHaveLength(0);

    // Unlocked with valid Desktop consent + biometric step-up -> emits canonical consent_grant_id
    client.setPtyConsentGrant({
      session_key: "claude:repo:1",
      host_id: "host-1",
      device_id: "ios-device-1",
      scope: "pty.input",
      granted_at_ms: 1_699_999_990_000,
      expires_at_ms: 1_700_000_060_000,
      audit_id: "grant-xyz-99",
    });
    client.sendPtyInput("claude:repo:1", utf8ToBase64("ls\n"), 1_699_999_995_000);
    expect(sent).toEqual([
      {
        type: "pty_input",
        session_key: "claude:repo:1",
        consent_grant_id: "grant-xyz-99",
        data_b64: utf8ToBase64("ls\n"),
      },
    ]);
  });

  it("handles canonical revocation_list_update via event.list and revokes devices via signed DELETE /v1/devices/{id}", async () => {
    const restCalls: Array<{ method: string; path: string }> = [];
    const { client, sent, getSocket } = createHarness({
      async fetchJson<TResponse>(method: string, reqPath: string) {
        restCalls.push({ method, path: reqPath });
        return undefined as TResponse;
      },
    });
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.setPairedDevices([
      {
        device_id: "ios-device-1",
        name: "My iPhone",
        kind: "mobile",
        hardware_backed: true,
        expires_at: 1_900_000_000,
        revoked: false,
      },
      {
        device_id: "lost-ipad-2",
        name: "Lost iPad",
        kind: "mobile",
        hardware_backed: true,
        expires_at: 1_900_000_000,
        revoked: false,
      },
    ]);

    // Revoking another device calls DELETE /v1/devices/{deviceId} and NEVER emits device_revoke_req
    await client.revokeDevice("lost-ipad-2");
    expect(restCalls).toEqual([{ method: "DELETE", path: "/v1/devices/lost-ipad-2" }]);
    expect(sent.some((m) => m.type === "device_revoke_req")).toBe(false);
    expect(
      client.getState().pairedDevices.find((d) => d.device_id === "lost-ipad-2")?.revoked,
    ).toBe(true);

    // Inbound canonical revocation_list_update (`event.list`) containing self evicts immediately
    client.applyEvent({
      type: "revocation_list_update",
      list: {
        version: 4,
        issued_at: 1_700_000_000,
        expires_at: 1_700_086_400,
        revoked_device_ids: ["lost-ipad-2", "ios-device-1"],
        identity_sig_b64: "sigRevList==",
      },
    });
    expect(client.getState().connectionState).toBe("revoked");
    expect(client.getState().banners[0]?.kind).toBe("revoked");
  });

  it("evicts state and stops reconnecting immediately on close code 4003", () => {
    const { client, getSocket, getTimers } = createHarness();
    client.connect();
    getSocket().onopen?.();
    client.applyEvent({
      type: "approval_created",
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

  it("resolves authoritative host_id fail-closed without local-host fallback and has zero duplicated ControlPlaneEvent in mobile", () => {
    expect(
      resolveAuthoritativeHostId({ pairedHostId: "mac-paired-1", snapshotHostId: "mac-snap-2" }),
    ).toBe("mac-paired-1");
    expect(
      resolveAuthoritativeHostId({ pairedHostId: null, snapshotHostId: "mac-snap-2" }),
    ).toBe("mac-snap-2");
    expect(() =>
      resolveAuthoritativeHostId({ pairedHostId: null, snapshotHostId: null }),
    ).toThrow(/Fail-closed/i);

    const ctxSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    expect(ctxSrc).not.toContain('"local-host"');

    const typesSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/protocol/types.ts"),
      "utf8",
    );
    expect(typesSrc).toContain('from "@waylode/core/protocol"');
    expect(typesSrc).not.toMatch(/export\s+type\s+ControlPlaneEvent\s*=/);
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

  it("noiseRelayTransport.revokeDevice issues signed DELETE /v1/devices/{deviceId} and handles 204 No Content", async () => {
    const calls: Array<{ url: string; method: string; headers: Record<string, string> }> = [];
    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 1,
      getPairedHost: () => null,
      fetchImpl: async (url, init) => {
        calls.push({ url, method: init.method, headers: init.headers });
        return {
          ok: true,
          status: 204,
          async json() {
            throw new Error("204 No Content must not call resp.json()");
          },
        };
      },
      crypto: {
        async signRelayRequest(method, requestUri) {
          expect(method).toBe("DELETE");
          expect(requestUri).toBe("/v1/devices/lost-dev-99");
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "ed25519DeleteSig==",
          };
        },
        async tunnelInitiatorNew() {
          throw new Error("unused");
        },
        async tunnelHandshakeComplete() {
          throw new Error("unused");
        },
        async tunnelEncrypt() {
          throw new Error("unused");
        },
        async tunnelDecrypt() {
          throw new Error("unused");
        },
        async tunnelClose() {},
      },
    });

    await transport.revokeDevice!("lost-dev-99");
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe("https://relay.gitpulse.dev/v1/devices/lost-dev-99");
    expect(calls[0]!.method).toBe("DELETE");
    expect(calls[0]!.headers["X-GitPulse-Signature"]).toBe("ed25519DeleteSig==");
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
        ticket: makeTicket("forged-plaintext"),
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().openTickets).toHaveLength(0);

    // Encrypted OuterFrame with mismatched stream_id must also be rejected
    const badStreamPlain = JSON.stringify({
      type: "approval_created",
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
