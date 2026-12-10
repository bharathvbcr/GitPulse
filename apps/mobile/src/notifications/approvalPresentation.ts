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
  getExpoPushTokenAsync?: (options?: { projectId?: string }) => Promise<{ data: string }>;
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

/**
 * Requests notification permissions, fetches the Expo push token, uploads it to the relay
 * via signed `fetchJson` (`PUT /v1/devices/me/push-token`), and listens to
 * `addPushTokenListener` so refreshed tokens are automatically re-uploaded.
 */
export function registerExpoPushToken(params: {
  notifications: ApprovalNotificationsModule;
  fetchJson: RelayPushTokenUploader;
  platform: string;
  projectId?: string;
}): { ready: Promise<string | null>; cleanup: () => void } {
  const { notifications, fetchJson, platform, projectId } = params;
  let active = true;
  let lastUploadedToken: string | null = null;

  const uploadToken = async (rawToken: string | undefined): Promise<string | null> => {
    if (!active) return null;
    const token = rawToken?.trim() ?? "";
    if (!token || token === lastUploadedToken) {
      return token || null;
    }
    try {
      await fetchJson("PUT", PUSH_TOKEN_RELAY_PATH, {
        provider: "expo",
        token,
        platform,
      });
      if (active) {
        lastUploadedToken = token;
      }
      return token;
    } catch {
      return null;
    }
  };

  const fetchAndUploadExpoToken = async (): Promise<string | null> => {
    if (!active || !notifications.getExpoPushTokenAsync) return null;
    try {
      const tokenRes = await notifications.getExpoPushTokenAsync(
        projectId ? { projectId } : undefined,
      );
      return await uploadToken(tokenRes?.data);
    } catch {
      return null;
    }
  };

  const subscription = notifications.addPushTokenListener?.((event) => {
    if (!active) return;
    const candidate = event?.data?.trim() ?? "";
    if (isExpoPushToken(candidate)) {
      void uploadToken(candidate);
    } else {
      // Native APNs/FCM token rotated; re-fetch the corresponding Expo push token.
      void fetchAndUploadExpoToken();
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
    cleanup: () => {
      active = false;
      subscription?.remove();
    },
  };
}
