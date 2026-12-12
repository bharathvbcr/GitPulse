import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  ControlPlaneDisconnectedError,
  ControlPlaneMutationTimeoutError,
  MAX_RESOLVED_TICKETS,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  deriveDevicePairingSafetyCode,
  describeApprovalResolution,
  type ApprovalTicket,
  type PairedDeviceInfo,
  type SignedApprovalDecision,
  type SignedSteeringConfirm,
} from "../src/protocol/types";
import { resolveVerifiedHostId } from "../src/state/ControlPlaneContext";
import { createMemoryRevocationVersionStore } from "../src/client/revocationStore";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function makeTicket(id: string, hostId = "macbook-pro-1"): ApprovalTicket {
  return {
    ticket_id: id,
    host_id: hostId,
    session_id: "cc-sess-1",
    dedup_key: `cc-sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "cargo test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run cargo test",
    repo_label: "gitpulse/main",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
  };
}

function makeSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "macbook-pro-1",
    ticket_id: "tkt-1",
    input_sha256: "a".repeat(64),
    decision: "allow_once",
    nonce: "nonce-1",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDapproval==",
    ...overrides,
  };
}

function makeSignedSteering(
  overrides: Partial<SignedSteeringConfirm> = {},
): SignedSteeringConfirm {
  return {
    host_id: "macbook-pro-1",
    session_key: "claude:repo:1",
    request_id: "steer-1",
    expect_route: "peer_inbox",
    text_sha256: "b".repeat(64),
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_300,
    nonce: "nonce-steer-1",
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDsteering==",
    ...overrides,
  };
}

function createControllableHarness(options?: {
  mutationTimeoutMs?: number;
  revokeDevice?: (deviceId: string) => Promise<void>;
}) {
  const sent: Array<Record<string, unknown>> = [];
  let activeSocket: EncryptedTunnelSocket | null = null;
  let nextTimerId = 1;
  const timers = new Map<number, { fn: () => void; ms: number }>();

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    // Test-only SRL verifier; the real client verifies through native waylode-crypto.
    revocationVersionStore: createMemoryRevocationVersionStore(),
    verifyRevocationList: async (params) =>
      (JSON.parse(params.revocations_json) as { version: number }).version,
    mutationTimeoutMs: options?.mutationTimeoutMs ?? 15_000,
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
      revokeDevice: options?.revokeDevice,
    },
  });

  const fireAllTimers = () => {
    const entries = [...timers.entries()];
    timers.clear();
    for (const [, t] of entries) {
      t.fn();
    }
  };

  return {
    client,
    sent,
    timers,
    fireAllTimers,
    getSocket: () => activeSocket!,
  };
}

describe("Unified host-confirmed mutation state machine", () => {
  it("fails closed on all outbound mutations when tunnel is disconnected", async () => {
    const { client } = createControllableHarness();

    expect(() => client.sendControlFrame({ type: "ping", ts_ms: 1 })).toThrow(
      ControlPlaneDisconnectedError,
    );

    await expect(
      client.previewSteering({
        request_id: "steer-offline-1",
        session_key: "claude:repo:1",
        text: "hello",
      }),
    ).rejects.toThrow(ControlPlaneDisconnectedError);

    await expect(
      client.confirmSteering({
        request_id: "steer-offline-1",
        session_key: "claude:repo:1",
        expect_route: "peer_inbox",
        text: "hello",
        signed: makeSignedSteering({ request_id: "steer-offline-1" }),
      }),
    ).rejects.toThrow(ControlPlaneDisconnectedError);

    expect(() => client.submitApprovalDecision(makeSignedDecision())).toThrow(
      ControlPlaneDisconnectedError,
    );

    expect(() =>
      client.sendPtyInput("claude:repo:1", "aGVsbG8=", 1_700_000_000_000),
    ).toThrow(ControlPlaneDisconnectedError);

    await expect(client.revokeDevice("other-device-1")).rejects.toThrow(
      ControlPlaneDisconnectedError,
    );
  });

  it("handles steering timeout, mid-flight disconnect, rejection, and host confirmation", async () => {
    const { client, sent, fireAllTimers, getSocket } = createControllableHarness({
      mutationTimeoutMs: 15_000,
    });
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    // 1. Timeout on previewSteering
    const timedOutPreview = client.previewSteering({
      request_id: "req-timeout",
      session_key: "claude:repo:1",
      text: "Check status",
    });
    expect(client.getState().pendingMutations["preview:req-timeout"]?.status).toBe("pending_host");
    fireAllTimers();
    await expect(timedOutPreview).rejects.toThrow(ControlPlaneMutationTimeoutError);
    expect(client.getState().pendingMutations["preview:req-timeout"]?.status).toBe(
      "failed_timeout",
    );

    // 2. Host rejects confirmSteering
    const rejectedConfirm = client.confirmSteering({
      request_id: "req-reject",
      session_key: "claude:repo:1",
      expect_route: "peer_inbox",
      text: "Check status",
      signed: makeSignedSteering({ request_id: "req-reject" }),
    });
    client.applyEvent({
      type: "steering_confirm_resp",
      resp: {
        request_id: "req-reject",
        session_key: "claude:repo:1",
        status: "rejected",
        reason: "Route changed while signing",
      },
    });
    const rejectedResp = await rejectedConfirm;
    expect(rejectedResp.status).toBe("rejected");
    expect(client.getState().pendingMutations["confirm:req-reject"]?.status).toBe("rejected");

    // 3. Mid-flight disconnect fails in-flight steering mutation
    const droppedConfirm = client.confirmSteering({
      request_id: "req-drop",
      session_key: "claude:repo:1",
      expect_route: "peer_inbox",
      text: "Drop test",
      signed: makeSignedSteering({ request_id: "req-drop" }),
    });
    getSocket().onclose?.({ code: 1006, reason: "network_lost" });
    await expect(droppedConfirm).rejects.toThrow(ControlPlaneDisconnectedError);
    expect(client.getState().pendingMutations["confirm:req-drop"]?.status).toBe(
      "failed_disconnected",
    );
  });

  it("tracks approval pending_host, distinguishes mobile-confirmed vs desktop-resolved, bounds resolvedTickets, and reconciles on timeout/reconnect", () => {
    const { client, sent, fireAllTimers, getSocket } = createControllableHarness({
      mutationTimeoutMs: 15_000,
    });
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    // Mobile-confirmed approval
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 1,
      ticket: makeTicket("tkt-mobile"),
    });
    client.submitApprovalDecision(makeSignedDecision({ ticket_id: "tkt-mobile" }));
    expect(client.getState().pendingMutations["approval:tkt-mobile"]?.status).toBe("pending_host");

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 2,
      resolved: {
        ticket_id: "tkt-mobile",
        host_id: "macbook-pro-1",
        outcome: "applied",
        applied_decision: "allow_once",
        resolved_by: "ios-device-1",
        resolved_at: 1_700_000_010,
      },
    });
    expect(client.getState().pendingMutations["approval:tkt-mobile"]?.status).toBe(
      "host_confirmed",
    );
    expect(client.getState().resolvedTickets["tkt-mobile"]?.resolved_by).toBe("ios-device-1");

    // Desktop-resolved approval while mobile decision was in flight
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 3,
      ticket: makeTicket("tkt-desktop"),
    });
    client.submitApprovalDecision(makeSignedDecision({ ticket_id: "tkt-desktop" }));
    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 4,
      ticket_id: "tkt-desktop",
      host_id: "macbook-pro-1",
      outcome: "applied",
      applied_decision: "deny",
      resolved_by: "macbook-pro-1",
      resolved_at: 1_700_000_015,
    });
    expect(client.getState().pendingMutations["approval:tkt-desktop"]?.status).toBe("rejected");
    expect(client.getState().resolvedTickets["tkt-desktop"]?.resolved_by).toBe("macbook-pro-1");

    // Approval timeout triggers snapshot_resync_req reconciliation
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 5,
      ticket: makeTicket("tkt-timeout"),
    });
    sent.length = 0;
    client.submitApprovalDecision(makeSignedDecision({ ticket_id: "tkt-timeout" }));
    fireAllTimers();
    expect(client.getState().pendingMutations["approval:tkt-timeout"]?.status).toBe(
      "failed_timeout",
    );
    expect(sent.some((f) => f.type === "snapshot_resync_req")).toBe(true);

    // Bounded resolvedTickets evicts oldest beyond MAX_RESOLVED_TICKETS
    for (let i = 0; i < MAX_RESOLVED_TICKETS + 10; i += 1) {
      client.applyEvent({
        type: "approval_resolved",
        ticket_id: `tkt-bound-${i}`,
        host_id: "macbook-pro-1",
        outcome: "expired",
        resolved_at: 1_700_000_100 + i,
      });
    }
    expect(Object.keys(client.getState().resolvedTickets).length).toBe(MAX_RESOLVED_TICKETS);
    expect(client.getState().resolvedTickets["tkt-bound-0"]).toBeUndefined();
    expect(
      client.getState().resolvedTickets[`tkt-bound-${MAX_RESOLVED_TICKETS + 9}`],
    ).toBeDefined();
  });

  it("revokes devices via relay without optimistic local revoked:true or device_revoke_req frames", async () => {
    let resolveRevoke: (() => void) | null = null;
    const revokedIds: string[] = [];
    const { client, sent, getSocket } = createControllableHarness({
      revokeDevice: (id) => {
        revokedIds.push(id);
        return new Promise<void>((res) => {
          resolveRevoke = res;
        });
      },
    });
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    const device: PairedDeviceInfo = {
      device_id: "ipad-2",
      name: "iPad Pro",
      kind: "mobile",
      hardware_backed: true,
      expires_at: 1_900_000_000,
      revoked: false,
    };
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      paired_devices: [device],
    });

    const revokePromise = client.revokeDevice("ipad-2");
    expect(client.getState().pendingMutations["revoke:ipad-2"]?.status).toBe("pending_host");
    // Must NOT mark revoked optimistically before relay / revocation_list_update
    expect(client.getState().pairedDevices[0]?.revoked).toBe(false);
    // Must NOT emit unrecognized device_revoke_req frame
    expect(sent.some((f) => f.type === "device_revoke_req")).toBe(false);

    resolveRevoke!();
    await revokePromise;
    expect(revokedIds).toEqual(["ipad-2"]);
    expect(client.getState().pendingMutations["revoke:ipad-2"]?.status).toBe("host_confirmed");
    // Still waits for authoritative revocation_list_update before flipping pairedDevices[].revoked
    expect(client.getState().pairedDevices[0]?.revoked).toBe(false);

    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 2,
        issued_at: 1_700_000_020,
        expires_at: 1_900_000_000,
        revoked_device_ids: ["ipad-2"],
        identity_sig_b64: "sig==",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().pairedDevices[0]?.revoked).toBe(true);
  });

  it("aligns pty_input payload with wire.rs consent_grant_id and fails closed when expired", () => {
    const { client, sent, getSocket } = createControllableHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    // pty_input is refused for a session the host has not reported, so the
    // session is in the inbox before the grant arrives.
    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 1,
      session: {
        session_key: "claude:repo:1",
        repo_path: "/Users/dev/repo",
        repo_label: "repo",
        worktree_path: "/Users/dev/repo",
        branch: "main",
        harness: "claude",
        title: "Terminal session",
        presence: "idle",
        fully_idle: true,
        capabilities: {
          harness: "claude",
          approval_channel: "native_only",
          supports_remote_approval: false,
          supports_active_steering: true,
          supports_idle_wake: false,
          ungated: true,
          queued_steering_ttl_sec: 7200,
          pty_input_enabled: true,
        },
        active_subagents: [],
        pending_approval_ids: [],
        updated_at_ms: 1_700_000_000_000,
      },
    });

    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 2,
      grant: {
        session_key: "claude:repo:1",
        host_id: "macbook-pro-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: 1_699_999_900_000,
        expires_at_ms: 1_700_000_060_000,
        audit_id: "grant-audit-42",
      },
    });

    client.sendPtyInput("claude:repo:1", "Aw==", 1_699_999_950_000);
    expect(sent).toContainEqual({
      type: "pty_input",
      session_key: "claude:repo:1",
      consent_grant_id: "grant-audit-42",
      data_b64: "Aw==",
    });

    // Missing biometric step-up fails closed
    expect(() => client.sendPtyInput("claude:repo:1", "Aw==", null)).toThrow(/Opus P0-7/i);
  });

  it("resolves verified host_id without local-host fallback", () => {
    expect(resolveVerifiedHostId({ host_id: "host-from-session" }, { hostId: "paired-1" })).toBe(
      "host-from-session",
    );
    expect(resolveVerifiedHostId({ host_id: undefined }, { hostId: "paired-1" })).toBe("paired-1");
    expect(() => resolveVerifiedHostId({ host_id: undefined }, null)).toThrow(/Fail-closed/i);
    expect(() => resolveVerifiedHostId({ host_id: "   " }, { hostId: "" })).toThrow(
      /Fail-closed/i,
    );
  });

  it("derives deterministic pairing safety codes locally and verifies relay enrollment", async () => {
    const hostPub = Buffer.alloc(32, 7).toString("base64");
    const devPub = Buffer.alloc(32, 11).toString("base64");
    const code1 = deriveDevicePairingSafetyCode(hostPub, devPub);
    const code2 = deriveDevicePairingSafetyCode(hostPub, devPub);
    expect(code1).toMatch(/^\d{3}-\d{3}$/);
    expect(code1).toBe(code2);
    expect(deriveDevicePairingSafetyCode(hostPub, Buffer.alloc(32, 12).toString("base64"))).not.toBe(
      code1,
    );

    const restCalls: Array<{ method: string; url: string; body?: string }> = [];
    const certJson = JSON.stringify({
      version: 2,
      device_id: "ios-dev-42",
      kind: "mobile",
      name: "iPhone",
      ed25519_pub_b64: "ed==",
      x25519_pub_b64: devPub,
      created_at: 1_700_000_000,
      expires_at: 1_900_000_000,
      identity_sig_b64: "sig==",
    });

    let rawSocket: RawCarrierSocketLike | null = null;
    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "macbook-pro-1",
        remoteCertJson: '{"version":2,"device_id":"macbook-pro-1"}',
      }),
      fetchImpl: async (url, init) => {
        restCalls.push({ method: init.method, url, body: init.body });
        if (init.method === "DELETE" && url.endsWith("/v1/devices/ipad-9")) {
          return { ok: true, status: 204, json: async () => ({}) };
        }
        if (init.method === "POST" && url.endsWith("/v1/enrolments")) {
          return { ok: true, status: 201, json: async () => ({ ok: true }) };
        }
        if (init.method === "GET" && url.endsWith("/v1/enrolments/self")) {
          return {
            ok: true,
            status: 200,
            json: async () => ({
              status: "approved",
              certificate: utf8ToBase64(certJson),
            }),
          };
        }
        return {
          ok: true,
          status: 200,
          json: async () => ({
            version: 1,
            issued_at: 1_700_000_000,
            expires_at: 1_900_000_000,
            revoked_device_ids: [],
            identity_sig_b64: "sig==",
          }),
        };
      },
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
            "X-GitPulse-Signature": "edSig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "s1", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return `enc(${pt})`;
        },
        async tunnelDecrypt(_s, ct) {
          return ct.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose() {},
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      transport,
    });

    // Tampered safety code fails closed before hitting relay
    await expect(
      client.submitPairingEnrollment({
        host_id: "macbook-pro-1",
        relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        host_x25519_pub_b64: hostPub,
        pairing_token: "a".repeat(32),
        device_x25519_pub_b64: devPub,
        derived_safety_code: "000-000",
      }),
    ).rejects.toThrow(/SECURITY VIOLATION/i);

    // Valid locally derived safety code completes relay enrolment & DeviceCertificate v2 verification
    const enrollRes = await client.submitPairingEnrollment({
      host_id: "macbook-pro-1",
      relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      host_x25519_pub_b64: hostPub,
      pairing_token: "a".repeat(32),
      device_x25519_pub_b64: devPub,
      derived_safety_code: code1,
    });
    expect(enrollRes.status).toBe("approved");
    expect(enrollRes.certificate?.version).toBe(2);
    expect(client.getState().pendingMutations["enroll:macbook-pro-1"]?.status).toBe(
      "host_confirmed",
    );

    // Connect Noise IK tunnel and verify transport.previewSteering + transport.revokeDevice (204)
    client.connect();
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "macbook-pro-1:1",
        handshake_resp_b64: "resp==",
      }),
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(client.getState().connectionState).toBe("connected");

    const previewP = client.previewSteering({
      request_id: "noise-prev-1",
      session_key: "claude:repo:1",
      text: "Check logs",
    });
    const respPlain = JSON.stringify({
      type: "steering_preview_resp",
      payload: {
        request_id: "noise-prev-1",
        session_key: "claude:repo:1",
        expect_route: "peer_inbox",
        delivery_mode: "immediate",
      },
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "macbook-pro-1:1:1",
        stream_id: "macbook-pro-1:1",
        seq: 1,
        from_device: "macbook-pro-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "control",
        ciphertext_b64: `enc(${utf8ToBase64(respPlain)})`,
      }),
    });
    const prevResp = await previewP;
    expect(prevResp.expect_route).toBe("peer_inbox");

    await client.revokeDevice("ipad-9");
    expect(
      restCalls.some((c) => c.method === "DELETE" && c.url.endsWith("/v1/devices/ipad-9")),
    ).toBe(true);
  });

  it("enforces source-level guardrails across context, pair, approval, and PTY screens", () => {
    const ctxSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    expect(ctxSrc).not.toContain('"local-host"');

    const clientSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/client/ControlPlaneClient.ts"),
      "utf8",
    );
    expect(clientSrc).not.toContain("device_revoke_req");

    const pairSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/pair.tsx"), "utf8");
    expect(pairSrc).not.toContain("DeviceCertificate v2 enrollment queued");
    expect(pairSrc).toContain("derivePairingSafetyCode");
    expect(pairSrc).toContain("pairHost(");

    const ptySrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/pty/[sessionKey].tsx"), "utf8");
    expect(ptySrc).toContain("try {");
    expect(ptySrc).toContain("sendPtyInput(");
    expect(ptySrc).toContain("enabled={canSendInput}");
  });

  it("renders distinct operator copy for mobile-confirmed vs desktop-resolved, not_applied, cancelled, and expired approvals", () => {
    const mobileConfirmed = describeApprovalResolution(
      {
        ticket_id: "t1",
        host_id: "macbook-pro-1",
        outcome: "applied",
        applied_decision: "allow_once",
        resolved_by: "ios-device-1",
        resolved_at: 1_700_000_000,
      },
      "ios-device-1",
    );
    expect(mobileConfirmed.title).toBe("Confirmed by Host");
    expect(mobileConfirmed.mobileConfirmed).toBe(true);
    expect(mobileConfirmed.tone).toBe("success");

    const desktopResolved = describeApprovalResolution(
      {
        ticket_id: "t2",
        host_id: "macbook-pro-1",
        outcome: "applied",
        applied_decision: "deny",
        resolved_by: "macbook-pro-1",
        resolved_at: 1_700_000_000,
      },
      "ios-device-1",
    );
    expect(desktopResolved.title).toBe("Desktop Resolved");
    expect(desktopResolved.mobileConfirmed).toBe(false);

    const notApplied = describeApprovalResolution(
      {
        ticket_id: "t3",
        host_id: "macbook-pro-1",
        outcome: "not_applied",
        resolved_at: 1_700_000_000,
      },
      "ios-device-1",
    );
    expect(notApplied.title).toBe("Decision Not Applied");
    expect(notApplied.mobileConfirmed).toBe(false);

    const cancelled = describeApprovalResolution(
      {
        ticket_id: "t4",
        host_id: "macbook-pro-1",
        outcome: "cancelled",
        resolved_at: 1_700_000_000,
      },
      "ios-device-1",
    );
    expect(cancelled.title).toBe("Ticket Cancelled");

    const expired = describeApprovalResolution(
      {
        ticket_id: "t5",
        host_id: "macbook-pro-1",
        outcome: "expired",
        resolved_at: 1_700_000_000,
      },
      "ios-device-1",
    );
    expect(expired.title).toBe("Ticket Expired");
  });
});
