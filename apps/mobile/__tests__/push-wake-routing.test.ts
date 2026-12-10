import { describe, expect, it, vi } from "vitest";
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

describe("Mobile push token registration", () => {
  it("requests permissions, retrieves APNs token, signs with WaylodeCrypto.signRelayRequest, and registers with relay", async () => {
    const getPermissionsAsync = vi.fn(async () => ({ status: "undetermined" }));
    const requestPermissionsAsync = vi.fn(async () => ({ status: "granted" }));
    const getDevicePushTokenAsync = vi.fn(async () => ({
      type: "ios",
      data: "apns-hex-token-1234",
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
      token: "apns-hex-token-1234",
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
      token: "apns-hex-token-1234",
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
        getDevicePushTokenAsync: async () => ({ type: "android", data: "fcm-reg-token-999" }),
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
      token: "fcm-reg-token-999",
    });
    expect(requestPermissionsAsync).not.toHaveBeenCalled();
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
});
