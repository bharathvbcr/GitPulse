import {
  assertNoRawKeyMaterial,
  type DenyOnlyDecisionKind,
  type DenyOnlySignRequest,
  type RelayAuthHeaders,
  type SignedApprovalDecision,
} from "@waylode/crypto";
import {
  assertSecureRelayUrl,
  toHttpBaseUrl,
  utf8ToBase64,
  type RelayFetchImpl,
} from "../client/noiseRelayTransport";
import type { ApprovalTicket } from "../protocol/types";
import { ACTION_DENY_AND_INTERRUPT_ID, ACTION_DENY_ID } from "../../plugins/with-nse";

export const DEFAULT_NOTIFICATION_ACTION_ID = "expo.modules.notifications.actions.DEFAULT";
export const PUSH_TOKEN_REGISTRATION_PATH = "/v1/devices/me/push-token";

export interface PushPermissionsResult {
  readonly status: string;
}

export interface DevicePushTokenResult {
  readonly type?: string;
  readonly data?: string;
}

export interface NotificationResponseLike {
  readonly actionIdentifier: string;
  readonly notification: {
    readonly request: {
      readonly identifier?: string;
      readonly content: {
        readonly data?: Record<string, unknown>;
      };
    };
  };
}

export interface PushNotificationsRuntime {
  readonly DEFAULT_ACTION_IDENTIFIER?: string;
  getPermissionsAsync?: () => Promise<PushPermissionsResult>;
  requestPermissionsAsync?: () => Promise<PushPermissionsResult>;
  getDevicePushTokenAsync?: () => Promise<DevicePushTokenResult>;
  addPushTokenListener?: (cb: (token: DevicePushTokenResult) => void) => { remove: () => void };
  getLastNotificationResponseAsync?: () => Promise<NotificationResponseLike | null>;
  clearLastNotificationResponseAsync?: () => Promise<void>;
  addNotificationResponseReceivedListener?: (
    cb: (response: NotificationResponseLike) => void,
  ) => { remove: () => void };
}

export interface PushRegistrationCryptoFacade {
  signRelayRequest(
    method: string,
    requestUri: string,
    timestampMs: number,
    bodyBytesB64: string,
  ): Promise<RelayAuthHeaders>;
}

export interface DenySigningCryptoFacade {
  signDenyWithoutApprove(request: DenyOnlySignRequest): Promise<SignedApprovalDecision>;
}

export interface PushTokenRegistrationResult {
  readonly registered: boolean;
  readonly platform?: "apns" | "fcm";
  readonly token?: string;
  readonly reason?: string;
}

function resolvePushPlatform(
  tokenType: string | undefined,
  osPlatform: string | undefined,
): "apns" | "fcm" | null {
  const normalizedType = tokenType?.toLowerCase() ?? "";
  if (normalizedType === "ios" || normalizedType === "apns") return "apns";
  if (normalizedType === "android" || normalizedType === "fcm") return "fcm";
  const normalizedOs = osPlatform?.toLowerCase() ?? "";
  if (normalizedOs === "ios") return "apns";
  if (normalizedOs === "android") return "fcm";
  return null;
}

/**
 * Requests notification permissions, fetches the native APNs/FCM push token,
 * and registers it with the relay via Ed25519-signed `PUT /v1/devices/me/push-token`.
 */
