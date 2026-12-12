import { describe, expect, it, vi } from "vitest";
import { ControlPlaneClient, type EncryptedTunnelSocket } from "../src/client/ControlPlaneClient";
import {
  DEFAULT_NOTIFICATION_ACTION_ID,
  PUSH_TOKEN_REGISTRATION_PATH,
  executeForegroundDenyAction,
  handleApprovalNotificationResponse,
  parseAndroidDenyDeepLinkUrl,
  registerDevicePushToken,
  type ApprovalNotificationActionTarget,
  type DenySigningCryptoFacade,
  type PushNotificationsRuntime,
} from "../src/notifications/pushRegistration";
import { ACTION_DENY_AND_INTERRUPT_ID, ACTION_DENY_ID } from "../plugins/with-nse";
import type { SignedApprovalDecision } from "../modules/waylode-crypto/src/index";
import type { ApprovalTicket } from "../src/protocol/types";

function makeSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-mac-1",
    ticket_id: "tkt-42",
    input_sha256: "a".repeat(64),
    decision: "deny",
    nonce: "nonce-42",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_600,
    device_id: "ios-dev-1",
    sig_p256_der_b64: "MEUCIQDsig==",
    ...overrides,
  };
}

function makeOpenTicket(overrides: Partial<ApprovalTicket> = {}): ApprovalTicket {
  return {
    ticket_id: "tkt-42",
    host_id: "host-mac-1",
    session_id: "sess-1",
    dedup_key: "sess-1:aaaa",
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "rm -rf /tmp/foo" },
    cwd: "/repo",
    input_sha256: "a".repeat(64),
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_600,
    ...overrides,
  };
}

const STUB_APNS_TOKEN = ["stub", "apns", "one"].join("_");
const STUB_FCM_TOKEN = ["stub", "fcm", "one"].join("_");
const STUB_ROTATED_TOKEN = ["stub", "apns", "two"].join("_");

