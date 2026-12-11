import { describe, expect, it } from "vitest";
import {
  buildCertExpiryWarning,
  CERT_EXPIRED_CLOSE_CODE,
  CERT_EXPIRED_CLOSE_REASON,
  checkPairedHostCertExpiry,
  deriveDeviceCertExpiryBadge,
  isCertificateExpiredError,
  parseCertExpiresAt,
  SECONDS_PER_DAY,
} from "../src/client/certExpiry";
import {
  ControlPlaneClient,
  RELAY_CLOSE_CERT_EXPIRED_REASON,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  type NoiseRelayCryptoFacade,
  type PairedRelayHost,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import type { ApprovalTicket, SessionSnapshot } from "../src/protocol/types";

const BASE_NOW_SEC = 1_750_000_000;
const BASE_NOW_MS = BASE_NOW_SEC * 1000;

const VALID_REVOCATIONS_RESP = {
  version: 1,
  issued_at: BASE_NOW_SEC - 3600,
  expires_at: BASE_NOW_SEC + 86400,
  revoked_device_ids: [],
  identity_sig_b64: "ed25519RevocationSig==",
};

function makeCertJson(deviceId: string, expiresAt?: number): string {
  const payload: Record<string, unknown> = {
    version: 2,
    device_id: deviceId,
  };
  if (expiresAt !== undefined) {
    payload.expires_at = expiresAt;
  }
  return JSON.stringify(payload);
}

function makeTicket(id: string): ApprovalTicket {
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
    summary: "Run tests",
    repo_label: "Waylode",
    issued_at: BASE_NOW_SEC - 60,
    expires_at: BASE_NOW_SEC + 600,
  };
}

function makeSession(key: string): SessionSnapshot {
  return {
    session_key: key,
    repo_path: "/Users/dev/GitPulse",
    repo_label: "waylode/relay-daemon",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "claude",
    title: "Relay daemon session",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: BASE_NOW_MS,
  };
}

function createTransportHarness(options: {
  getPairedHost: () => PairedRelayHost | null;
  getNowMs?: () => number;
  tunnelInitiatorNew?: NoiseRelayCryptoFacade["tunnelInitiatorNew"];
  fetchImpl?: (
    url: string,
    init: { method: string; headers: Record<string, string> },
  ) => Promise<{ ok: boolean; status: number; json: () => Promise<unknown> }>;
}) {
  let rawSocket: RawCarrierSocketLike | null = null;
  const rawSockets: RawCarrierSocketLike[] = [];
  let socketCreateCount = 0;
  let initiatorCallCount = 0;
  let scheduledTimers: Array<{ fn: () => void; ms: number }> = [];

  const transport = createNoiseRelayTransport({
    relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    getDeviceId: () => "ios-dev-42",
    getHostEpoch: () => 4,
    getPairedHost: options.getPairedHost,
    now: options.getNowMs ?? (() => BASE_NOW_MS),
    fetchImpl:
      options.fetchImpl ??
      (async () => ({
        ok: true,
        status: 200,
        async json() {
          return VALID_REVOCATIONS_RESP;
        },
      })),
    createRawSocket: () => {
      socketCreateCount += 1;
      const sock: RawCarrierSocketLike = {
        send() {},
        close() {},
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
      };
      rawSocket = sock;
      rawSockets.push(sock);
      return sock;
    },
    crypto: {
      async signRelayRequest() {
        return {
          "X-GitPulse-Device": "ios-dev-42",
          "X-GitPulse-Timestamp": String(BASE_NOW_MS),
          "X-GitPulse-Signature": "ed25519SigB64==",
        };
      },
      async tunnelInitiatorNew(params) {
        initiatorCallCount += 1;
        if (options.tunnelInitiatorNew) {
          return options.tunnelInitiatorNew(params);
        }
        return { session_id: "noise-sess-1", handshake_init_b64: "initB64==" };
      },
      async tunnelHandshakeComplete(sessionId) {
        return { session_id: sessionId, handshake_hash_b64: "hashB64==" };
      },
      async tunnelEncrypt(_sessionId, pt) {
        return `enc(${pt})`;
      },
      async tunnelDecrypt(_sessionId, ct) {
        return ct;
      },
      async tunnelClose() {},
    },
  });

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-dev-42",
    transport,
    now: options.getNowMs ?? (() => BASE_NOW_MS),
    random: () => 0.5,
    scheduleTimer: (fn, ms) => {
      scheduledTimers.push({ fn, ms });
      return scheduledTimers.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer: () => {
      scheduledTimers = [];
    },
  });

  return {
    client,
    getRawSocket: () => rawSocket,
    getRawSockets: () => rawSockets,
    getSocketCreateCount: () => socketCreateCount,
    getInitiatorCallCount: () => initiatorCallCount,
    getTimers: () => scheduledTimers,
  };
}

