import { assertNoLockScreenApproveActions, type NotificationCategorySpec } from "../../plugins/with-nse";

export const DEFAULT_NOTIFICATION_ACTION_ID = "expo.modules.notifications.actions.DEFAULT";
export const PUSH_TOKEN_RELAY_PATH = "/v1/devices/me/push-token";
export const GENERIC_WAKE_TITLE = "Waylode Approval Required";
export const GENERIC_WAKE_BODY = "Open Waylode to inspect the full command and decide.";

export interface ApprovalNotificationResponse {
  actionIdentifier: string;
  notification: {
    request: {
      identifier?: string;
      content: {
        data?: Record<string, unknown>;
      };
    };
  };
}

/** The slice of expo-notifications that approval presentation, tap routing, and push registration use. */
export interface ApprovalNotificationsModule {
  DEFAULT_ACTION_IDENTIFIER?: string;
  setNotificationCategoryAsync?: (
    id: string,
    actions: ReadonlyArray<{
      identifier: string;
      buttonTitle: string;
      options: {
        opensAppToForeground: boolean;
        isDestructive: boolean;
        isAuthenticationRequired: boolean;
      };
    }>,
  ) => Promise<unknown>;
  setNotificationHandler?: (
    handler: {
      handleNotification: () => Promise<{
        shouldShowBanner: boolean;
        shouldShowList: boolean;
        shouldPlaySound: boolean;
        shouldSetBadge: boolean;
      }>;
    } | null,
  ) => void;
  getPermissionsAsync?: () => Promise<{ status: string }>;
  requestPermissionsAsync?: () => Promise<{ status: string }>;
  getExpoPushTokenAsync?: (options?: {
    projectId?: string;
    devicePushToken?: { type: string; data: string };
  }) => Promise<{ data: string }>;
  addPushTokenListener?: (
    cb: (token: { data: string; type?: string }) => void,
  ) => { remove: () => void };
  addNotificationResponseReceivedListener?: (
    cb: (response: ApprovalNotificationResponse) => void,
  ) => { remove: () => void };
  getLastNotificationResponseAsync?: () => Promise<ApprovalNotificationResponse | null>;
}

export interface GenericWakePushData {
  readonly ticket_id: string;
  readonly host_device: string;
}

export interface ExpoWakePushMessage {
  readonly to: string;
  readonly title: typeof GENERIC_WAKE_TITLE;
  readonly body: typeof GENERIC_WAKE_BODY;
  readonly sound: "default";
  readonly data: GenericWakePushData;
}

/**
 * Builds a strictly metadata-free Expo Push Service wake notification payload.
 * Carries ONLY `ticket_id` and `host_device` — zero `preview_ct_b64`, tool names,
 * arguments, repository paths, or command previews.
 */
export function buildGenericWakePushMessage(params: {
  expoPushToken: string;
  ticketId: string;
  hostDevice: string;
}): ExpoWakePushMessage {
  const to = params.expoPushToken.trim();
  const ticketId = params.ticketId.trim();
  const hostDevice = params.hostDevice.trim();
  if (!to) throw new Error("Expo push token must be non-empty.");
  if (!ticketId) throw new Error("Wake push ticket_id must be non-empty.");
  if (!hostDevice) throw new Error("Wake push host_device must be non-empty.");
  return {
    to,
    title: GENERIC_WAKE_TITLE,
    body: GENERIC_WAKE_BODY,
    sound: "default",
    data: {
      ticket_id: ticketId,
      host_device: hostDevice,
    },
  };
}

/**
 * Registers notification categories (zero Approve actions, Opus M1) and holds every foreground
 * presentation until that registration has settled.
 *
 * The handler is installed in the same synchronous tick as the registration calls, so no
 * notification can be handled between the two. expo-notifications waits 3 seconds for a
 * handler's answer and then presents the notification with its default behavior.
 * The returned promise resolves to whether every category registered.
 */