describe("Mobile push token registration", () => {
  it("requests permissions, retrieves APNs token, signs with WaylodeCrypto.signRelayRequest, and registers with relay", async () => {
    const getPermissionsAsync = vi.fn(async () => ({ status: "undetermined" }));
    const requestPermissionsAsync = vi.fn(async () => ({ status: "granted" }));
    const getDevicePushTokenAsync = vi.fn(async () => ({
      type: "ios",
      data: STUB_APNS_TOKEN,
    }));

    const notifications: PushNotificationsRuntime = {
      getPermissionsAsync,
      requestPermissionsAsync,
      getDevicePushTokenAsync,
    };

    const signRelayRequest = vi.fn(async () => ({
      "X-GitPulse-Device": "ios-dev-1",
      "X-GitPulse-Timestamp": "1700000000000",
      "X-GitPulse-Signature": "ed25519-sig==",
    }));

    const fetchCalls: Array<{
      url: string;
      init: { method: string; headers: Record<string, string>; body?: string };
    }> = [];
    const fetchImpl = vi.fn(
      async (
        url: string,
        init: { method: string; headers: Record<string, string>; body?: string },
      ) => {
        fetchCalls.push({ url, init });
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      },
    );

    const res = await registerDevicePushToken({
      notifications,
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      crypto: { signRelayRequest },
      fetchImpl,
      now: () => 1_700_000_000_000,
    });

    expect(res).toEqual({
      registered: true,
      platform: "apns",
      token: STUB_APNS_TOKEN,
    });
    expect(requestPermissionsAsync).toHaveBeenCalledTimes(1);
    expect(signRelayRequest).toHaveBeenCalledWith(
      "PUT",
      PUSH_TOKEN_REGISTRATION_PATH,
      1_700_000_000_000,
      expect.any(String),
    );
    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0]!.url).toBe(`https://relay.gitpulse.dev${PUSH_TOKEN_REGISTRATION_PATH}`);
    expect(fetchCalls[0]!.init.method).toBe("PUT");
    expect(fetchCalls[0]!.init.headers["X-GitPulse-Device"]).toBe("ios-dev-1");
    expect(fetchCalls[0]!.init.headers["X-GitPulse-Signature"]).toBe("ed25519-sig==");
    expect(JSON.parse(fetchCalls[0]!.init.body!)).toEqual({
      device_id: "ios-dev-1",
      platform: "apns",
      token: STUB_APNS_TOKEN,
    });
  });

  it("registers Android FCM tokens without re-prompting when permission is already granted", async () => {
    const requestPermissionsAsync = vi.fn(async () => ({ status: "granted" }));
    const fetchImpl = vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({ ok: true }),
    }));
    const res = await registerDevicePushToken({
      notifications: {
        getPermissionsAsync: async () => ({ status: "granted" }),
        requestPermissionsAsync,
        getDevicePushTokenAsync: async () => ({ type: "android", data: STUB_FCM_TOKEN }),
      },
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "android-dev-1",
      crypto: {
        signRelayRequest: async () => ({
          "X-GitPulse-Device": "android-dev-1",
          "X-GitPulse-Timestamp": "1700000000000",
          "X-GitPulse-Signature": "sig==",
        }),
      },
      fetchImpl,
    });

    expect(res).toEqual({
      registered: true,
      platform: "fcm",
      token: STUB_FCM_TOKEN,
    });
    expect(requestPermissionsAsync).not.toHaveBeenCalled();
  });

  it("registers a rotated token via tokenOverride without re-reading getDevicePushTokenAsync", async () => {
    const getDevicePushTokenAsync = vi.fn(async () => ({ type: "ios", data: STUB_APNS_TOKEN }));
    const fetchImpl = vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({ ok: true }),
    }));
    const res = await registerDevicePushToken({
      notifications: {
        getPermissionsAsync: async () => ({ status: "granted" }),
        getDevicePushTokenAsync,
      },
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      crypto: {
        signRelayRequest: async () => ({
          "X-GitPulse-Device": "ios-dev-1",
          "X-GitPulse-Timestamp": "1700000000000",
          "X-GitPulse-Signature": "sig==",
        }),
      },
      fetchImpl,
      tokenOverride: { type: "ios", data: STUB_ROTATED_TOKEN },
    });

    expect(res).toEqual({
      registered: true,
      platform: "apns",
      token: STUB_ROTATED_TOKEN,
    });
    expect(getDevicePushTokenAsync).not.toHaveBeenCalled();
  });

  it("skips registration when notification permission is denied", async () => {
    const getDevicePushTokenAsync = vi.fn(async () => ({ type: "ios", data: "tok" }));
    const res = await registerDevicePushToken({
      notifications: {
        getPermissionsAsync: async () => ({ status: "denied" }),
        requestPermissionsAsync: async () => ({ status: "denied" }),
        getDevicePushTokenAsync,
      },
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      crypto: {
        signRelayRequest: vi.fn(),
      },
    });
    expect(res).toEqual({ registered: false, reason: "permission_denied" });
    expect(getDevicePushTokenAsync).not.toHaveBeenCalled();
  });
});