export async function registerDevicePushToken(params: {
  readonly notifications: PushNotificationsRuntime;
  readonly relayWsBaseUrl: string;
  readonly deviceId: string;
  readonly crypto: PushRegistrationCryptoFacade;
  readonly fetchImpl?: RelayFetchImpl;
  readonly osPlatform?: string;
  readonly tokenOverride?: DevicePushTokenResult;
  readonly now?: () => number;
}): Promise<PushTokenRegistrationResult> {
  const { notifications, relayWsBaseUrl, deviceId, crypto, osPlatform } = params;
  if (!deviceId || deviceId === "mobile-pending") {
    return { registered: false, reason: "device_id_uninitialized" };
  }

  let permissionStatus = (await notifications.getPermissionsAsync?.())?.status;
  if (permissionStatus !== "granted") {
    permissionStatus = (await notifications.requestPermissionsAsync?.())?.status;
  }
  if (permissionStatus !== "granted") {
    return { registered: false, reason: "permission_denied" };
  }

  const tokenResult = params.tokenOverride ?? (await notifications.getDevicePushTokenAsync?.());
  const token = typeof tokenResult?.data === "string" ? tokenResult.data.trim() : "";
  if (!token) {
    return { registered: false, reason: "missing_device_token" };
  }

  const platform = resolvePushPlatform(tokenResult?.type, osPlatform);
  if (!platform) {
    return { registered: false, reason: "unsupported_platform" };
  }

  const httpBase = toHttpBaseUrl(relayWsBaseUrl);
  const targetUrl = `${httpBase}${PUSH_TOKEN_REGISTRATION_PATH}`;
  assertSecureRelayUrl(targetUrl);

  const bodyStr = JSON.stringify({
    device_id: deviceId,
    platform,
    token,
  });
  const bodyB64 = utf8ToBase64(bodyStr);
  const timestampMs = (params.now ?? (() => Date.now()))();
  const authHeaders = await crypto.signRelayRequest(
    "PUT",
    PUSH_TOKEN_REGISTRATION_PATH,
    timestampMs,
    bodyB64,
  );
  assertNoRawKeyMaterial(authHeaders, "signRelayRequest");

  const fetchFn =
    params.fetchImpl ??
    ((globalThis as unknown as { fetch?: RelayFetchImpl }).fetch as RelayFetchImpl | undefined);
  if (!fetchFn) {
    return { registered: false, reason: "fetch_unavailable" };
  }

  const resp = await fetchFn(targetUrl, {
    method: "PUT",
    headers: {
      "Content-Type": "application/json",
      ...authHeaders,
    },
    body: bodyStr,
  });

  if (!resp.ok) {
    return { registered: false, platform, token, reason: `relay_http_${resp.status}` };
  }
  return { registered: true, platform, token };
}

export interface ApprovalNotificationActionTarget {
  requestInboxSnapshot(): void;
  submitApprovalDecision(signed: SignedApprovalDecision): void;
  getOpenTickets(): readonly ApprovalTicket[];
}

export interface ParsedAndroidDenyAction {
  readonly decision: DenyOnlyDecisionKind;
  readonly ticketId: string;
  readonly hostId: string;
  readonly inputSha256: string;
  readonly expiresAt: number | null;
}

/**
 * Parses a foreground-assisted Android Deny deep-link URL emitted by
 * `WaylodeNotificationActionReceiver`. Strictly enforces Opus M1: ONLY
 * `deny` and `deny_and_interrupt` are accepted; any other value returns null.
 */
export function parseAndroidDenyDeepLinkUrl(rawUrl: string): ParsedAndroidDenyAction | null {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }
  if (parsed.protocol.toLowerCase() !== "gitpulse:") {
    return null;
  }
  const action = parsed.searchParams.get("waylode_action");
  if (action !== "deny" && action !== "deny_and_interrupt") {
    return null;
  }
  const ticketId = parsed.searchParams.get("ticket_id")?.trim() ?? "";
  if (!ticketId) {
    return null;
  }
  const hostId = parsed.searchParams.get("host_id")?.trim() ?? "";
  const inputSha256 = parsed.searchParams.get("input_sha256")?.trim() ?? "";
  const rawExpires = parsed.searchParams.get("expires_at");
  const parsedExpires = rawExpires ? Number(rawExpires) : NaN;
  const expiresAt = Number.isFinite(parsedExpires) && parsedExpires > 0 ? parsedExpires : null;

  return {
    decision: action,
    ticketId,
    hostId,
    inputSha256,
    expiresAt,
  };
}

/**
 * Executes a foreground-assisted Deny or Deny & Stop decision using the hardware
 * P-256 key (`signDenyWithoutApprove`). Falls back to open-ticket lookup when
 * metadata-free wakes omit `input_sha256` or `host_id` from the push payload.
 */
