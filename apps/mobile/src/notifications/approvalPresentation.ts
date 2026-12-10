import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  assertNoLockScreenApproveActions,
  type NotificationCategorySpec,
} from "../../plugins/with-nse";
import type { DenyOnlySignRequest, SignedApprovalDecision } from "@waylode/crypto";

export const DEFAULT_NOTIFICATION_ACTION_ID = "expo.modules.notifications.actions.DEFAULT";
export const PUSH_TOKEN_UPLOAD_PATH = "/v1/devices/me/push-token";

export interface NotificationResponseLike {
  actionIdentifier: string;
  notification: {
    request: {
      identifier?: string;
      content: { data?: Record<string, unknown> };
    };
  };
}

export interface DevicePushTokenLike {
  type: string;
  data: string;
}

/** The slice of expo-notifications that approval presentation and push registration use. */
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
  getDevicePushTokenAsync?: () => Promise<DevicePushTokenLike>;
  addPushTokenListener?: (
    listener: (token: DevicePushTokenLike) => void,
  ) => { remove: () => void };
  getLastNotificationResponseAsync?: () => Promise<NotificationResponseLike | null>;
  addNotificationResponseReceivedListener?: (
    listener: (response: NotificationResponseLike) => void,
  ) => { remove: () => void };
}

export interface PushTokenRegistrationResult {
  readonly registered: boolean;
  readonly platform?: string;
  readonly token?: string;
  readonly reason?: string;
  readonly removeListener: () => void;
}

/**
 * Registers the Deny-only notification categories and holds every foreground
 * presentation until that registration has settled, so an approval that arrives
 * while the app starts is never drawn before its Deny actions exist.
 *
 * The handler is installed in the same synchronous tick as the registration calls, so no
 * notification can be handled between the two. expo-notifications
 * waits 3 seconds for a handler's answer and then presents the notification with its
 * default behavior, so a registration that hangs delays an alert by at most that long.
 * A registration that fails still lets the alert show (without the buttons): a dropped
 * approval prompt is worse, and tapping the alert opens the app's own approval sheet.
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
 * Requests notification permission if needed, fetches the native APNs/FCM device push token
 * (`getDevicePushTokenAsync`), uploads it to the relay via a signed `PUT /v1/devices/me/push-token`,
 * and subscribes to `addPushTokenListener` so future rotations re-upload automatically.
 */
export async function registerPushTokenWithRelay(
  notifications: ApprovalNotificationsModule,
  uploadSignedToken: (payload: { platform: string; token: string }) => Promise<unknown>,
): Promise<PushTokenRegistrationResult> {
  let removeListener = () => {};

  const existingPerm = await notifications.getPermissionsAsync?.();
  let status = existingPerm?.status;
  if (status !== "granted") {
    const requested = await notifications.requestPermissionsAsync?.();
    status = requested?.status ?? status;
  }
  if (status !== "granted") {
    return {
      registered: false,
      reason: "permission_denied",
      removeListener,
    };
  }

  const pushSub = notifications.addPushTokenListener?.((rotated) => {
    if (rotated && typeof rotated.data === "string" && rotated.data.length > 0) {
      void uploadSignedToken({
        platform: rotated.type || "unknown",
        token: rotated.data,
      }).catch(() => {});
    }
  });
  if (pushSub) {
    removeListener = () => pushSub.remove();
  }

  const deviceToken = await notifications.getDevicePushTokenAsync?.();
  if (!deviceToken || typeof deviceToken.data !== "string" || deviceToken.data.length === 0) {
    return {
      registered: false,
      reason: "token_unavailable",
      removeListener,
    };
  }

  await uploadSignedToken({
    platform: deviceToken.type || "unknown",
    token: deviceToken.data,
  });

  return {
    registered: true,
    platform: deviceToken.type || "unknown",
    token: deviceToken.data,
    removeListener,
  };
}

export function extractTicketIdFromNotificationData(data: Record<string, unknown>): string {
  if (typeof data.ticket_id === "string" && data.ticket_id.trim().length > 0) {
    return data.ticket_id.trim();
  }
  if (typeof data.deep_link === "string") {
    const match = /\/approvals\/([^/?#]+)/i.exec(data.deep_link);
    if (match?.[1]) {
      try {
        return decodeURIComponent(match[1]);
      } catch {
        return match[1];
      }
    }
  }
  return "";
}

function parseExpiresAt(raw: unknown, nowSec: number): number {
  if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) {
    return Math.floor(raw);
  }
  if (typeof raw === "string") {
    const parsed = Number(raw);
    if (Number.isFinite(parsed) && parsed > 0) {
      return Math.floor(parsed);
    }
  }
  return nowSec + 300;
}

export interface HandleNotificationResponseDeps {
  readonly defaultActionIdentifier?: string;
  readonly navigateToApproval: (ticketId: string) => void;
  readonly signDenyWithoutApprove: (req: DenyOnlySignRequest) => Promise<SignedApprovalDecision>;
  readonly submitApprovalDecision: (signed: SignedApprovalDecision) => void;
  readonly handledIds?: Set<string>;
  readonly nowSec?: () => number;
}

/**
 * Handles both default notification taps (routing to `/approvals/[ticketId]`, including cold-start
 * via `getLastNotificationResponseAsync`) and Deny / Deny & Stop quick actions.
 */
export async function handleApprovalNotificationResponse(
  response: NotificationResponseLike | null | undefined,
  deps: HandleNotificationResponseDeps,
): Promise<"navigated" | "denied" | "ignored"> {
  if (!response) return "ignored";
  const reqId = response.notification.request.identifier;
  const dedupKey = reqId ? `${reqId}:${response.actionIdentifier}` : null;
  if (dedupKey && deps.handledIds) {
    if (deps.handledIds.has(dedupKey)) {
      return "ignored";
    }
    deps.handledIds.add(dedupKey);
  }

  const actionId = response.actionIdentifier;
  const defaultActionId = deps.defaultActionIdentifier ?? DEFAULT_NOTIFICATION_ACTION_ID;
  const data = response.notification.request.content.data ?? {};
  const ticketId = extractTicketIdFromNotificationData(data);

  if (!actionId || actionId === defaultActionId) {
    if (!ticketId) return "ignored";
    deps.navigateToApproval(ticketId);
    return "navigated";
  }

  if (actionId !== ACTION_DENY_ID && actionId !== ACTION_DENY_AND_INTERRUPT_ID) {
    return "ignored";
  }

  const hostId =
    typeof data.host_id === "string" && data.host_id.length > 0
      ? data.host_id
      : typeof data.host_device === "string"
        ? data.host_device
        : "";
  const inputSha256 = typeof data.input_sha256 === "string" ? data.input_sha256 : "";
  const nowSec = deps.nowSec ? deps.nowSec() : Math.floor(Date.now() / 1000);
  const expiresAt = parseExpiresAt(data.expires_at, nowSec);
  if (!ticketId || !hostId || !inputSha256) {
    return "ignored";
  }

  const decision = actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";
  const signed = await deps.signDenyWithoutApprove({
    host_id: hostId,
    ticket_id: ticketId,
    input_sha256: inputSha256,
    decision,
    expires_at: expiresAt,
  });
  deps.submitApprovalDecision(signed);
  return "denied";
}
