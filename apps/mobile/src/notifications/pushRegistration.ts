import type { ControlPlaneTransport } from "../client/ControlPlaneClient";

export const PUSH_TOKEN_UPLOAD_PATH = "/v1/devices/me/push-token";

export type NativePushPlatform = "apns" | "fcm";

export interface DevicePushTokenLike {
  readonly type?: string;
  readonly data: string;
}

export interface PushPermissionResponseLike {
  readonly status?: string;
  readonly granted?: boolean;
}

/** Minimal slice of `expo-notifications` required for native APNs/FCM push registration. */
export interface PushNotificationsModule {
  getPermissionsAsync?: () => Promise<PushPermissionResponseLike>;
  requestPermissionsAsync?: () => Promise<PushPermissionResponseLike>;
  getDevicePushTokenAsync?: () => Promise<DevicePushTokenLike>;
  addPushTokenListener?: (
    listener: (token: DevicePushTokenLike) => void,
  ) => { remove: () => void };
}

export interface PushTokenUploadPayload {
  readonly device_id: string;
  readonly platform: NativePushPlatform;
  readonly push_token: string;
}

export interface PushRegistrationResult {
  readonly permissionGranted: boolean;
  readonly platform?: NativePushPlatform;
  readonly token?: string;
}

export interface PushRegistrationController {
  readonly ready: Promise<PushRegistrationResult>;
  readonly stop: () => void;
}

export interface PushRegistrationOptions {
  readonly notifications: PushNotificationsModule;
  readonly fetchJson: NonNullable<ControlPlaneTransport["fetchJson"]>;
  readonly deviceId: string;
  readonly defaultPlatform?: NativePushPlatform;
  readonly onTokenRegistered?: (info: { platform: NativePushPlatform; token: string }) => void;
  readonly onError?: (err: unknown) => void;
}

/**
 * Normalizes Expo's `DevicePushToken.type` (`"ios"` / `"apns"` vs `"android"` / `"fcm"`)
 * into the relay's canonical push transport identifier.
 */
export function normalizePushPlatform(
  rawType: string | undefined,
  fallback: NativePushPlatform = "apns",
): NativePushPlatform {
  const lower = (rawType ?? "").trim().toLowerCase();
  if (lower === "android" || lower === "fcm") {
    return "fcm";
  }
  if (lower === "ios" || lower === "apns") {
    return "apns";
  }
  return fallback;
}

function isPermissionGranted(resp: PushPermissionResponseLike | undefined): boolean {
  if (!resp) return false;
  return resp.granted === true || resp.status === "granted";
}

/**
 * Registers the device for native APNs / FCM push notifications after device keys are
 * initialized and a desktop host is paired.
 *
 * Lifecycle:
 * 1. Requests OS notification permissions via `requestPermissionsAsync`.
 * 2. Subscribes to `addPushTokenListener` so OS token rotations are uploaded immediately.
 * 3. Fetches the current native device push token via `getDevicePushTokenAsync` and uploads
 *    it to the relay with an Ed25519-signed `PUT /v1/devices/me/push-token` request via
 *    `noiseRelayTransport.fetchJson`.
 */
export function startPushRegistration(
  options: PushRegistrationOptions,
): PushRegistrationController {
  let stopped = false;
  let lastUploadedKey: string | null = null;
  let subscription: { remove: () => void } | undefined;

  const uploadToken = async (
    raw: DevicePushTokenLike | undefined,
  ): Promise<{ platform: NativePushPlatform; token: string } | null> => {
    if (stopped || !raw || typeof raw.data !== "string") {
      return null;
    }
    const token = raw.data.trim();
    if (!token) {
      return null;
    }
    const platform = normalizePushPlatform(raw.type, options.defaultPlatform);
    const dedupKey = `${platform}:${token}`;
    if (lastUploadedKey === dedupKey) {
      return { platform, token };
    }

    const payload: PushTokenUploadPayload = {
      device_id: options.deviceId,
      platform,
      push_token: token,
    };

    try {
      await options.fetchJson("PUT", PUSH_TOKEN_UPLOAD_PATH, payload);
      if (!stopped) {
        lastUploadedKey = dedupKey;
        options.onTokenRegistered?.({ platform, token });
      }
      return { platform, token };
    } catch (err) {
      if (!stopped) {
        options.onError?.(err);
      }
      return null;
    }
  };

  const ready: Promise<PushRegistrationResult> = (async () => {
    try {
      const permission = await options.notifications.requestPermissionsAsync?.();
      if (stopped) {
        return { permissionGranted: false };
      }
      if (!isPermissionGranted(permission)) {
        return { permissionGranted: false };
      }

      subscription = options.notifications.addPushTokenListener?.((rotatedToken) => {
        if (!stopped) {
          void uploadToken(rotatedToken);
        }
      });

      const currentToken = await options.notifications.getDevicePushTokenAsync?.();
      if (stopped) {
        return { permissionGranted: true };
      }

      const uploaded = await uploadToken(currentToken);
      return {
        permissionGranted: true,
        platform: uploaded?.platform,
        token: uploaded?.token,
      };
    } catch (err) {
      if (!stopped) {
        options.onError?.(err);
      }
      return { permissionGranted: false };
    }
  })();

  return {
    ready,
    stop: () => {
      stopped = true;
      subscription?.remove();
      subscription = undefined;
    },
  };
}
