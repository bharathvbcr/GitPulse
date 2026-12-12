import { describe, expect, it } from "vitest";
import {
  buildGenericWakePushMessage,
  DEFAULT_NOTIFICATION_ACTION_ID,
  extractWakeTicketId,
  GENERIC_WAKE_BODY,
  GENERIC_WAKE_TITLE,
  PUSH_TOKEN_RELAY_PATH,
  registerApprovalNotificationPresentation,
  registerExpoPushToken,
  subscribeApprovalNotificationTaps,
  type ApprovalNotificationResponse,
  type ApprovalNotificationsModule,
} from "../src/notifications/approvalPresentation";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  NOTIFICATION_CATEGORIES,
} from "../plugins/with-nse";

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

describe("Expo Push token registration and refresh", () => {
  it("requests permissions, fetches Expo push token, uploads via fetchJson, and handles token refreshes", async () => {
    const uploads: Array<{ method: string; path: string; body: unknown }> = [];
    let tokenListener: ((token: { data: string; type?: string }) => void) | null = null;
    let listenerRemoved = false;
    let currentExpoToken = "ExponentPushToken[initial-token-123]";
    let requestedPermissions = false;

    const getTokenCalls: Array<unknown> = [];

    const notifications: ApprovalNotificationsModule = {
      getPermissionsAsync: async () => ({ status: "undetermined" }),
      requestPermissionsAsync: async () => {
        requestedPermissions = true;
        return { status: "granted" };
      },
      getExpoPushTokenAsync: async (opts) => {
        getTokenCalls.push(opts);
        return { data: currentExpoToken };
      },
      addPushTokenListener: (cb) => {
        tokenListener = cb;
        return {
          remove: () => {
            listenerRemoved = true;
          },
        };
      },
    };

    const reg = registerExpoPushToken({
      notifications,
      fetchJson: async (method, path, body) => {
        uploads.push({ method, path, body });
        return { ok: true };
      },
      platform: "ios",
      projectId: "eas-proj-1",
    });

    const initial = await reg.ready;
    expect(requestedPermissions).toBe(true);
    expect(initial).toBe("ExponentPushToken[initial-token-123]");
    expect(uploads).toEqual([
      {
        method: "PUT",
        path: PUSH_TOKEN_RELAY_PATH,
        body: {
          provider: "expo",
          token: "ExponentPushToken[initial-token-123]",
          platform: "ios",
        },
      },
    ]);

    // Duplicate Expo token event does not re-upload
    tokenListener!({ data: "ExponentPushToken[initial-token-123]" });
    await new Promise((r) => setTimeout(r, 10));
    expect(uploads).toHaveLength(1);

    // Native device token rotation passes devicePushToken explicitly so Expo does not
    // re-invoke getDevicePushTokenAsync() inside the listener.
    currentExpoToken = "ExponentPushToken[rotated-token-456]";
    tokenListener!({ data: "deadbeef-apns-token", type: "ios" });
    await new Promise((r) => setTimeout(r, 10));
    expect(getTokenCalls).toEqual([
      { projectId: "eas-proj-1" },
      {
        projectId: "eas-proj-1",
        devicePushToken: { type: "ios", data: "deadbeef-apns-token" },
      },
    ]);
    expect(uploads).toHaveLength(2);
    expect(uploads[1]).toEqual({
      method: "PUT",
      path: PUSH_TOKEN_RELAY_PATH,
      body: {
        provider: "expo",
        token: "ExponentPushToken[rotated-token-456]",
        platform: "ios",
      },
    });

    reg.cleanup();
    expect(listenerRemoved).toBe(true);
  });

  it("retries transient push-token upload failures with bounded backoff, deduplicates after success, and cancels on cleanup", async () => {
    const scheduled: Array<{ id: number; fn: () => void; ms: number; cleared: boolean }> = [];
    let nextTimerId = 1;
    let attempts = 0;
    let shouldFail = true;

    const notifications: ApprovalNotificationsModule = {
      getPermissionsAsync: async () => ({ status: "granted" }),
      getExpoPushTokenAsync: async () => ({ data: "ExponentPushToken[retry-token-1]" }),
    };

    const reg = registerExpoPushToken({
      notifications,
      fetchJson: async () => {
        attempts += 1;
        if (shouldFail) {
          throw new Error("relay temporarily unavailable");
        }
        return { ok: true };
      },
      platform: "ios",
      maxUploadRetries: 3,
      baseRetryDelayMs: 1_000,
      scheduleTimer: (fn, ms) => {
        const entry = { id: nextTimerId++, fn, ms, cleared: false };
        scheduled.push(entry);
        return entry.id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        const entry = scheduled.find((e) => e.id === (id as unknown as number));
        if (entry) entry.cleared = true;
      },
    });

    // Initial attempt fails and schedules backoff retry #1 (1000ms)
    expect(await reg.ready).toBeNull();
    expect(attempts).toBe(1);
    expect(scheduled.map((s) => s.ms)).toEqual([1_000]);

    // Retry #1 also fails and schedules backoff retry #2 (2000ms)
    scheduled[0]!.fn();
    await new Promise((r) => setTimeout(r, 10));
    expect(attempts).toBe(2);
    expect(scheduled.map((s) => s.ms)).toEqual([1_000, 2_000]);

    // Retry #2 succeeds; no further retries scheduled and retryPendingUpload deduplicates
    shouldFail = false;
    scheduled[1]!.fn();
    await new Promise((r) => setTimeout(r, 10));
    expect(attempts).toBe(3);
    expect(scheduled).toHaveLength(2);
    expect(await reg.retryPendingUpload()).toBe("ExponentPushToken[retry-token-1]");
    expect(attempts).toBe(3);

    reg.cleanup();

    // Verify cleanup cancels any pending retry timer
    const scheduled2: Array<{ id: number; fn: () => void; ms: number; cleared: boolean }> = [];
    const reg2 = registerExpoPushToken({
      notifications,
      fetchJson: async () => {
        throw new Error("offline");
      },
      platform: "android",
      maxUploadRetries: 2,
      baseRetryDelayMs: 500,
      scheduleTimer: (fn, ms) => {
        const entry = { id: nextTimerId++, fn, ms, cleared: false };
        scheduled2.push(entry);
        return entry.id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        const entry = scheduled2.find((e) => e.id === (id as unknown as number));
        if (entry) entry.cleared = true;
      },
    });
    await reg2.ready;
    expect(scheduled2).toHaveLength(1);
    expect(scheduled2[0]!.cleared).toBe(false);
    reg2.cleanup();
    expect(scheduled2[0]!.cleared).toBe(true);
  });

  it("does not fetch or upload a token when notification permission is denied", async () => {
    let tokenFetched = false;
    let uploaded = false;
    const notifications: ApprovalNotificationsModule = {
      getPermissionsAsync: async () => ({ status: "denied" }),
      requestPermissionsAsync: async () => ({ status: "denied" }),
      getExpoPushTokenAsync: async () => {
        tokenFetched = true;
        return { data: "ExponentPushToken[should-not-happen]" };
      },
    };

    const reg = registerExpoPushToken({
      notifications,
      fetchJson: async () => {
        uploaded = true;
        return {};
      },
      platform: "android",
    });

    expect(await reg.ready).toBeNull();
    expect(tokenFetched).toBe(false);
    expect(uploaded).toBe(false);
    reg.cleanup();
  });
});

