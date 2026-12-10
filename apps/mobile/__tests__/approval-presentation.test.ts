import { describe, expect, it } from "vitest";
import {
  DEFAULT_NOTIFICATION_ACTION_ID,
  extractTicketIdFromNotificationData,
  handleApprovalNotificationResponse,
  registerApprovalNotificationPresentation,
  registerPushTokenWithRelay,
  type ApprovalNotificationsModule,
  type DevicePushTokenLike,
} from "../src/notifications/approvalPresentation";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  NOTIFICATION_CATEGORIES,
} from "../plugins/with-nse";
import type { DenyOnlySignRequest, SignedApprovalDecision } from "@waylode/crypto";

type Handler = Parameters<NonNullable<ApprovalNotificationsModule["setNotificationHandler"]>>[0];

function fakeNotifications() {
  const registrations: { id: string; actions: string[]; settle: (ok: boolean) => void }[] = [];
  let handler: Handler = null;
  const module: ApprovalNotificationsModule = {
    setNotificationCategoryAsync: (id, actions) =>
      new Promise((resolve, reject) => {
        registrations.push({
          id,
          actions: actions.map((a) => a.identifier),
          settle: (ok) => (ok ? resolve(undefined) : reject(new Error("native refused"))),
        });
      }),
    setNotificationHandler: (h) => {
      handler = h;
    },
  };
  return { module, registrations, handler: () => handler };
}

const settled = async (p: Promise<unknown>): Promise<boolean> => {
  let done = false;
  void p.then(() => {
    done = true;
  });
  await new Promise((r) => setTimeout(r, 10));
  return done;
};

describe("approval notification presentation waits for the Deny categories", () => {
  it("registers only Deny and Deny & Stop, and holds a foreground alert until they are registered", async () => {
    const n = fakeNotifications();
    const registered = registerApprovalNotificationPresentation(n.module, NOTIFICATION_CATEGORIES);

    expect(n.registrations.map((r) => r.actions)).toEqual([[ACTION_DENY_ID, ACTION_DENY_AND_INTERRUPT_ID]]);
    const handler = n.handler();
    expect(handler).not.toBeNull();

    // An alert arriving now must not be answered while the registration is pending.
    const presentation = handler!.handleNotification();
    expect(await settled(presentation)).toBe(false);

    n.registrations[0]!.settle(true);
    expect(await registered).toBe(true);
    expect(await presentation).toEqual({
      shouldShowBanner: true,
      shouldShowList: true,
      shouldPlaySound: true,
      shouldSetBadge: true,
    });
  });

  it("still presents the alert, and reports false, when a registration fails", async () => {
    const n = fakeNotifications();
    const registered = registerApprovalNotificationPresentation(n.module, NOTIFICATION_CATEGORIES);
    const presentation = n.handler()!.handleNotification();
    n.registrations[0]!.settle(false);
    expect(await registered).toBe(false);
    expect((await presentation).shouldShowBanner).toBe(true);
  });

  it("refuses an Approve action before any registration or handler is installed", () => {
    const n = fakeNotifications();
    expect(() =>
      registerApprovalNotificationPresentation(n.module, [
        {
          identifier: "approval",
          allowApproveOnLockScreen: false,
          actions: [
            {
              identifier: "approve",
              buttonTitle: "Approve",
              options: { opensAppToForeground: false, isDestructive: false, isAuthenticationRequired: true },
            },
          ],
        },
      ] as unknown as typeof NOTIFICATION_CATEGORIES),
    ).toThrow();
    expect(n.registrations).toHaveLength(0);
    expect(n.handler()).toBeNull();
  });
});

