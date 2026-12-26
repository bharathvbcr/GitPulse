// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  computeReconnectDelayMs,
  ControlPlaneClient,
  NotConnectedError,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type EncryptedTunnelSocket,
  type PtyOutputChunk,
} from "../src/client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  base64ToUtf8,
  createNoiseRelayTransport,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import type {
  ApprovalTicket,
  SessionSnapshot,
  SignedApprovalDecision,
  SteeringConfirmReq,
} from "../src/protocol/types";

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
    harness: "agy",
    title: "Antigravity IDE Session",
    presence: "idle",
    fully_idle: true,
    capabilities: {
      harness: "agy",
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
  const restCalls: Array<{ method: string; path: string; body?: unknown }> = [];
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
      async fetchJson<TResponse>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown) {
        restCalls.push({ method, path, body });
        return { ok: true } as TResponse;
      },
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
    restCalls,
    urls,
    getSocket: () => activeSocket!,
    getTimers: () => scheduledTimers,
  };
}

describe("ControlPlaneClient state machine", () => {
  it("handles cursor_gap by requesting snapshot_resync_req with request_id and replacing state on inbox_snapshot", () => {
    const { client, sent, urls, getSocket, getTimers } = createHarness();
    client.connect();
    getSocket().onopen?.();

    // Initial connect requests snapshot with correlation request_id
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "snapshot_resync_req",
        request_id: expect.any(String),
      }),
    );
    sent.length = 0;

    // Seed a stale ticket and verify cursor is not corrupted by approval_created
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 1,
      seq: 5,
      sessions: [],
      open_approvals: [makeTicket("tkt-stale")],
      generated_at_ms: 1_700_000_000_000,
    });
    expect(client.getState().hostEpoch).toBe(1);
    expect(client.getState().lastSeq).toBe(5);
    expect(client.getState().probeGaps).toEqual([]);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-stale"]);

    // Relay reports cursor_gap
    client.applyEvent({
      type: "cursor_gap",
      current_epoch: 2,
      oldest_available_seq: 40,
      latest_seq: 55,
    });

    // The tunnel was bound to the old epoch, so it is replaced, not reused.
    expect(sent).toEqual([]);
    expect(client.getState().connectionState).toBe("disconnected");
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().banners[0]?.kind).toBe("cursor_gap");
    getTimers().at(-1)!.fn();
    getSocket().onopen?.();
    expect(urls.at(-1)).toContain("after_epoch=2&after_seq=55");
    expect(client.getState().resyncing).toBe(true);
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "snapshot_resync_req",
        request_id: expect.any(String),
      }),
    );

    // Authoritative host inbox_snapshot arrives with current open_approvals (no probe_gaps field)
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 2,
      seq: 55,
      sessions: [makeAntigravityIdleSession()],
      open_approvals: [makeTicket("tkt-fresh")],
      generated_at_ms: 1_700_000_005_000,
    });

    expect(client.getState().resyncing).toBe(false);
    expect(client.getState().lastSeq).toBe(55);
    expect(client.getState().probeGaps).toEqual([]);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-fresh"]);
  });

  it("preserves hostEpoch and lastSeq on session_delta, approval_created, and steering_expired", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 3,
      seq: 12,
      sessions: [],
      open_approvals: [],
      generated_at_ms: 1_700_000_000_000,
    });

    client.applyEvent({
      type: "session_delta",
      host_id: "host-1",
      session: makeAntigravityIdleSession(),
    });
    expect(client.getState().hostEpoch).toBe(3);
    expect(client.getState().lastSeq).toBe(12);

    client.applyEvent({
      type: "approval_created",
      ticket: makeTicket("tkt-preserve"),
    });
    expect(client.getState().hostEpoch).toBe(3);
    expect(client.getState().lastSeq).toBe(12);

    client.applyEvent({
      type: "steering_expired",
      request_id: "req-exp-1",
      session_key: "agy:repo:1",
      expired_at: 1_700_007_200,
    });
    expect(client.getState().hostEpoch).toBe(3);
    expect(client.getState().lastSeq).toBe(12);
    expect(Number.isNaN(client.getState().hostEpoch)).toBe(false);
    expect(Number.isNaN(client.getState().lastSeq)).toBe(false);
  });

  it("emits a not_applied banner when an approval decision arrives late (Opus P0-1)", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "approval_created",
      ticket: makeTicket("tkt-late"),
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
    const banner = client.getState().banners[0];
    expect(banner?.kind).toBe("not_applied");
    expect(banner?.ticket_id).toBe("tkt-late");
    expect(banner?.message).toContain("User returned to desktop");
  });

  it("supports 2-step preview -> confirm steering and surfaces steering_expired for idle Antigravity ('agy')", async () => {
    const { client, sent, getSocket } = createHarness();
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

    const previewing = client.previewSteering({
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      text: "Check failing test",
    });
    client.applyEvent({
      type: "steering_preview_resp",
      resp: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        delivery_mode: "queued_next_turn",
        queued_ttl_sec: 7200,
      },
    });
    const preview = await previewing;
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);

    const confirming = client.confirmSteering({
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
    client.applyEvent({
      type: "steering_confirm_resp",
      resp: { request_id: "req-agy-1", session_key: "agy:repo:1", status: "queued" },
    });
    expect((await confirming).status).toBe("queued");
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "steering_confirm_req",
        req: expect.objectContaining({
          request_id: "req-agy-1",
          expect_route: "queued_next_turn",
          signed: expect.objectContaining({
            text_sha256: "e".repeat(64),
            device_id: "ios-device-1",
          }),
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
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      expired_at: 1_700_007_200,
    });

    expect(client.getState().banners[0]?.kind).toBe("steering_expired");
    expect(client.getState().banners[0]?.session_key).toBe("agy:repo:1");
  });

  it("handles pty_output data_b64, sends pty_input with consent_grant_id, and revokes devices via REST DELETE /v1/devices/{id}", async () => {
    const { client, sent, restCalls, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    const ptyChunks: PtyOutputChunk[] = [];
    client.subscribePtyOutput((chunk) => ptyChunks.push(chunk));

    client.applyEvent({
      type: "pty_output",
      session_key: "agy:repo:1",
      chunk_seq: 1,
      data_b64: utf8ToBase64("hello pty\n"),
    });
    expect(ptyChunks).toEqual([
      { sessionKey: "agy:repo:1", dataB64: utf8ToBase64("hello pty\n"), gap: false },
    ]);

    client.applyEvent({
      type: "pty_consent_granted",
      grant: {
        session_key: "agy:repo:1",
        host_id: "host-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: 1_699_999_990_000,
        expires_at_ms: 1_700_000_060_000,
        consent_grant_id: "grant-42",
      },
    });

    client.sendPtyInput("agy:repo:1", utf8ToBase64("ls\n"), 1_700_000_000_000);
    expect(sent).toContainEqual({
      type: "pty_input",
      session_key: "agy:repo:1",
      consent_grant_id: "grant-42",
      data_b64: utf8ToBase64("ls\n"),
    });

    // An ended consent locks input again.
    client.applyEvent({
      type: "pty_consent_revoked",
      session_key: "agy:repo:1",
      consent_grant_id: "grant-42",
      reason: "Ended at the desktop",
    });
    expect(() =>
      client.sendPtyInput("agy:repo:1", utf8ToBase64("ls\n"), 1_700_000_000_000),
    ).toThrow(/Opus P0-7/);

    sent.length = 0;
    await client.revokeDevice("lost-phone-99");
    expect(restCalls).toEqual([
      { method: "DELETE", path: "/v1/devices/lost-phone-99", body: undefined },
    ]);
    expect(sent.some((m) => m.type === "device_revoke_req")).toBe(false);

    // Inbound revocation_list_update reads canonical event.list
    client.applyEvent({
      type: "revocation_list_update",
      list: {
        version: 4,
        issued_at: 1_700_000_000,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "ed25519Sig==",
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
});

describe("sending while the tunnel is not open", () => {
  const decision: SignedApprovalDecision = {
    host_id: "host-1",
    ticket_id: "tkt-offline",
    input_sha256: "a".repeat(64),
    decision: "deny",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_300,
    nonce: "nonce-offline-1",
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDoff==",
  };
  const steering: SteeringConfirmReq = {
    request_id: "req-offline-1",
    session_key: "agy:repo:1",
    expect_route: "peer_inbox",
    text: "Check failing test",
    signed: {
      host_id: "host-1",
      session_key: "agy:repo:1",
      request_id: "req-offline-1",
      expect_route: "peer_inbox",
      text_sha256: "e".repeat(64),
      issued_at: 1_700_000_000,
      expires_at: 1_700_000_300,
      nonce: "nonce-offline-2",
      device_id: "ios-device-1",
      sig_p256_der_b64: "MEUCIQDoff==",
    },
  };

  function grantPty(client: ControlPlaneClient) {
    client.applyEvent({
      type: "pty_consent_granted",
      grant: {
        session_key: "agy:repo:1",
        host_id: "host-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: 1_699_999_990_000,
        expires_at_ms: 1_700_000_060_000,
        consent_grant_id: "grant-42",
      },
    });
  }

  async function expectNothingSends({ client, sent }: ReturnType<typeof createHarness>) {
    grantPty(client);
    sent.length = 0;
    // A signed decision is held for the next snapshot, and says so; the rest is refused.
    expect(client.submitApprovalDecision(decision)).toBe("held");
    await expect(client.confirmSteering(steering)).rejects.toBeInstanceOf(NotConnectedError);
    expect(() =>
      client.sendPtyInput("agy:repo:1", utf8ToBase64("ls\n"), 1_700_000_000_000),
    ).toThrow(NotConnectedError);
    expect(sent).toEqual([]);
  }

  it("sends no approval, steering or PTY input before connect()", async () => {
    await expectNothingSends(createHarness());
  });

  it("sends none of them while the handshake is still running", async () => {
    const harness = createHarness();
    harness.client.connect();
    await expectNothingSends(harness);
  });

  it("sends none of them after the socket drops and sends again after a reconnect", async () => {
    const harness = createHarness();
    const { client, sent, getSocket } = harness;
    client.connect();
    getSocket().onopen?.();
    getSocket().onclose?.({ code: 1006, reason: "network lost" });
    await expectNothingSends(harness);

    client.connect();
    getSocket().onopen?.();
    sent.length = 0;
    expect(client.submitApprovalDecision(decision)).toBe("sent");
    const confirming = client.confirmSteering(steering);
    client.applyEvent({
      type: "steering_confirm_resp",
      resp: { request_id: "req-offline-1", session_key: "agy:repo:1", status: "delivered" },
    });
    expect((await confirming).status).toBe("delivered");
    expect(sent.map((m) => m.type)).toEqual(["approval_decide", "steering_confirm_req"]);
  });

  it("keeps sending when the close of a replaced socket arrives late", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    const first = getSocket();
    first.onopen?.();
    client.disconnect();
    client.connect();
    getSocket().onopen?.();
    first.onclose?.({ code: 1000, reason: "client_disconnect" });

    sent.length = 0;
    client.submitApprovalDecision(decision);
    expect(sent.map((m) => m.type)).toEqual(["approval_decide"]);
  });

  it("stays closed when a replaced socket opens late", async () => {
    const harness = createHarness();
    const { client, getSocket } = harness;
    client.connect();
    const first = getSocket();
    client.disconnect();
    client.connect();
    first.onopen?.();
    await expectNothingSends(harness);
  });

  it("says that a revoked device has no remote access, not to try again", () => {
    const { client, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    getSocket().onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "revoked" });
    expect(() => client.submitApprovalDecision(decision)).toThrow(
      "Couldn't send the approval decision: this device no longer has remote access. Nothing was sent.",
    );
  });

  it("says that nothing was sent, and leaves a banner for an unsent decision", async () => {
    const { client } = createHarness();
    await expect(client.confirmSteering(steering)).rejects.toThrow(
      "Couldn't send the steering message: not connected to the relay. Nothing was sent; try again once connected.",
    );
    expect(client.submitApprovalDecision(decision)).toBe("held");
    expect(client.getState().undeliveredDecisions).toEqual(["tkt-offline"]);
    expect(client.getState().banners[0]).toMatchObject({
      kind: "decision_queued",
      title: "Decision Not Sent Yet",
      ticket_id: "tkt-offline",
    });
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

  it("completes 2-step Noise IK inside GPTF v1 OuterFrames bound to <host_id>:<host_epoch>, signs WS/HTTP with Ed25519, advances cursor from OuterFrame headers, and rejects plaintext", async () => {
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
    expect(initFrame).toEqual({
      v: 1,
      frame_id: "mac-studio-1:7:hs1",
      stream_id: "mac-studio-1:7",
      seq: 0,
      from_device: "ios-dev-42",
      to_devices: ["mac-studio-1"],
      ttl_sec: 30,
      class: "control",
      ciphertext_b64: "noiseInitPayload==",
    });

    // Queued send before handshake completion must NOT emit plaintext JSON
    client.requestInboxSnapshot();
    await new Promise((r) => setTimeout(r, 10));
    expect(rawSent).toHaveLength(1);

    // Mismatched stream_id or from_device during handshake must be rejected
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "mac-studio-1:99:hs2",
        stream_id: "mac-studio-1:99",
        seq: 0,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 30,
        class: "control",
        ciphertext_b64: "wrongStreamMsg2==",
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().connectionState).toBe("connecting");

    // Complete Noise IK handshake via GPTF v1 OuterFrame (class: "control", seq: 0)
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "mac-studio-1:7:hs2",
        stream_id: "mac-studio-1:7",
        seq: 0,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 30,
        class: "control",
        ciphertext_b64: "noiseRespMsg2==",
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

    // Valid encrypted OuterFrame decrypts, updates state, AND advances cursor from OuterFrame header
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
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(2);
    expect(base64ToUtf8("dGVzdA==")).toBe("test");
  });

  it("drops host frames that race the Noise IK handshake without closing the tunnel", async () => {
    let rawSocket: RawCarrierSocketLike | null = null;
    let finishHandshake: (() => void) | null = null;
    const rawCloses: Array<number | undefined> = [];
    const completedWith: string[] = [];
    const decrypted: string[] = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 7,
      getPairedHost: () => ({ hostId: "mac-studio-1", remoteCertJson: '{"version":2}' }),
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
          close(code) {
            rawCloses.push(code);
          },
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
            "X-GitPulse-Signature": "ed25519SigB64==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "noise-sess-99", handshake_init_b64: "noiseInitPayload==" };
        },
        tunnelHandshakeComplete(sessionId, msg2B64) {
          completedWith.push(msg2B64);
          return new Promise((resolve) => {
            finishHandshake = () =>
              resolve({ session_id: sessionId, handshake_hash_b64: "hashB64==" });
          });
        },
        async tunnelEncrypt(_sessionId, plaintextB64) {
          return plaintextB64;
        },
        async tunnelDecrypt(_sessionId, ciphertextB64) {
          decrypted.push(ciphertextB64);
          return ciphertextB64;
        },
        async tunnelClose() {},
      },
    });

    let opened = 0;
    const errors: unknown[] = [];
    const closes: number[] = [];
    const sock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onopen = () => {
      opened += 1;
    };
    sock.onerror = (err) => errors.push(err);
    sock.onclose = (ev) => closes.push(ev.code);

    const deliver = (seq: number, ciphertext_b64: string) =>
      rawSocket!.onmessage?.({
        data: JSON.stringify({
          v: 1,
          frame_id: `mac-studio-1:7:${seq}`,
          stream_id: "mac-studio-1:7",
          seq,
          from_device: "mac-studio-1",
          to_devices: ["ios-dev-42"],
          ttl_sec: 30,
          class: "control",
          ciphertext_b64,
        }),
      });
    const settle = () => new Promise((r) => setTimeout(r, 15));

    await settle();
    rawSocket!.onopen?.();
    await settle();

    deliver(42, "beforeMsg2==");
    deliver(0, "noiseRespMsg2==");
    deliver(43, "whileCompleting==");
    await settle();
    expect(errors).toHaveLength(2);
    expect(opened).toBe(0);

    finishHandshake!();
    await settle();
    expect(opened).toBe(1);
    expect(completedWith).toEqual(["noiseRespMsg2=="]);
    expect(decrypted).toEqual([]);

    deliver(44, utf8ToBase64("{}"));
    await settle();
    expect(decrypted).toEqual([utf8ToBase64("{}")]);
    expect(closes).toEqual([]);
    expect(rawCloses).toEqual([]);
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

  it("ControlPlaneContext does not hardcode a default hosted relay origin", async () => {
    const fs = await import("node:fs");
    const path = await import("node:path");
    const src = fs.readFileSync(
      path.resolve(__dirname, "../src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    expect(src).not.toContain("relay.gitpulse.dev");
    expect(src).not.toContain("waylode-relay.vbcr.dev");
    expect(src).not.toContain("DEFAULT_RELAY_WS_BASE_URL");
  });
});
