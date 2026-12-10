import { describe, expect, it } from "vitest";
import {
  describeApprovalResolution,
} from "../src/client/ApprovalResolutionLedger";
import {
  ControlPlaneClient,
  TunnelDisconnectedError,
  type EncryptedTunnelSocket,
  type KeyValueStorage,
} from "../src/client/ControlPlaneClient";
import {
  base64ToUtf8,
  createNoiseRelayTransport,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import type {
  ApprovalTicket,
  DevicePublicKeys,
  PairingQrPayload,
  SignedApprovalDecision,
  SignedSteeringConfirm,
  SteeringConfirmReq,
} from "../src/protocol/types";
import { resolveSteeringHostId } from "../src/state/ControlPlaneContext";

function createMemoryStorage(): KeyValueStorage & { dump(): Map<string, string> } {
  const map = new Map<string, string>();
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => {
      map.set(k, v);
    },
    removeItem: (k) => {
      map.delete(k);
    },
    dump: () => map,
  };
}

function makeTicket(id: string, expiresAtSec = 1_700_000_600): ApprovalTicket {
  return {
    ticket_id: id,
    host_id: "host-1",
    session_id: "cc-sess-1",
    dedup_key: `cc-sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "bun test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run unit tests",
    repo_label: "gitpulse/main",
    issued_at: 1_700_000_000,
    expires_at: expiresAtSec,
  };
}

function makeSignedApproval(
  ticketId: string,
  expiresAtSec = 1_700_000_600,
  decision: SignedApprovalDecision["decision"] = "allow_once",
): SignedApprovalDecision {
  return {
    host_id: "host-1",
    ticket_id: ticketId,
    input_sha256: "a".repeat(64),
    decision,
    nonce: `nonce-${ticketId}`,
    issued_at: 1_700_000_000,
    expires_at: expiresAtSec,
    device_id: "ios-dev-1",
    sig_p256_der_b64: "MEUCIQDapprovalSig==",
  };
}

function makeSignedSteeringReq(
  requestId: string,
  expiresAtSec = 1_700_000_600,
): SteeringConfirmReq {
  const signed: SignedSteeringConfirm = {
    host_id: "host-1",
    session_key: "codex:repo:1",
    request_id: requestId,
    expect_route: "codex_turn_start",
    text_sha256: "b".repeat(64),
    issued_at: 1_700_000_000,
    expires_at: expiresAtSec,
    nonce: `nonce-${requestId}`,
    device_id: "ios-dev-1",
    sig_p256_der_b64: "MEUCIQDsteeringSig==",
  };
  return {
    request_id: requestId,
    session_key: "codex:repo:1",
    expect_route: "codex_turn_start",
    text: "Re-run auth unit tests and check token expiry edge cases",
    signed,
  };
}

function createTestClient(opts?: {
  nowMs?: () => number;
  storage?: KeyValueStorage;
  revokeDevice?: (id: string) => Promise<void>;
  fetchJson?: <T>(
    method: "GET" | "POST" | "PUT" | "DELETE",
    path: string,
    body?: unknown,
  ) => Promise<T>;
}) {
  const sent: Array<Record<string, unknown>> = [];
  let activeSocket: EncryptedTunnelSocket | null = null;
  let nowVal = 1_700_000_100_000;
  const storage = opts?.storage ?? createMemoryStorage();

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-dev-1",
    now: opts?.nowMs ?? (() => nowVal),
    storage,
    scheduleTimer: () => 1 as unknown as ReturnType<typeof setTimeout>,
    clearTimer: () => {},
    transport: {
      protocol: "noise_ik_gptf_v1",
      fetchJson: opts?.fetchJson,
      revokeDevice: opts?.revokeDevice,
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
    storage,
    getSocket: () => activeSocket,
    setNowMs: (ms: number) => {
      nowVal = ms;
    },
  };
}

describe("MutationOutbox & ControlPlaneClient host reconciliation", () => {
  it("Requirement 1: sendControlFrame fails closed with TunnelDisconnectedError when offline", () => {
    const { client } = createTestClient();
    expect(() => client.requestInboxSnapshot()).toThrow(TunnelDisconnectedError);
  });

  it("Requirement 2 & 7: persists signed steering offline as awaiting_reconnect, replays after inbox_snapshot, and confirms only on steering_confirm_resp", async () => {
    const storage = createMemoryStorage();
    const { client, sent, getSocket } = createTestClient({ storage });

    // Offline signing -> persisted in outbox as awaiting_reconnect, nothing sent
    const req = makeSignedSteeringReq("steer-1", 1_700_000_600);
    const queued = await client.confirmSteering(req);
    expect(queued.status).toBe("awaiting_reconnect");
    expect(sent).toHaveLength(0);

    // Simulate app restart with a fresh ControlPlaneClient sharing the same storage
    const { client: restarted, sent: restartedSent, getSocket: getRestartedSocket } =
      createTestClient({ storage });
    expect(
      restarted.getState().outbox.find((i) => i.id === "steer-1")?.status,
    ).toBe("awaiting_reconnect");

    // Tunnel reconnects -> requests snapshot first, does NOT replay before inbox_snapshot
    restarted.connect();
    getRestartedSocket()!.onopen?.();
    expect(restartedSent).toHaveLength(1);
    expect(restartedSent[0]?.type).toBe("snapshot_resync_req");

    // Authoritative inbox_snapshot arrives -> replays idempotent steering_confirm_req
    restarted.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 10,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });
    expect(restartedSent).toContainEqual(
      expect.objectContaining({
        type: "steering_confirm_req",
        request_id: "steer-1",
      }),
    );
    expect(
      restarted.getState().outbox.find((i) => i.id === "steer-1")?.status,
    ).toBe("pending_host");

    // Host returns steering_confirm_resp -> transitions to host_confirmed
    restarted.applyEvent({
      type: "steering_confirm_resp",
      payload: {
        request_id: "steer-1",
        session_key: "codex:repo:1",
        status: "delivered",
        route_used: "codex_turn_start",
        reason: "Delivered via codex_turn_start",
      },
    });
    expect(
      restarted.getState().outbox.find((i) => i.id === "steer-1")?.status,
    ).toBe("host_confirmed");

    // Unused variable check
    expect(getSocket()).toBeNull();
  });

  it("Requirement 2 & Guardrail: operator can cancel awaiting_reconnect outbox items before reconnect so they never replay", async () => {
    const { client, sent, getSocket } = createTestClient();
    const req = makeSignedSteeringReq("steer-cancel-1", 1_700_000_600);
    await client.confirmSteering(req);

    expect(client.cancelOutboxItem("steering", "steer-cancel-1")).toBe(true);
    expect(
      client.getState().outbox.find((i) => i.id === "steer-cancel-1")?.status,
    ).toBe("cancelled");

    client.connect();
    getSocket()!.onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });
    expect(sent.some((m) => m.type === "steering_confirm_req")).toBe(false);
  });

  it("Requirement 7 & Guardrail: purges expired outbox entries on reconnect without replaying and notifies operator", async () => {
    let clockMs = 1_700_000_100_000;
    const { client, sent, getSocket } = createTestClient({ nowMs: () => clockMs });

    const req = makeSignedSteeringReq("steer-exp-1", 1_700_000_200);
    await client.confirmSteering(req);
    expect(
      client.getState().outbox.find((i) => i.id === "steer-exp-1")?.status,
    ).toBe("awaiting_reconnect");

    // Advance clock past expires_at (1_700_000_200s) before reconnect
    clockMs = 1_700_000_250_000;

    client.connect();
    getSocket()!.onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 2,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });

    expect(sent.some((m) => m.type === "steering_confirm_req")).toBe(false);
    expect(
      client.getState().outbox.find((i) => i.id === "steer-exp-1")?.status,
    ).toBe("expired");
    expect(client.getState().banners[0]?.kind).toBe("outbox_expired");
  });

  it("Requirement 6: persists ApprovalResolutionLedger across restart and distinguishes mobile_confirmed vs desktop_superseded", () => {
    const storage = createMemoryStorage();
    const { client, getSocket } = createTestClient({ storage });

    // 1. Mobile signs approval while offline for tkt-mobile and tkt-desktop
    const itemA = client.submitApprovalDecision(makeSignedApproval("tkt-mobile", 1_700_000_600));
    const itemB = client.submitApprovalDecision(makeSignedApproval("tkt-desktop", 1_700_000_600));
    expect(itemA.status).toBe("awaiting_reconnect");
    expect(itemB.status).toBe("awaiting_reconnect");

    // 2. Reconnect: inbox_snapshot still has tkt-mobile, but tkt-desktop was already resolved on desktop!
    client.connect();
    getSocket()!.onopen?.();
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 5,
      sessions: [],
      open_tickets: [makeTicket("tkt-mobile")],
      probe_gaps: [],
    });

    // tkt-desktop is immediately recorded as desktop_superseded in ledger
    const desktopRec = client.getState().approvalResolutions["tkt-desktop"];
    expect(desktopRec?.source).toBe("desktop_superseded");
    expect(describeApprovalResolution(desktopRec).title).toBe("Superseded on Desktop");

    // tkt-mobile was replayed -> pending_host -> host confirms via approval_resolved
    expect(
      client.getState().outbox.find((i) => i.id === "tkt-mobile")?.status,
    ).toBe("pending_host");

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 6,
      ticket_id: "tkt-mobile",
      host_id: "host-1",
      outcome: "applied",
      applied_decision: "allow_once",
      resolved_by: "ios-dev-1",
      resolved_at: 1_700_000_120,
    });

    // 3. Restart client with same storage and verify ledger persists both outcomes
    const { client: restarted } = createTestClient({ storage });
    const mobileRec = restarted.getState().approvalResolutions["tkt-mobile"];
    expect(mobileRec?.source).toBe("mobile_confirmed");
    expect(describeApprovalResolution(mobileRec).title).toBe(
      "Confirmed by Host (This Device)",
    );
    expect(restarted.getState().approvalResolutions["tkt-desktop"]?.source).toBe(
      "desktop_superseded",
    );
  });

  it("Requirement 3, 5, 8: live interactive mutations fail closed offline and never use local-host or optimistic revocation", async () => {
    const { client, getSocket } = createTestClient({
      revokeDevice: async () => {
        throw new Error("Network offline");
      },
    });

    // Seed paired device
    client.connect();
    getSocket()!.onopen?.();
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      paired_devices: [
        {
          device_id: "old-iphone",
          name: "Old iPhone",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_900_000_000,
          revoked: false,
        },
      ],
      pty_grants: [
        {
          session_key: "sess-1",
          host_id: "host-1",
          device_id: "ios-dev-1",
          scope: "pty.input",
          granted_at_ms: 1_700_000_000_000,
          expires_at_ms: 1_700_000_500_000,
          audit_id: "aud-1",
        },
      ],
    });
    client.disconnect();

    // previewSteering fails closed offline
    await expect(
      client.previewSteering({
        request_id: "req-offline",
        session_key: "sess-1",
        text: "hello",
      }),
    ).rejects.toThrow(TunnelDisconnectedError);

    // sendPtyInput fails closed offline even with valid grant + biometric
    expect(() =>
      client.sendPtyInput("sess-1", "aGVsbG8=", 1_700_000_050_000),
    ).toThrow(TunnelDisconnectedError);

    // revokeDevice fails closed and does NOT optimistically mutate pairedDevices
    await expect(client.revokeDevice("old-iphone")).rejects.toThrow(/Network offline/);
    expect(
      client.getState().pairedDevices.find((d) => d.device_id === "old-iphone")?.revoked,
    ).toBe(false);

    // enrollPairedDevice fails closed without fetchJson / when expired
    const qr: PairingQrPayload = {
      v: 1,
      host_id: "host-1",
      relay_url: "https://relay.gitpulse.dev",
      host_x25519_pub_b64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
      pairing_token: "token_1234567890123456789012",
      safety_code: "123-456",
      expires_at_ms: 1_700_000_500_000,
    };
    const keys: DevicePublicKeys = {
      device_id: "ios-dev-1",
      ed25519_pub_b64: "edPub==",
      x25519_pub_b64: "xPub==",
      approval_pub_p256_b64: "p256Pub==",
      hardware_backed: true,
      key_storage_backend: "ios_secure_enclave",
    };
    await expect(client.enrollPairedDevice(qr, keys)).rejects.toThrow(/Fail-closed/i);

    // Requirement 5: resolveSteeringHostId never falls back to "local-host"
    expect(() => resolveSteeringHostId({ host_id: undefined }, null)).toThrow(/Fail-closed/i);
    expect(resolveSteeringHostId({ host_id: "host-from-session" }, null)).toBe(
      "host-from-session",
    );
    expect(resolveSteeringHostId({ host_id: undefined }, { hostId: "host-from-paired" })).toBe(
      "host-from-paired",
    );
  });

  it("Requirement 4: noiseRelayTransport implements previewSteering, confirmSteering, and signed REST revokeDevice (204)", async () => {
    const fetchCalls: Array<{ url: string; method: string }> = [];
    const rawSent: string[] = [];
    let rawSocket: RawCarrierSocketLike | null = null;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 3,
      getPairedHost: () => ({
        hostId: "mac-host-1",
        remoteCertJson: '{"version":2,"device_id":"mac-host-1"}',
      }),
      fetchImpl: async (url, init) => {
        fetchCalls.push({ url, method: init.method });
        if (init.method === "DELETE") {
          return {
            ok: true,
            status: 204,
            async json() {
              throw new Error("204 has no body");
            },
          };
        }
        return {
          ok: true,
          status: 200,
          async json() {
            return {
              version: 1,
              issued_at: 1_700_000_000,
              expires_at: 1_900_000_000,
              revoked_device_ids: [],
              identity_sig_b64: "sig==",
            };
          },
        };
      },
      createRawSocket: () => {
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
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "edSig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "sess-1", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_sessionId, ptB64) {
          return `enc(${ptB64})`;
        },
        async tunnelDecrypt(_sessionId, ctB64) {
          return ctB64.slice(4, -1);
        },
        async tunnelClose() {},
      },
    });

    // Offline previewSteering fails closed
    await expect(
      transport.previewSteering!({
        request_id: "req-1",
        session_key: "codex:repo:1",
        text: "hi",
      }),
    ).rejects.toThrow(TunnelDisconnectedError);

    // revokeDevice calls signed DELETE /v1/devices/{id} and handles 204 No Content
    await transport.revokeDevice!("old-device-9");
    expect(fetchCalls).toContainEqual({
      url: "https://relay.gitpulse.dev/v1/devices/old-device-9",
      method: "DELETE",
    });

    // Connect tunnel and complete Noise IK handshake
    const tunnel = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-host-1:3",
        handshake_resp_b64: "resp==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    // Live previewSteering over encrypted tunnel
    const previewP = transport.previewSteering!({
      request_id: "req-live-1",
      session_key: "codex:repo:1",
      text: "Check auth tests",
    });
    await new Promise((r) => setTimeout(r, 10));
    const lastOuter = JSON.parse(rawSent[rawSent.length - 1]!) as { ciphertext_b64: string };
    const decodedReq = JSON.parse(base64ToUtf8(lastOuter.ciphertext_b64.slice(4, -1))) as {
      type: string;
      request_id: string;
    };
    expect(decodedReq.type).toBe("steering_preview_req");
    expect(decodedReq.request_id).toBe("req-live-1");

    // Host sends encrypted steering_preview_resp
    const respPt = utf8ToBase64(
      JSON.stringify({
        type: "steering_preview_resp",
        payload: {
          request_id: "req-live-1",
          session_key: "codex:repo:1",
          expect_route: "codex_turn_start",
          delivery_mode: "immediate",
        },
      }),
    );
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "f-1",
        stream_id: "mac-host-1:3",
        seq: 1,
        from_device: "mac-host-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 120,
        class: "control",
        ciphertext_b64: `enc(${respPt})`,
      }),
    });

    const previewResp = await previewP;
    expect(previewResp.expect_route).toBe("codex_turn_start");
    tunnel.close();
  });
});