describe("push token registration and notification response routing", () => {
  it("requests permission, uploads native device push token, and re-uploads on rotation", async () => {
    const uploads: Array<{ platform: string; token: string }> = [];
    let pushListener: ((token: DevicePushTokenLike) => void) | null = null;
    let removed = false;

    const mod: ApprovalNotificationsModule = {
      getPermissionsAsync: async () => ({ status: "undetermined" }),
      requestPermissionsAsync: async () => ({ status: "granted" }),
      getDevicePushTokenAsync: async () => ({ type: "ios", data: "apns-token-1" }),
      addPushTokenListener: (cb) => {
        pushListener = cb;
        return {
          remove: () => {
            removed = true;
          },
        };
      },
    };

    const res = await registerPushTokenWithRelay(mod, async (payload) => {
      uploads.push(payload);
    });
    expect(res.registered).toBe(true);
    expect(res.platform).toBe("ios");
    expect(res.token).toBe("apns-token-1");
    expect(uploads).toEqual([{ platform: "ios", token: "apns-token-1" }]);

    // Token rotation triggers signed re-upload
    pushListener!({ type: "ios", data: "apns-token-2" });
    await new Promise((r) => setTimeout(r, 10));
    expect(uploads).toEqual([
      { platform: "ios", token: "apns-token-1" },
      { platform: "ios", token: "apns-token-2" },
    ]);

    res.removeListener();
    expect(removed).toBe(true);
  });

  it("returns permission_denied without uploading when notification permission is refused", async () => {
    const uploads: Array<{ platform: string; token: string }> = [];
    const mod: ApprovalNotificationsModule = {
      getPermissionsAsync: async () => ({ status: "denied" }),
      requestPermissionsAsync: async () => ({ status: "denied" }),
      getDevicePushTokenAsync: async () => ({ type: "android", data: "fcm-should-not-upload" }),
    };

    const res = await registerPushTokenWithRelay(mod, async (payload) => {
      uploads.push(payload);
    });
    expect(res.registered).toBe(false);
    expect(res.reason).toBe("permission_denied");
    expect(uploads).toHaveLength(0);
  });

  it("routes default taps (with deep_link fallback), deduplicates cold-start responses, and signs Deny actions", async () => {
    expect(extractTicketIdFromNotificationData({ ticket_id: "tkt-1" })).toBe("tkt-1");
    expect(
      extractTicketIdFromNotificationData({ deep_link: "waylode://approvals/tkt-deep%2D2" }),
    ).toBe("tkt-deep-2");

    const navigated: string[] = [];
    const signedCalls: DenyOnlySignRequest[] = [];
    const submitted: SignedApprovalDecision[] = [];
    const handledIds = new Set<string>();

    const deps = {
      handledIds,
      nowSec: () => 1_700_000_000,
      navigateToApproval: (id: string) => navigated.push(id),
      signDenyWithoutApprove: async (req: DenyOnlySignRequest): Promise<SignedApprovalDecision> => {
        signedCalls.push(req);
        return {
          host_id: req.host_id,
          ticket_id: req.ticket_id,
          input_sha256: req.input_sha256,
          decision: req.decision,
          key_scope: "background_deny_only",
          nonce: "n-1",
          issued_at: 1_700_000_000,
          expires_at: req.expires_at,
          device_id: "ios-dev-1",
          sig_p256_der_b64: "MEUCIQDdeny==",
        };
      },
      submitApprovalDecision: (signed: SignedApprovalDecision) => submitted.push(signed),
    };

    const tapResponse = {
      actionIdentifier: DEFAULT_NOTIFICATION_ACTION_ID,
      notification: {
        request: {
          identifier: "notif-1",
          content: { data: { deep_link: "waylode://approvals/tkt-cold-1" } },
        },
      },
    };

    expect(await handleApprovalNotificationResponse(tapResponse, deps)).toBe("navigated");
    // Re-delivering the same cold-start response is deduplicated
    expect(await handleApprovalNotificationResponse(tapResponse, deps)).toBe("ignored");
    expect(navigated).toEqual(["tkt-cold-1"]);

    const denyResponse = {
      actionIdentifier: ACTION_DENY_AND_INTERRUPT_ID,
      notification: {
        request: {
          identifier: "notif-2",
          content: {
            data: {
              ticket_id: "tkt-deny-9",
              host_id: "host-mac-1",
              input_sha256: "b".repeat(64),
              expires_at: 1_700_000_600,
            },
          },
        },
      },
    };

    expect(await handleApprovalNotificationResponse(denyResponse, deps)).toBe("denied");
    expect(signedCalls).toEqual([
      {
        host_id: "host-mac-1",
        ticket_id: "tkt-deny-9",
        input_sha256: "b".repeat(64),
        decision: "deny_and_interrupt",
        expires_at: 1_700_000_600,
      },
    ]);
    expect(submitted).toHaveLength(1);
    expect(submitted[0]?.decision).toBe("deny_and_interrupt");
  });
});