describe("wake notification tap routing and cold-start recovery", () => {
  function makeResponse(
    ticketId: string,
    overrides: Partial<{ actionIdentifier: string; identifier: string; data: Record<string, unknown> }> = {},
  ): ApprovalNotificationResponse {
    return {
      actionIdentifier: overrides.actionIdentifier ?? DEFAULT_NOTIFICATION_ACTION_ID,
      notification: {
        request: {
          identifier: overrides.identifier ?? `req-${ticketId}`,
          content: {
            data: overrides.data ?? { ticket_id: ticketId, host_device: "mac-studio-1" },
          },
        },
      },
    };
  }

  it("routes default taps and recovers cold-start taps without duplicate navigation", async () => {
    const opened: string[] = [];
    let listener: ((response: ApprovalNotificationResponse) => void) | null = null;
    const coldStartResp = makeResponse("tkt-cold-1", { identifier: "notif-1" });

    const notifications: ApprovalNotificationsModule = {
      DEFAULT_ACTION_IDENTIFIER: DEFAULT_NOTIFICATION_ACTION_ID,
      addNotificationResponseReceivedListener: (cb) => {
        listener = cb;
        return { remove: () => {} };
      },
      getLastNotificationResponseAsync: async () => coldStartResp,
    };

    const unsub = subscribeApprovalNotificationTaps({
      notifications,
      onOpenTicket: (id) => opened.push(id),
    });

    await new Promise((r) => setTimeout(r, 10));
    expect(opened).toEqual(["tkt-cold-1"]);

    // Same notification delivered by live listener must not double-navigate
    listener!(coldStartResp);
    expect(opened).toEqual(["tkt-cold-1"]);

    // New background tap navigates cleanly
    listener!(makeResponse("tkt-bg-2", { identifier: "notif-2" }));
    expect(opened).toEqual(["tkt-cold-1", "tkt-bg-2"]);

    // Non-default action is ignored
    listener!(makeResponse("tkt-ignored-3", { actionIdentifier: "OTHER_ACTION", identifier: "notif-3" }));
    expect(opened).toEqual(["tkt-cold-1", "tkt-bg-2"]);

    unsub();
  });

  it("extracts ticket_id from data or deep_link fallback and builds metadata-free wake payloads", () => {
    expect(
      extractWakeTicketId(
        makeResponse("tkt-deep", {
          data: { deep_link: "gitpulse://approvals/tkt-deep-99" },
        }),
      ),
    ).toBe("tkt-deep-99");

    const msg = buildGenericWakePushMessage({
      expoPushToken: "ExponentPushToken[abc123]",
      ticketId: "tkt-42",
      hostDevice: "host-mac-1",
    });
    expect(msg).toEqual({
      to: "ExponentPushToken[abc123]",
      title: GENERIC_WAKE_TITLE,
      body: GENERIC_WAKE_BODY,
      sound: "default",
      data: {
        ticket_id: "tkt-42",
        host_device: "host-mac-1",
      },
    });
    expect(Object.keys(msg.data).sort()).toEqual(["host_device", "ticket_id"]);
    expect("preview_ct_b64" in msg.data).toBe(false);
  });
});
