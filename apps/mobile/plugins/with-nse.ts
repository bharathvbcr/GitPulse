import fs from "node:fs";
import path from "node:path";
import type { ExpoConfig } from "expo/config";

/**
 * Opus M1 Binding Security Invariant:
 * Lock-screen and notification quick-actions MUST expose ONLY Deny and Deny & Stop.
 * NEVER register an Approve action on lock screen or notification categories.
 * Tapping the notification opens the app to the native full-bytes approval sheet.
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

export const APPROVAL_NOTIFICATION_ACTIONS: readonly NotificationActionSpec[] = Object.freeze([
  Object.freeze({
    identifier: ACTION_DENY_ID,
    buttonTitle: "Deny",
    options: Object.freeze({
      opensAppToForeground: false,
      isDestructive: true,
      isAuthenticationRequired: true,
    }),
  }),
  Object.freeze({
    identifier: ACTION_DENY_AND_INTERRUPT_ID,
    buttonTitle: "Deny & Stop",
    options: Object.freeze({
      opensAppToForeground: false,
      isDestructive: true,
      isAuthenticationRequired: true,
    }),
  }),
]);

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
  iosExtensionName: string;
  iosBundleIdentifier: string;
  iosAppGroup: string;
  iosUsesHermes: false;
  iosMemoryBudgetMb: 24;
  androidMessagingServiceClass: string;
  androidActionReceiverClass: string;
  androidBudgetSeconds: 10;
  androidAlwaysPostsVisibleNotification: true;
  notificationCategories: readonly NotificationCategorySpec[];
}

export function describePushExtensionsPlan(
  options: WithNsePluginOptions = {},
): ConfigPluginManifestResult {
  assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
  return {
    iosExtensionName: "WaylodeNotificationService",
    iosBundleIdentifier:
      options.nseBundleIdentifier ?? "com.gitpulse.mobile.NotificationService",
    iosAppGroup: options.appGroup ?? "group.com.gitpulse.mobile",
    iosUsesHermes: false,
    iosMemoryBudgetMb: 24,
    androidMessagingServiceClass: "com.gitpulse.mobile.push.WaylodeMessagingService",
    androidActionReceiverClass: "com.gitpulse.mobile.push.WaylodeNotificationActionReceiver",
    androidBudgetSeconds: 10,
    androidAlwaysPostsVisibleNotification: true,
    notificationCategories: NOTIFICATION_CATEGORIES,
  };
}

/**
 * Expo Config Plugin wiring:
 * 1. iOS Notification Service Extension (Swift -> Rust WaylodeProtocol.xcframework, NEVER Hermes).
 * 2. Android FirebaseMessagingService (Kotlin -> libwaylode_protocol.so, 10s budget, always visible).
 * 3. Lock-screen Deny / Deny & Stop ONLY categories (Opus M1).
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

  // Wire @expo/config-plugins dangerous/manifest mods lazily if installed during `expo prebuild`
  let nextConfig: ExpoConfig = {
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

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const configPlugins = require("expo/config-plugins") as {
      withDangerousMod?: (
        cfg: ExpoConfig,
        params: [string, (c: { modRequest: { projectRoot: string; platformProjectRoot: string } }) => Promise<unknown> | unknown],
      ) => ExpoConfig;
      withXcodeProject?: (
        cfg: ExpoConfig,
        mod: (c: { modResults: XcodeProjectLike }) => unknown,
      ) => ExpoConfig;
      withAndroidManifest?: (
        cfg: ExpoConfig,
        mod: (c: { modResults: { manifest: { application?: Array<Record<string, unknown>> } } }) => unknown,
      ) => ExpoConfig;
    };

    if (configPlugins.withDangerousMod) {
      // Copy Swift NSE sources + entitlements + Info.plist into ios/WaylodeNotificationService/
      nextConfig = configPlugins.withDangerousMod(nextConfig, [
        "ios",
        async (modConfig) => {
          const templateDir = path.resolve(__dirname, "templates/ios");
          const targetDir = path.join(
            modConfig.modRequest.platformProjectRoot,
            plan.iosExtensionName,
          );
          fs.mkdirSync(targetDir, { recursive: true });
          for (const filename of [
            "NotificationService.swift",
            "Info.plist",
            "WaylodeNotificationService.entitlements",
          ]) {
            const src = path.join(templateDir, filename);
            if (fs.existsSync(src)) {
              const content = fs
                .readFileSync(src, "utf8")
                .replaceAll("__APP_GROUP__", plan.iosAppGroup)
                .replaceAll("__NSE_BUNDLE_ID__", plan.iosBundleIdentifier);
              fs.writeFileSync(path.join(targetDir, filename), content, "utf8");
            }
          }
          return modConfig;
        },
      ]);

      // Copy Kotlin FirebaseMessagingService + BroadcastReceiver into android/app/src/main/java/...
      nextConfig = configPlugins.withDangerousMod(nextConfig, [
        "android",
        async (modConfig) => {
          const templateDir = path.resolve(__dirname, "templates/android");
          const pkgPath = (options.androidPackage ?? "com.gitpulse.mobile").replaceAll(".", "/");
          const targetDir = path.join(
            modConfig.modRequest.platformProjectRoot,
            "app/src/main/java",
            pkgPath,
            "push",
          );
          fs.mkdirSync(targetDir, { recursive: true });
          for (const filename of [
            "WaylodeMessagingService.kt",
            "WaylodeNotificationActionReceiver.kt",
            "WaylodeBackgroundDenyWorker.kt",
          ]) {
            const src = path.join(templateDir, filename);
            if (fs.existsSync(src)) {
              fs.copyFileSync(src, path.join(targetDir, filename));
            }
          }
          return modConfig;
        },
      ]);
    }

    if (configPlugins.withXcodeProject) {
      nextConfig = configPlugins.withXcodeProject(nextConfig, (modConfig) => {
        wireNseXcodeTarget(modConfig.modResults, plan);
        return modConfig;
      });
    }

    if (configPlugins.withAndroidManifest) {
      nextConfig = configPlugins.withAndroidManifest(nextConfig, (modConfig) => {
        const app = modConfig.modResults.manifest.application?.[0];
        if (app) {
          const services = (app.service as Array<Record<string, unknown>> | undefined) ?? [];
          const hasService = services.some(
            (s) =>
              (s.$ as Record<string, string> | undefined)?.["android:name"] ===
              ".push.WaylodeMessagingService",
          );
          if (!hasService) {
            services.push({
              $: {
                "android:name": ".push.WaylodeMessagingService",
                "android:exported": "false",
              },
              "intent-filter": [
                {
                  action: [{ $: { "android:name": "com.google.firebase.MESSAGING_EVENT" } }],
                },
              ],
            });
            app.service = services;
          }

          const receivers = (app.receiver as Array<Record<string, unknown>> | undefined) ?? [];
          const hasReceiver = receivers.some(
            (r) =>
              (r.$ as Record<string, string> | undefined)?.["android:name"] ===
              ".push.WaylodeNotificationActionReceiver",
          );
          if (!hasReceiver) {
            receivers.push({
              $: {
                "android:name": ".push.WaylodeNotificationActionReceiver",
                "android:exported": "false",
              },
            });
            app.receiver = receivers;
          }
        }
        return modConfig;
      });
    }
  } catch {
    // @expo/config-plugins is only required during `expo prebuild`; pure config inspection works without it.
  }

  return nextConfig as T;
}

export interface XcodeProjectLike {
  pbxTargetByName?: (name: string) => { uuid: string } | null | undefined;
  addTarget?: (
    name: string,
    type: string,
    subfolder: string,
    bundleId?: string,
  ) => { uuid: string; pbxNativeTarget?: Record<string, unknown> } | null | undefined;
  addPbxGroup?: (
    files: string[],
    name: string,
    path: string,
  ) => { uuid: string };
  getFirstProject?: () => { firstProject: { mainGroup: string } };
  addToPbxGroup?: (groupKey: string, mainGroupKey: string) => void;
  addBuildPhase?: (
    files: string[],
    buildPhaseType: string,
    comment: string,
    targetUuid?: string,
    folderType?: string,
    subfolderPath?: string,
  ) => unknown;
  pbxXCBuildConfigurationSection?: () => Record<string, Record<string, unknown>>;
}

/**
 * Wires the `WaylodeNotificationService` `.appex` target into the Xcode project during
 * `expo prebuild` (idempotent when the target already exists).
 *
 * Security & platform invariants:
 * - Zero Hermes or React Native linkage (24 MB NSE memory budget).
 * - Configures App Group entitlements (`WaylodeNotificationService.entitlements`),
 *   `APPLICATION_EXTENSION_API_ONLY = YES`, and `PRODUCT_BUNDLE_IDENTIFIER`.
 */
