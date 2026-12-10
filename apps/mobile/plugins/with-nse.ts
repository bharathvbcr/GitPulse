import type { ExpoConfig } from "expo/config";

/**
 * Opus M1 Binding Security Invariant:
 * Zero lock-screen Approve actions exist anywhere in notification categories.
 * In Expo Push Service wake-alert mode, lock-screen quick actions are disabled:
 * tapping a generic wake alert opens the foreground app to the native full-bytes
 * `WaylodeApprovalSheet`, where `allow_once`, `deny`, and `deny_and_interrupt`
 * are signed with hardware P-256 biometrics.
 */
export const APPROVAL_NOTIFICATION_CATEGORY_ID = "WAYLODE_APPROVAL";
export const ACTION_DENY_ID = "WAYLODE_ACTION_DENY";
export const ACTION_DENY_AND_INTERRUPT_ID = "WAYLODE_ACTION_DENY_AND_INTERRUPT";
export const MAX_PREVIEW_CT_BYTES = 2048;

export interface NotificationActionSpec {
  readonly identifier: typeof ACTION_DENY_ID | typeof ACTION_DENY_AND_INTERRUPT_ID;
  readonly buttonTitle: "Deny" | "Deny & Stop";
  readonly options: {
    readonly opensAppToForeground: false;
    readonly isDestructive: true;
    readonly isAuthenticationRequired: true;
  };
}

export interface NotificationCategorySpec {
  readonly identifier: string;
  readonly actions: readonly NotificationActionSpec[];
  readonly allowApproveOnLockScreen: false;
}

/**
 * Lock-screen quick actions are disabled in Expo Push wake-alert mode so no broken
 * background Deny buttons remain. All decisions occur in the foreground native sheet.
 */
export const APPROVAL_NOTIFICATION_ACTIONS: readonly NotificationActionSpec[] = Object.freeze([]);

export const NOTIFICATION_CATEGORIES: readonly NotificationCategorySpec[] = Object.freeze([
  Object.freeze({
    identifier: APPROVAL_NOTIFICATION_CATEGORY_ID,
    actions: APPROVAL_NOTIFICATION_ACTIONS,
    allowApproveOnLockScreen: false,
  }),
]);

/**
 * Runtime guard asserting Opus M1: zero Approve actions exist anywhere in notification categories.
 */
export function assertNoLockScreenApproveActions(
  categories: readonly { identifier: string; actions: readonly { identifier: string; buttonTitle: string }[] }[],
): void {
  for (const category of categories) {
    for (const action of category.actions) {
      const idLower = action.identifier.toLowerCase();
      const titleLower = action.buttonTitle.toLowerCase();
      if (
        idLower.includes("approve") ||
        idLower.includes("allow") ||
        titleLower.includes("approve") ||
        titleLower.includes("allow")
      ) {
        throw new Error(
          `SECURITY VIOLATION (Opus M1): Forbidden lock-screen approve action "${action.identifier}" ("${action.buttonTitle}") in category "${category.identifier}".`,
        );
      }
    }
  }
}

export interface WithNsePluginOptions {
  appGroup?: string;
  nseBundleIdentifier?: string;
  androidPackage?: string;
}

export interface ConfigPluginManifestResult {
  pushMode: "expo_wake_only";
  iosAppGroup: string;
  iosUsesHermes: false;
  androidAlwaysPostsVisibleNotification: true;
  notificationCategories: readonly NotificationCategorySpec[];
}

export function describePushExtensionsPlan(
  options: WithNsePluginOptions = {},
): ConfigPluginManifestResult {
  assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
  return {
    pushMode: "expo_wake_only",
    iosAppGroup: options.appGroup ?? "group.com.gitpulse.mobile",
    iosUsesHermes: false,
    androidAlwaysPostsVisibleNotification: true,
    notificationCategories: NOTIFICATION_CATEGORIES,
  };
}

/**
 * Expo Config Plugin wiring for Waylode push notifications:
 * - Preserves iOS App Group and Keychain Access Group entitlements (Opus M2).
 * - Enforces Opus M1 (zero lock-screen Approve actions; lock-screen quick actions disabled).
 * - Relies on `expo-notifications` for Expo Push Service delivery on iOS and Android
 *   without copying uncompiled iOS NSE targets or custom Android FCM receivers.
 */
export function withWaylodePushExtensions<T extends ExpoConfig>(
  config: T,
  options: WithNsePluginOptions = {},
): T {
  const plan = describePushExtensionsPlan(options);

  // Ensure iOS App Group entitlements are set on main target
  const iosEntitlements = {
    ...(config.ios?.entitlements ?? {}),
    "com.apple.security.application-groups": [plan.iosAppGroup],
    "keychain-access-groups": [`$(AppIdentifierPrefix)${plan.iosAppGroup}`],
  };

  const nextConfig: ExpoConfig = {
    ...config,
    ios: {
      ...config.ios,
      entitlements: iosEntitlements,
    },
    extra: {
      ...(config.extra ?? {}),
      pushExtensions: plan,
    },
  };

  return nextConfig as T;
}

export default withWaylodePushExtensions;
