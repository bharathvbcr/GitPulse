import { WaylodeCrypto, assertNoRawKeyMaterial } from "@waylode/crypto";
import {
  assertSecureRelayUrl,
  toHttpBaseUrl,
  utf8ToBase64,
  type RelayFetchImpl,
} from "../client/noiseRelayTransport";

export type PushTokenPlatform = "apns" | "fcm";

export interface PushNotificationsPermissionsModule {
  getPermissionsAsync?: () => Promise<{ status: string }>;
  requestPermissionsAsync?: () => Promise<{ status: string }>;
  getDevicePushTokenAsync?: () => Promise<{ type: string; data: unknown }>;
  addPushTokenListener?: (
    listener: (token: { type: string; data: unknown }) => void,
  ) => { remove: () => void };
}

export interface RegisterPushTokenOptions {
  readonly notifications: PushNotificationsPermissionsModule;
  readonly relayWsBaseUrl: string;
  readonly crypto?: Pick<typeof WaylodeCrypto, "signRelayRequest">;
  readonly fetchImpl?: RelayFetchImpl;
  readonly now?: () => number;
  readonly path?: string;
  readonly shouldCommit?: () => boolean;
}

export interface RegisterPushTokenResult {
  readonly registered: boolean;
  readonly platform?: PushTokenPlatform;
  readonly token?: string;
  readonly reason?:
    | "permission_denied"
    | "native_token_unavailable"
    | "empty_token"
    | "relay_error";
}

export function normalizePushPlatform(rawType: string): PushTokenPlatform {
  const lower = rawType.trim().toLowerCase();
  if (lower === "ios" || lower === "apns") {
    return "apns";
  }
  return "fcm";
}

/**
 * Registers a native APNs or FCM device push token with the relay using Ed25519
 * request headers signed by `WaylodeCrypto.signRelayRequest`.
 */
export async function submitDevicePushTokenToRelay(params: {
  readonly relayWsBaseUrl: string;
  readonly platform: PushTokenPlatform;
  readonly token: string;
  readonly crypto?: Pick<typeof WaylodeCrypto, "signRelayRequest">;
  readonly fetchImpl?: RelayFetchImpl;
  readonly now?: () => number;
  readonly path?: string;
  readonly shouldCommit?: () => boolean;
}): Promise<boolean> {
  const trimmedToken = params.token.trim();
  if (!trimmedToken) {
    return false;
  }
  if (params.shouldCommit && !params.shouldCommit()) {
    return false;
  }

  const httpBase = toHttpBaseUrl(params.relayWsBaseUrl);
  const requestPath = params.path ?? "/v1/devices/me/push-token";
  const normalizedPath = requestPath.startsWith("/") ? requestPath : `/${requestPath}`;
  const targetUrl = `${httpBase}${normalizedPath}`;
  assertSecureRelayUrl(targetUrl);

  const bodyStr = JSON.stringify({
    platform: params.platform,
    token: trimmedToken,
  });
  const bodyB64 = utf8ToBase64(bodyStr);

  const crypto = params.crypto ?? WaylodeCrypto;
  const now = params.now ?? (() => Date.now());
  const signedHeaders = await crypto.signRelayRequest("PUT", normalizedPath, now(), bodyB64);
  assertNoRawKeyMaterial(signedHeaders, "signRelayRequest");

  // Re-check generation guard after async Ed25519 signing so a stale lookup never sends.
  if (params.shouldCommit && !params.shouldCommit()) {
    return false;
  }

  const fetchFn =
    params.fetchImpl ??
    ((globalThis as unknown as { fetch?: RelayFetchImpl }).fetch as RelayFetchImpl | undefined);
  if (!fetchFn) {
    throw new Error("Fetch API unavailable in current runtime.");
  }

  const resp = await fetchFn(targetUrl, {
    method: "PUT",
    headers: {
      "Content-Type": "application/json",
      ...signedHeaders,
    },
    body: bodyStr,
  });

  return resp.ok;
}

/**
 * Requests notification permissions, retrieves the native APNs or FCM device token,
 * and registers it with the relay using Ed25519 headers from `WaylodeCrypto.signRelayRequest`.
 */
export async function registerDevicePushToken(
  options: RegisterPushTokenOptions,
): Promise<RegisterPushTokenResult> {
  const { notifications } = options;

  let status = (await notifications.getPermissionsAsync?.())?.status;
  if (status !== "granted") {
    status = (await notifications.requestPermissionsAsync?.())?.status;
  }
  if (status !== "granted") {
    return { registered: false, reason: "permission_denied" };
  }

  if (typeof notifications.getDevicePushTokenAsync !== "function") {
    return { registered: false, reason: "native_token_unavailable" };
  }

  const devicePushToken = await notifications.getDevicePushTokenAsync();
  const token = typeof devicePushToken?.data === "string" ? devicePushToken.data.trim() : "";
  if (!token) {
    return { registered: false, reason: "empty_token" };
  }

  if (options.shouldCommit && !options.shouldCommit()) {
    return { registered: false, platform: normalizePushPlatform(String(devicePushToken.type ?? "")), token, reason: "relay_error" };
  }

  const platform = normalizePushPlatform(String(devicePushToken.type ?? ""));
  const ok = await submitDevicePushTokenToRelay({
    relayWsBaseUrl: options.relayWsBaseUrl,
    platform,
    token,
    crypto: options.crypto,
    fetchImpl: options.fetchImpl,
    now: options.now,
    path: options.path,
    shouldCommit: options.shouldCommit,
  });

  if (!ok) {
    return { registered: false, platform, token, reason: "relay_error" };
  }
  return { registered: true, platform, token };
}