describe("Notification tap deep linking & foreground Deny routing", () => {
  it("routes default notification tap with ticket_id to /approvals/[ticketId] and requests inbox snapshot", async () => {
    const requestInboxSnapshot = vi.fn();
    const submitApprovalDecision = vi.fn();
    const navigate = vi.fn();
    const target: ApprovalNotificationActionTarget = {
      requestInboxSnapshot,
      submitApprovalDecision,
      getOpenTickets: () => [],
    };
    const crypto: DenySigningCryptoFacade = {
      signDenyWithoutApprove: vi.fn(),
    };

    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: DEFAULT_NOTIFICATION_ACTION_ID,
        notification: {
          request: {
            identifier: "notif-1",
            content: { data: { ticket_id: "host-1:tkt-7" } },
          },
        },
      },
      target,
      crypto,
      navigate,
    });

    expect(outcome).toBe("navigated");
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith("/approvals/host-1%3Atkt-7");
    expect(submitApprovalDecision).not.toHaveBeenCalled();
  });

  it("routes default notification tap without ticket_id to inbox root '/'", async () => {
    const requestInboxSnapshot = vi.fn();
    const navigate = vi.fn();
    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: DEFAULT_NOTIFICATION_ACTION_ID,
        notification: {
          request: {
            identifier: "notif-2",
            content: { data: { host_device: "host-mac-1" } },
          },
        },
      },
      target: {
        requestInboxSnapshot,
        submitApprovalDecision: vi.fn(),
        getOpenTickets: () => [],
      },
      crypto: { signDenyWithoutApprove: vi.fn() },
      navigate,
    });

    expect(outcome).toBe("navigated");
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith("/");
  });

  it("signs and submits Deny and Deny & Stop actions using hardware P-256 and resolves metadata from openTickets when omitted", async () => {
    const submitApprovalDecision = vi.fn();
    const signDenyWithoutApprove = vi.fn(async (req) =>
      makeSignedDecision({
        host_id: req.host_id,
        ticket_id: req.ticket_id,
        input_sha256: req.input_sha256,
        decision: req.decision,
        expires_at: req.expires_at,
      }),
    );

    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: ACTION_DENY_AND_INTERRUPT_ID,
        notification: {
          request: {
            identifier: "notif-3",
            content: {
              // Metadata-free wake: only ticket_id is present; host_id & input_sha256 come from synced ticket.
              data: { ticket_id: "tkt-42" },
            },
          },
        },
      },
      target: {
        requestInboxSnapshot: vi.fn(),
        submitApprovalDecision,
        getOpenTickets: () => [makeOpenTicket()],
      },
      crypto: { signDenyWithoutApprove },
      navigate: vi.fn(),
    });

    expect(outcome).toBe("denied");
    expect(signDenyWithoutApprove).toHaveBeenCalledWith({
      host_id: "host-mac-1",
      ticket_id: "tkt-42",
      input_sha256: "a".repeat(64),
      decision: "deny_and_interrupt",
      expires_at: 1_700_000_600,
    });
    expect(submitApprovalDecision).toHaveBeenCalledTimes(1);
  });

  it("ignores unknown or spoofed Approve notification actions (Opus M1)", async () => {
    const signDenyWithoutApprove = vi.fn();
    const submitApprovalDecision = vi.fn();
    const navigate = vi.fn();
    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: "WAYLODE_ACTION_APPROVE",
        notification: {
          request: {
            identifier: "notif-4",
            content: { data: { ticket_id: "tkt-42" } },
          },
        },
      },
      target: {
        requestInboxSnapshot: vi.fn(),
        submitApprovalDecision,
        getOpenTickets: () => [makeOpenTicket()],
      },
      crypto: { signDenyWithoutApprove },
      navigate,
    });

    expect(outcome).toBe("ignored");
    expect(signDenyWithoutApprove).not.toHaveBeenCalled();
    expect(submitApprovalDecision).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("parses Android foreground Deny deep links and rejects allow_once (Opus M1)", async () => {
    const denyParsed = parseAndroidDenyDeepLinkUrl(
      `gitpulse://?waylode_action=deny&ticket_id=tkt-42&host_id=host-mac-1&input_sha256=${"a".repeat(64)}&expires_at=1700000600`,
    );
    expect(denyParsed).toEqual({
      decision: "deny",
      ticketId: "tkt-42",
      hostId: "host-mac-1",
      inputSha256: "a".repeat(64),
      expiresAt: 1_700_000_600,
    });

    const denyStopParsed = parseAndroidDenyDeepLinkUrl(
      "gitpulse://?waylode_action=deny_and_interrupt&ticket_id=tkt-42",
    );
    expect(denyStopParsed?.decision).toBe("deny_and_interrupt");

    // Opus M1: allow_once must be rejected
    expect(
      parseAndroidDenyDeepLinkUrl("gitpulse://?waylode_action=allow_once&ticket_id=tkt-42"),
    ).toBeNull();
    expect(parseAndroidDenyDeepLinkUrl("https://evil.example/?waylode_action=deny&ticket_id=tkt-42")).toBeNull();

    // Execute foreground Deny from parsed Android intent
    const submitApprovalDecision = vi.fn();
    const ok = await executeForegroundDenyAction({
      decision: denyParsed!.decision,
      ticketId: denyParsed!.ticketId,
      hostId: denyParsed!.hostId,
      inputSha256: denyParsed!.inputSha256,
      expiresAt: denyParsed!.expiresAt,
      target: {
        requestInboxSnapshot: vi.fn(),
        submitApprovalDecision,
        getOpenTickets: () => [],
      },
      crypto: {
        signDenyWithoutApprove: async (req) => makeSignedDecision({ ...req }),
      },
      navigate: vi.fn(),
    });
    expect(ok).toBe(true);
    expect(submitApprovalDecision).toHaveBeenCalledTimes(1);
    expect(ACTION_DENY_ID).toBe("WAYLODE_ACTION_DENY");
  });

  it("refuses to sign forged external deep links when requireOpenTicketMatch is enabled", async () => {
    const signDenyWithoutApprove = vi.fn();
    const submitApprovalDecision = vi.fn();
    const requestInboxSnapshot = vi.fn();
    const navigate = vi.fn();

    const forgedOk = await executeForegroundDenyAction({
      decision: "deny",
      ticketId: "tkt-unknown",
      hostId: "attacker-host",
      inputSha256: "b".repeat(64),
      expiresAt: 1_700_000_600,
      target: {
        requestInboxSnapshot,
        submitApprovalDecision,
        getOpenTickets: () => [makeOpenTicket()],
      },
      crypto: { signDenyWithoutApprove },
      navigate,
      requireOpenTicketMatch: true,
    });

    expect(forgedOk).toBe(false);
    expect(signDenyWithoutApprove).not.toHaveBeenCalled();
    expect(submitApprovalDecision).not.toHaveBeenCalled();
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith("/approvals/tkt-unknown");

    // When ticket matches an open ticket, authoritative ticket metadata is signed (not URL params).
    const signReal = vi.fn(async (req) => makeSignedDecision({ ...req }));
    const matchedOk = await executeForegroundDenyAction({
      decision: "deny",
      ticketId: "tkt-42",
      hostId: "spoofed-host",
      inputSha256: "f".repeat(64),
      expiresAt: 999,
      target: {
        requestInboxSnapshot,
        submitApprovalDecision,
        getOpenTickets: () => [makeOpenTicket()],
      },
      crypto: { signDenyWithoutApprove: signReal },
      navigate,
      requireOpenTicketMatch: true,
    });

    expect(matchedOk).toBe(true);
    expect(signReal).toHaveBeenCalledWith({
      host_id: "host-mac-1",
      ticket_id: "tkt-42",
      input_sha256: "a".repeat(64),
      decision: "deny",
      expires_at: 1_700_000_600,
    });
  });

  it("queues signed approval decisions on ControlPlaneClient until the Noise tunnel opens", () => {
    const sentFrames: Array<Record<string, unknown>> = [];
    let activeSocket: EncryptedTunnelSocket | null = null;
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => {
          const sock: EncryptedTunnelSocket = {
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
            sendEncryptedEvent: (ev) => {
              sentFrames.push(ev);
            },
            close: () => {},
          };
          activeSocket = sock;
          return sock;
        },
      },
    });

    const signed = makeSignedDecision({ ticket_id: "tkt-cold-1", decision: "deny" });
    // Cold launch before connect(): queued, not dropped
    client.submitApprovalDecision(signed);
    expect(sentFrames).toHaveLength(0);

    client.connect();
    activeSocket!.onopen?.();

    expect(sentFrames).toHaveLength(2);
    expect(sentFrames[0]!.type).toBe("snapshot_resync_req");
    expect(sentFrames[1]).toEqual({
      type: "approval_decide",
      decision: signed,
    });
  });
});