describe("certExpiry helpers", () => {
  it("parses expires_at safely and returns null for absent or invalid payloads", () => {
    expect(parseCertExpiresAt(makeCertJson("dev-1", BASE_NOW_SEC + 100))).toBe(BASE_NOW_SEC + 100);
    expect(parseCertExpiresAt(makeCertJson("dev-1"))).toBeNull();
    expect(parseCertExpiresAt("not-json")).toBeNull();
    expect(parseCertExpiresAt("[]")).toBeNull();
    expect(parseCertExpiresAt(JSON.stringify({ expires_at: "soon" }))).toBeNull();
    expect(parseCertExpiresAt(undefined)).toBeNull();
  });

  it("classifies expired device and host certificates at nowSec >= expires_at", () => {
    const exactBoundary = checkPairedHostCertExpiry(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("dev-1", BASE_NOW_SEC),
      },
      BASE_NOW_MS,
    );
    expect(exactBoundary.status).toBe("expired");
    expect(exactBoundary.target).toBe("device");
    expect(exactBoundary.daysRemaining).toBe(0);

    const hostExpired = checkPairedHostCertExpiry(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC - 10),
        deviceCertJson: makeCertJson("dev-1", BASE_NOW_SEC + 15 * SECONDS_PER_DAY),
      },
      BASE_NOW_MS,
    );
    expect(hostExpired.status).toBe("expired");
    expect(hostExpired.target).toBe("host");
    expect(hostExpired.daysRemaining).toBe(0);
  });

  it("computes the 7-day pre-expiry warning threshold accurately", () => {
    // Exactly 7 days remaining -> healthy, no warning
    const atSevenDays = buildCertExpiryWarning(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC + 30 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("dev-1", BASE_NOW_SEC + 7 * SECONDS_PER_DAY),
      },
      BASE_NOW_MS,
    );
    expect(atSevenDays).toBeNull();

    // 5 days remaining -> warning with exact days remaining
    const atFiveDays = buildCertExpiryWarning(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC + 25 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("dev-1", BASE_NOW_SEC + 5 * SECONDS_PER_DAY),
      },
      BASE_NOW_MS,
    );
    expect(atFiveDays).not.toBeNull();
    expect(atFiveDays?.daysRemaining).toBe(5);
    expect(atFiveDays?.title).toContain("5 days");
    expect(atFiveDays?.message).toContain("5 days");

    // Final 12 hours -> 1 day remaining (singular)
    const atTwelveHours = buildCertExpiryWarning(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC + 12 * 3600),
      },
      BASE_NOW_MS,
    );
    expect(atTwelveHours).not.toBeNull();
    expect(atTwelveHours?.target).toBe("host");
    expect(atTwelveHours?.daysRemaining).toBe(1);
    expect(atTwelveHours?.title).toContain("1 day");
    expect(atTwelveHours?.title).not.toContain("1 days");

    // Already expired -> warning is null (handled by error banner instead)
    const expired = buildCertExpiryWarning(
      {
        remoteCertJson: makeCertJson("host-1", BASE_NOW_SEC - 1),
      },
      BASE_NOW_MS,
    );
    expect(expired).toBeNull();
  });

  it("classifies ProtocolError::Expired for certificates without false positives on revocation lists", () => {
    expect(isCertificateExpiredError(new Error("expired: device certificate"))).toBe(true);
    expect(isCertificateExpiredError(new Error('ProtocolError::Expired("device certificate")'))).toBe(
      true,
    );
    expect(isCertificateExpiredError("cert_expired")).toBe(true);
    expect(isCertificateExpiredError(new Error("Device certificate has expired"))).toBe(true);

    // Must NOT misclassify revocation list, approval, steering, or generic errors
    expect(isCertificateExpiredError(new Error("expired: revocation list"))).toBe(false);
    expect(isCertificateExpiredError(new Error('ProtocolError::Expired("revocation list")'))).toBe(
      false,
    );
    expect(isCertificateExpiredError(new Error("expired: approval decision"))).toBe(false);
    expect(isCertificateExpiredError(new Error("expired: steering confirm"))).toBe(false);
    expect(isCertificateExpiredError(new Error("noise handshake failed"))).toBe(false);
  });

  it("derives device row expiry badges for Pair & Devices screen", () => {
    expect(deriveDeviceCertExpiryBadge(BASE_NOW_SEC, BASE_NOW_MS)).toMatchObject({
      label: "Expired",
      tone: "danger",
      expired: true,
      daysRemaining: 0,
    });

    expect(
      deriveDeviceCertExpiryBadge(BASE_NOW_SEC + 3 * SECONDS_PER_DAY, BASE_NOW_MS),
    ).toMatchObject({
      label: "Expires in 3d",
      tone: "warning",
      expired: false,
      expiringSoon: true,
      daysRemaining: 3,
    });

    expect(
      deriveDeviceCertExpiryBadge(BASE_NOW_SEC + 20 * SECONDS_PER_DAY, BASE_NOW_MS),
    ).toMatchObject({
      label: "Expires in 20d",
      tone: "neutral",
      expired: false,
      expiringSoon: false,
      daysRemaining: 20,
    });
  });
});