export function wireNseXcodeTarget(
  xcodeProject: XcodeProjectLike,
  plan: ConfigPluginManifestResult,
): boolean {
  const existing = xcodeProject.pbxTargetByName?.(plan.iosExtensionName);
  if (existing) {
    return false;
  }

  const target = xcodeProject.addTarget?.(
    plan.iosExtensionName,
    "app_extension",
    plan.iosExtensionName,
    plan.iosBundleIdentifier,
  );
  if (!target?.uuid) {
    return false;
  }

  const files = [
    "NotificationService.swift",
    "Info.plist",
    "WaylodeNotificationService.entitlements",
  ];
  const group = xcodeProject.addPbxGroup?.(files, plan.iosExtensionName, plan.iosExtensionName);
  const mainGroup = xcodeProject.getFirstProject?.()?.firstProject?.mainGroup;
  if (group?.uuid && mainGroup) {
    xcodeProject.addToPbxGroup?.(group.uuid, mainGroup);
  }

  xcodeProject.addBuildPhase?.(
    [`${plan.iosExtensionName}/NotificationService.swift`],
    "PBXSourcesBuildPhase",
    "Sources",
    target.uuid,
  );

  const configs = xcodeProject.pbxXCBuildConfigurationSection?.();
  if (configs) {
    for (const entry of Object.values(configs)) {
      if (!entry || typeof entry !== "object") continue;
      const buildSettings = entry.buildSettings as Record<string, unknown> | undefined;
      if (!buildSettings) continue;
      const productName = String(buildSettings.PRODUCT_NAME ?? "").replaceAll('"', "");
      const bundleId = String(buildSettings.PRODUCT_BUNDLE_IDENTIFIER ?? "").replaceAll('"', "");
      if (productName === plan.iosExtensionName || bundleId === plan.iosBundleIdentifier) {
        buildSettings.PRODUCT_BUNDLE_IDENTIFIER = `"${plan.iosBundleIdentifier}"`;
        buildSettings.INFOPLIST_FILE = `"${plan.iosExtensionName}/Info.plist"`;
        buildSettings.CODE_SIGN_ENTITLEMENTS = `"${plan.iosExtensionName}/WaylodeNotificationService.entitlements"`;
        buildSettings.SWIFT_VERSION = "5.9";
        buildSettings.IPHONEOS_DEPLOYMENT_TARGET = "16.4";
        buildSettings.TARGETED_DEVICE_FAMILY = '"1,2"';
        buildSettings.SKIP_INSTALL = "YES";
        buildSettings.APPLICATION_EXTENSION_API_ONLY = "YES";
      }
    }
  }

  return true;
}

export default withWaylodePushExtensions;