export async function executeForegroundDenyAction(params: {
  readonly decision: DenyOnlyDecisionKind;
  readonly ticketId: string;
  readonly hostId?: string;
  readonly inputSha256?: string;
  readonly expiresAt?: number | null;
  readonly target: ApprovalNotificationActionTarget;
  readonly crypto: DenySigningCryptoFacade;
  readonly navigate: (path: string) => void;
  /**
   * When true (used for external `gitpulse://` deep links), the ticket MUST match
   * an already-synced open ticket in `target.getOpenTickets()` and only the
   * authoritative synced ticket fields (`host_id`, `input_sha256`, `expires_at`)
   * are signed. Untrusted URL parameters are never trusted for signing.
   */
  readonly requireOpenTicketMatch?: boolean;
  readonly now?: () => number;
}): Promise<boolean> {
  const { decision, ticketId, target, crypto, navigate, requireOpenTicketMatch } = params;
  if (decision !== "deny" && decision !== "deny_and_interrupt") {
    return false;
  }
  const matchingTicket = ticketId
    ? target.getOpenTickets().find((t) => t.ticket_id === ticketId)
    : undefined;

  if (requireOpenTicketMatch && !matchingTicket) {
    // Untrusted deep link or cold launch before snapshot sync: never sign
    // attacker-supplied metadata. Sync inbox and show the approval sheet.
    target.requestInboxSnapshot();
    navigate(ticketId ? `/approvals/${encodeURIComponent(ticketId)}` : "/");
    return false;
  }

  const hostId = (
    requireOpenTicketMatch
      ? matchingTicket?.host_id ?? ""
      : params.hostId?.trim() || matchingTicket?.host_id || ""
  ).trim();
  const inputSha256 = (
    requireOpenTicketMatch
      ? matchingTicket?.input_sha256 ?? ""
      : params.inputSha256?.trim() || matchingTicket?.input_sha256 || ""
  ).trim();
  const nowSec = Math.floor((params.now ?? (() => Date.now()))() / 1000);
  const expiresAt = requireOpenTicketMatch
    ? matchingTicket?.expires_at ?? nowSec + 300
    : typeof params.expiresAt === "number" && params.expiresAt > 0
      ? params.expiresAt
      : matchingTicket?.expires_at ?? nowSec + 300;

  if (!ticketId || !hostId || !inputSha256) {
    // Metadata-free wake: sync inbox snapshot and route the user to the approval sheet.
    target.requestInboxSnapshot();
    navigate(ticketId ? `/approvals/${encodeURIComponent(ticketId)}` : "/");
    return false;
  }

  const signed = await crypto.signDenyWithoutApprove({
    host_id: hostId,
    ticket_id: ticketId,
    input_sha256: inputSha256,
    decision,
    expires_at: expiresAt,
  });
  target.submitApprovalDecision(signed);
  return true;
}

/**
 * Handles both default notification taps (warm & cold launch) and Deny / Deny & Stop
 * quick-actions from `expo-notifications`.
 */
export async function handleApprovalNotificationResponse(params: {
  readonly response: NotificationResponseLike;
  readonly defaultActionId?: string;
  readonly target: ApprovalNotificationActionTarget;
  readonly crypto: DenySigningCryptoFacade;
  readonly navigate: (path: string) => void;
  readonly now?: () => number;
}): Promise<"navigated" | "denied" | "ignored"> {
  const { response, target, crypto, navigate } = params;
  const actionId = response.actionIdentifier;
  const defaultId = params.defaultActionId ?? DEFAULT_NOTIFICATION_ACTION_ID;
  const data = response.notification.request.content.data ?? {};
  const ticketId = typeof data.ticket_id === "string" ? data.ticket_id.trim() : "";

  if (actionId === defaultId) {
    target.requestInboxSnapshot();
    navigate(ticketId ? `/approvals/${encodeURIComponent(ticketId)}` : "/");
    return "navigated";
  }

  if (actionId !== ACTION_DENY_ID && actionId !== ACTION_DENY_AND_INTERRUPT_ID) {
    return "ignored";
  }

  const hostId =
    typeof data.host_id === "string"
      ? data.host_id
      : typeof data.host_device === "string"
        ? data.host_device
        : "";
  const inputSha256 = typeof data.input_sha256 === "string" ? data.input_sha256 : "";
  const expiresAt =
    typeof data.expires_at === "number"
      ? data.expires_at
      : typeof data.expires_at === "string" && Number.isFinite(Number(data.expires_at))
        ? Number(data.expires_at)
        : null;
  const decision: DenyOnlyDecisionKind =
    actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";

  const submitted = await executeForegroundDenyAction({
    decision,
    ticketId,
    hostId,
    inputSha256,
    expiresAt,
    target,
    crypto,
    navigate,
    now: params.now,
  });
  return submitted ? "denied" : "navigated";
}