export function registerApprovalNotificationPresentation(
  notifications: ApprovalNotificationsModule,
  categories: readonly NotificationCategorySpec[],
): Promise<boolean> {
  assertNoLockScreenApproveActions(categories);

  const registered = Promise.all(
    categories.map((category) =>
      notifications.setNotificationCategoryAsync?.(
        category.identifier,
        category.actions.map((a) => ({
          identifier: a.identifier,
          buttonTitle: a.buttonTitle,
          options: { ...a.options },
        })),
      ),
    ),
  ).then(
    () => true,
    () => false,
  );

  // Same presentation as expo-notifications' own default, after registration settles.
  notifications.setNotificationHandler?.({
    handleNotification: async () => {
      await registered;
      return { shouldShowBanner: true, shouldShowList: true, shouldPlaySound: true, shouldSetBadge: true };
    },
  });

  return registered;
}

/**
 * Extracts `ticket_id` from a generic wake notification's `data` payload
 * (or falls back to `gitpulse://approvals/<ticketId>` if `deep_link` is present).
 */
export function extractWakeTicketId(response: ApprovalNotificationResponse | null | undefined): string | null {
  const data = response?.notification?.request?.content?.data;
  if (!data || typeof data !== "object") return null;

  if (typeof data.ticket_id === "string" && data.ticket_id.trim().length > 0) {
    return data.ticket_id.trim();
  }
  if (typeof data.deep_link === "string") {
    const match = /^gitpulse:\/\/approvals\/([^/?#]+)/i.exec(data.deep_link.trim());
    if (match?.[1]) {
      return decodeURIComponent(match[1]);
    }
  }
  return null;
}

/**
 * Wires default notification tap handling (both live taps and cold-start recovery via
 * `getLastNotificationResponseAsync`) with deduplication so tapping a wake alert routes
 * to `apps/mobile/app/approvals/[ticketId].tsx` exactly once.
 */
export function subscribeApprovalNotificationTaps(params: {
  notifications: ApprovalNotificationsModule;
  onOpenTicket: (ticketId: string) => void;
}): () => void {
  const { notifications, onOpenTicket } = params;
  const defaultActionId = notifications.DEFAULT_ACTION_IDENTIFIER ?? DEFAULT_NOTIFICATION_ACTION_ID;
  const handledKeys = new Set<string>();
  let active = true;

  const handleResponse = (response: ApprovalNotificationResponse | null | undefined): void => {
    if (!active || !response) return;
    if (response.actionIdentifier !== defaultActionId) return;

    const ticketId = extractWakeTicketId(response);
    if (!ticketId) return;

    const dedupKey = response.notification.request.identifier
      ? `${response.notification.request.identifier}:${ticketId}`
      : ticketId;
    if (handledKeys.has(dedupKey)) return;
    handledKeys.add(dedupKey);

    onOpenTicket(ticketId);
  };

  const subscription = notifications.addNotificationResponseReceivedListener?.(handleResponse);

  void notifications
    .getLastNotificationResponseAsync?.()
    .then(handleResponse)
    .catch(() => {
      // Ignore unavailable cold-start response outside native runtime
    });

  return () => {
    active = false;
    subscription?.remove();
  };
}

export type RelayPushTokenUploader = (
  method: "PUT",
  path: string,
  body: {
    provider: "expo";
    token: string;
    platform: string;
  },
) => Promise<unknown>;

function isExpoPushToken(value: string): boolean {
  return /^(ExponentPushToken|ExpoPushToken)\[.+\]$/.test(value.trim());
}

export const DEFAULT_PUSH_TOKEN_MAX_RETRIES = 5;
export const DEFAULT_PUSH_TOKEN_BASE_RETRY_DELAY_MS = 2_000;
const MAX_PUSH_TOKEN_RETRY_DELAY_MS = 60_000;

/**
 * Requests notification permissions, fetches the Expo push token, uploads it to the relay
 * via signed `fetchJson` (`PUT /v1/devices/me/push-token`), retries transient upload failures
 * with bounded exponential backoff, and listens to `addPushTokenListener` so refreshed tokens
 * are automatically re-uploaded without re-triggering native token reads.
 */
export function registerExpoPushToken(params: {
  notifications: ApprovalNotificationsModule;
  fetchJson: RelayPushTokenUploader;
  platform: string;
  projectId?: string;
  maxUploadRetries?: number;
  baseRetryDelayMs?: number;
  scheduleTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}): {
  ready: Promise<string | null>;
  retryPendingUpload: () => Promise<string | null>;
  cleanup: () => void;
} {
  const {
    notifications,
    fetchJson,
    platform,
    projectId,
    maxUploadRetries = DEFAULT_PUSH_TOKEN_MAX_RETRIES,
    baseRetryDelayMs = DEFAULT_PUSH_TOKEN_BASE_RETRY_DELAY_MS,
    scheduleTimer = (fn, ms) => setTimeout(fn, ms),
    clearTimer = (id) => clearTimeout(id),
  } = params;
  let active = true;
  let lastUploadedToken: string | null = null;
  let pendingToken: string | null = null;
  let retryAttempt = 0;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;

  const clearRetryTimer = (): void => {
    if (retryTimer !== null) {
      clearTimer(retryTimer);
      retryTimer = null;
    }
  };

  const scheduleRetry = (): void => {
    if (!active || retryAttempt >= maxUploadRetries) return;
    clearRetryTimer();
    const delayMs = Math.min(
      MAX_PUSH_TOKEN_RETRY_DELAY_MS,
      baseRetryDelayMs * 2 ** retryAttempt,
    );
    retryAttempt += 1;
    retryTimer = scheduleTimer(() => {
      retryTimer = null;
      if (!active || !pendingToken || pendingToken === lastUploadedToken) return;
      void uploadToken(pendingToken, true);
    }, delayMs);
  };

  const uploadToken = async (
    rawToken: string | undefined,
    isRetry = false,
  ): Promise<string | null> => {
    if (!active) return null;
    const token = rawToken?.trim() ?? "";
    if (!token || token === lastUploadedToken) {
      if (token && token === lastUploadedToken) {
        pendingToken = null;
        retryAttempt = 0;
        clearRetryTimer();
      }
      return token || null;
    }
    if (!isRetry && token !== pendingToken) {
      retryAttempt = 0;
      clearRetryTimer();
    }
    try {
      await fetchJson("PUT", PUSH_TOKEN_RELAY_PATH, {
        provider: "expo",
        token,
        platform,
      });
      if (active) {
        lastUploadedToken = token;
        if (pendingToken === token) {
          pendingToken = null;
        }
        retryAttempt = 0;
        clearRetryTimer();
      }
      return token;
    } catch {
      if (active) {
        pendingToken = token;
        scheduleRetry();
      }
      return null;
    }
  };

  const fetchAndUploadExpoToken = async (
    devicePushToken?: { type: string; data: string },
  ): Promise<string | null> => {
    if (!active || !notifications.getExpoPushTokenAsync) return null;
    try {
      const options: {
        projectId?: string;
        devicePushToken?: { type: string; data: string };
      } = {};
      if (projectId) {
        options.projectId = projectId;
      }
      if (devicePushToken?.data) {
        options.devicePushToken = devicePushToken;
      }
      const tokenRes = await notifications.getExpoPushTokenAsync(
        Object.keys(options).length > 0 ? options : undefined,
      );
      return await uploadToken(tokenRes?.data);
    } catch {
      return null;
    }
  };

  const subscription = notifications.addPushTokenListener?.((event) => {
    if (!active) return;
    const candidate = event?.data?.trim() ?? "";
    if (!candidate) return;
    if (isExpoPushToken(candidate)) {
      void uploadToken(candidate);
    } else {
      // Native APNs/FCM token rotated; pass it explicitly as `devicePushToken` so
      // `getExpoPushTokenAsync` does not call `getDevicePushTokenAsync()` again
      // (which Expo warns can re-trigger this listener in an infinite loop).
      void fetchAndUploadExpoToken({
        type: event?.type?.trim() || platform,
        data: candidate,
      });
    }
  });

  const ready = (async (): Promise<string | null> => {
    if (!active) return null;
    try {
      let status = (await notifications.getPermissionsAsync?.())?.status;
      if (status !== "granted") {
        status = (await notifications.requestPermissionsAsync?.())?.status;
      }
      if (status !== "granted" || !active) {
        return null;
      }
      return await fetchAndUploadExpoToken();
    } catch {
      return null;
    }
  })();

  return {
    ready,
    retryPendingUpload: async (): Promise<string | null> => {
      if (!active || !pendingToken || pendingToken === lastUploadedToken) {
        return lastUploadedToken;
      }
      retryAttempt = 0;
      clearRetryTimer();
      return uploadToken(pendingToken, false);
    },
    cleanup: () => {
      active = false;
      pendingToken = null;
      clearRetryTimer();
      subscription?.remove();
    },
  };
}