describe("noiseRelayTransport + ControlPlaneClient certificate expiry handling", () => {
  it("fails closed with cert_expired before tunnelInitiatorNew and halts reconnect loops when device cert is expired", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC),
      }),
    });

    // Seed last-known session and open ticket before connecting
    harness.client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 4,
      seq: 12,
      sessions: [makeSession("claude:repo:1")],
      open_tickets: [makeTicket("tkt-1")],
      probe_gaps: [],
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.getSocketCreateCount()).toBe(0);
    expect(harness.getInitiatorCallCount()).toBe(0);
    expect(harness.getTimers()).toHaveLength(0);

    const state = harness.client.getState();
    expect(state.connectionState).toBe("cert_expired");
    expect(state.openTickets).toHaveLength(0);
    expect(state.sessions).toHaveLength(1);
    expect(state.banners[0]?.kind).toBe("cert_expired");
    expect(state.banners[0]?.severity).toBe("error");

    // Expired error banner must remain persistent until re-pair
    const expiredBannerId = state.banners[0]!.id;
    harness.client.dismissBanner(expiredBannerId);
    expect(harness.client.getState().banners.some((b) => b.id === expiredBannerId)).toBe(true);
  });

  it("fails closed with cert_expired before tunnelInitiatorNew when host cert expires during connect", async () => {
    let nowMs = BASE_NOW_MS;
    const harness = createTransportHarness({
      getNowMs: () => nowMs,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 5),
        deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
      }),
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    expect(harness.getSocketCreateCount()).toBe(1);

    // Advance clock past host cert expiry before onopen triggers setupTunnel
    nowMs = (BASE_NOW_SEC + 10) * 1000;
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.getInitiatorCallCount()).toBe(0);
    expect(harness.getTimers()).toHaveLength(0);
    expect(harness.client.getState().connectionState).toBe("cert_expired");
    expect(harness.client.getState().banners[0]?.kind).toBe("cert_expired");
  });

  it("maps native ProtocolError::Expired from tunnelInitiatorNew to cert_expired and stops reconnects", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        // Omit expires_at so the pre-check defers to native WaylodeCrypto
        remoteCertJson: makeCertJson("mac-studio-1"),
        deviceCertJson: makeCertJson("ios-dev-42"),
      }),
      tunnelInitiatorNew: async () => {
        throw new Error('ProtocolError::Expired("device certificate")');
      },
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.getInitiatorCallCount()).toBe(1);
    expect(harness.getTimers()).toHaveLength(0);
    expect(harness.client.getState().connectionState).toBe("cert_expired");
    expect(harness.client.getState().banners[0]?.kind).toBe("cert_expired");
  });

  it("does not misclassify revocation list expiry as cert_expired and keeps normal reconnect behavior", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1"),
        deviceCertJson: makeCertJson("ios-dev-42"),
      }),
      tunnelInitiatorNew: async () => {
        throw new Error("expired: revocation list");
      },
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.client.getState().connectionState).toBe("disconnected");
    expect(harness.getTimers()).toHaveLength(1);
    expect(harness.client.getState().banners.some((b) => b.kind === "cert_expired")).toBe(false);
  });

  it("clears cert_expired banner once the user re-pairs and reconnects", async () => {
    let certExpiresAt = BASE_NOW_SEC - 10;
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("ios-dev-42", certExpiresAt),
      }),
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    expect(harness.client.getState().connectionState).toBe("cert_expired");
    expect(harness.client.getState().banners[0]?.kind).toBe("cert_expired");

    // Simulate user re-pairing with a fresh 30-day certificate and reconnecting
    certExpiresAt = BASE_NOW_SEC + 30 * SECONDS_PER_DAY;
    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:4",
        handshake_resp_b64: "respB64==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.client.getState().connectionState).toBe("connected");
    expect(harness.client.getState().banners.some((b) => b.kind === "cert_expired")).toBe(false);
    expect(RELAY_CLOSE_CERT_EXPIRED_REASON).toBe(CERT_EXPIRED_CLOSE_REASON);
    expect(CERT_EXPIRED_CLOSE_CODE).toBe(1008);
  });

  it("ignores spoofed cert_expired close reason from the remote relay and keeps reconnecting", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
      }),
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:4",
        handshake_resp_b64: "respB64==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));
    expect(harness.client.getState().connectionState).toBe("connected");

    // Remote relay closes the carrier WebSocket with spoofed "cert_expired" reason.
    harness.getRawSocket()!.onclose?.({ code: 1008, reason: CERT_EXPIRED_CLOSE_REASON });
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.client.getState().connectionState).toBe("disconnected");
    expect(harness.getTimers()).toHaveLength(1);
    expect(harness.client.getState().banners.some((b) => b.kind === "cert_expired")).toBe(false);
  });

  it("ignores stale socket onclose events after a newer connect replaces the tunnel", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
      }),
    });

    // First connection attempt opens socket #1
    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    const firstSocket = harness.getRawSockets()[0]!;

    // Second connection attempt replaces tunnel with socket #2 and completes handshake
    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    const secondSocket = harness.getRawSockets()[1]!;
    secondSocket.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    secondSocket.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:4",
        handshake_resp_b64: "respB64==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));
    expect(harness.client.getState().connectionState).toBe("connected");

    // Stale close from socket #1 must NOT disrupt the live socket #2 connection
    firstSocket.onclose?.({ code: 1006, reason: "stale_close" });
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.client.getState().connectionState).toBe("connected");
    expect(harness.getTimers()).toHaveLength(0);
  });

  it("rejects confirmSteering immediately when connectionState is cert_expired", async () => {
    const harness = createTransportHarness({
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
        deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC - 10),
      }),
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    expect(harness.client.getState().connectionState).toBe("cert_expired");

    const receipt = await harness.client.confirmSteering({
      request_id: "req-steer-1",
      session_key: "claude:repo:1",
      expect_route: "idle_wake",
      text: "Hello",
      signed: {
        host_id: "mac-studio-1",
        session_key: "claude:repo:1",
        request_id: "req-steer-1",
        expect_route: "idle_wake",
        text_sha256: "b".repeat(64),
        issued_at: BASE_NOW_SEC,
        expires_at: BASE_NOW_SEC + 300,
        nonce: "nonce-cert-exp-1",
        device_id: "ios-dev-42",
        sig_p256_der_b64: "MEUCIQDcert==",
      },
    });
    expect(receipt.status).toBe("rejected");
    expect(receipt.reason).toMatch(/expired/i);
  });

  it("aborts tunnel setup if pairedHost changes while revocations fetch is in flight", async () => {
    let pairedHost: PairedRelayHost = {
      hostId: "mac-studio-1",
      remoteCertJson: makeCertJson("mac-studio-1", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
      deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC + 20 * SECONDS_PER_DAY),
    };
    let resolveRevocations: (() => void) | null = null;

    const harness = createTransportHarness({
      getPairedHost: () => pairedHost,
      fetchImpl: () =>
        new Promise((resolve) => {
          resolveRevocations = () =>
            resolve({
              ok: true,
              status: 200,
              async json() {
                return VALID_REVOCATIONS_RESP;
              },
            });
        }),
    });

    harness.client.connect();
    await new Promise((r) => setTimeout(r, 15));
    harness.getRawSocket()!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    // Swap paired host before the revocations fetch resolves
    pairedHost = {
      hostId: "mac-studio-2",
      remoteCertJson: makeCertJson("mac-studio-2", BASE_NOW_SEC + 30 * SECONDS_PER_DAY),
      deviceCertJson: makeCertJson("ios-dev-42", BASE_NOW_SEC + 30 * SECONDS_PER_DAY),
    };
    resolveRevocations!();
    await new Promise((r) => setTimeout(r, 15));

    expect(harness.getInitiatorCallCount()).toBe(0);
    expect(harness.client.getState().connectionState).toBe("disconnected");
  });
});
