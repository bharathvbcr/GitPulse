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
    readonly opensAppToForeground: true;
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
      opensAppToForeground: true,
      isDestructive: true,
      isAuthenticationRequired: true,
    }),
  }),
  Object.freeze({
    identifier: ACTION_DENY_AND_INTERRUPT_ID,
    buttonTitle: "Deny & Stop",
    options: Object.freeze({
      opensAppToForeground: true,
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

interface XcodeProjectLike {
  pbxTargetByName?: (name: string) => unknown;
  findTargetKey?: (name: string) => string | undefined;
  addTarget: (
    name: string,
    type: string,
    subfolder?: string,
    bundleId?: string,
  ) => { uuid: string };
  addPbxGroup: (
    filePathsArray: string[],
    name: string,
    path?: string,
  ) => { uuid: string } | undefined;
  getFirstProject?: () => { firstProject?: { mainGroup?: string } } | undefined;
  addToPbxGroup?: (fileRef: string, groupKey: string) => void;
  addBuildPhase?: (
    filePathsArray: string[],
    buildPhaseType: string,
    comment: string,
    target?: string,
    optionsOrFolderType?: string,
  ) => unknown;
  addFramework?: (
    path: string,
    opt?: { target?: string; customFramework?: boolean; embed?: boolean; link?: boolean },
  ) => unknown;
  getFirstTarget?: () => { uuid: string } | undefined;
  addTargetDependency?: (target: string, dependencyTargets: string[]) => unknown;
  pbxNativeTargetSection?: () => Record<string, unknown>;
  pbxXCBuildConfigurationSection?: () => Record<string, unknown>;
  hash?: { project?: { objects?: { XCConfigurationList?: Record<string, unknown> } } };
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
  const androidPackage = options.androidPackage ?? "com.gitpulse.mobile";
  return {
    iosExtensionName: "WaylodeNotificationService",
    iosBundleIdentifier:
      options.nseBundleIdentifier ?? "com.gitpulse.mobile.NotificationService",
    iosAppGroup: options.appGroup ?? "group.com.gitpulse.mobile",
    iosUsesHermes: false,
    iosMemoryBudgetMb: 24,
    androidMessagingServiceClass: `${androidPackage}.push.WaylodeMessagingService`,
    androidActionReceiverClass: `${androidPackage}.push.WaylodeNotificationActionReceiver`,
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

    const androidPackage = options.androidPackage ?? "com.gitpulse.mobile";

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
      // Rewriting the package declaration to match `options.androidPackage`.
      nextConfig = configPlugins.withDangerousMod(nextConfig, [
        "android",
        async (modConfig) => {
          const templateDir = path.resolve(__dirname, "templates/android");
          const pkgPath = androidPackage.replaceAll(".", "/");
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
          ]) {
            const src = path.join(templateDir, filename);
            if (fs.existsSync(src)) {
              const content = fs
                .readFileSync(src, "utf8")
                .replace(
                  /^package\s+com\.gitpulse\.mobile\.push\b/m,
                  `package ${androidPackage}.push`,
                );
              fs.writeFileSync(path.join(targetDir, filename), content, "utf8");
            }
          }
          return modConfig;
        },
      ]);
    }

    if (configPlugins.withXcodeProject) {
      nextConfig = configPlugins.withXcodeProject(nextConfig, (modConfig) => {
        const xcodeProject = modConfig.modResults;
        const extName = plan.iosExtensionName;
        const entitlementsRelPath = `${extName}/WaylodeNotificationService.entitlements`;
        const infoPlistRelPath = `${extName}/Info.plist`;
        const xcframeworkRelPath =
          "../modules/waylode-crypto/ios/Frameworks/WaylodeProtocol.xcframework";

        const nativeTargets = xcodeProject.pbxNativeTargetSection?.() ?? {};
        let targetUuid: string | undefined;
        for (const [key, entry] of Object.entries(nativeTargets)) {
          if (key.endsWith("_comment") || !entry || typeof entry !== "object") continue;
          const rawName = (entry as { name?: string }).name;
          if (typeof rawName === "string" && rawName.replace(/^"|"$/g, "") === extName) {
            targetUuid = key;
            break;
          }
        }

        if (!targetUuid) {
          const created = xcodeProject.addTarget(
            extName,
            "app_extension",
            extName,
            plan.iosBundleIdentifier,
          );
          targetUuid = created.uuid;

          const pbxGroup = xcodeProject.addPbxGroup(
            [
              "NotificationService.swift",
              "Info.plist",
              "WaylodeNotificationService.entitlements",
            ],
            extName,
            extName,
          );
          const mainGroupKey = xcodeProject.getFirstProject?.()?.firstProject?.mainGroup;
          if (mainGroupKey && pbxGroup?.uuid) {
            xcodeProject.addToPbxGroup?.(pbxGroup.uuid, mainGroupKey);
          }

          xcodeProject.addBuildPhase?.(
            ["NotificationService.swift"],
            "PBXSourcesBuildPhase",
            "Sources",
            targetUuid,
          );
          xcodeProject.addBuildPhase?.([], "PBXResourcesBuildPhase", "Resources", targetUuid);
          xcodeProject.addBuildPhase?.([], "PBXFrameworksBuildPhase", "Frameworks", targetUuid);

          // Link pure Rust WaylodeProtocol.xcframework into the NSE target (NEVER React Native / Hermes).
          xcodeProject.addFramework?.(xcframeworkRelPath, {
            target: targetUuid,
            customFramework: true,
            embed: false,
            link: true,
          });

          // Establish target dependency and embed the .appex in the main app target.
          const mainTargetUuid = xcodeProject.getFirstTarget?.()?.uuid;
          if (mainTargetUuid && mainTargetUuid !== targetUuid) {
            xcodeProject.addTargetDependency?.(mainTargetUuid, [targetUuid]);
            xcodeProject.addBuildPhase?.(
              [`${extName}.appex`],
              "PBXCopyFilesBuildPhase",
              "Embed App Extensions",
              mainTargetUuid,
              "app_extension",
            );
          }
        }

        // Apply App Group entitlements, Info.plist, bundle ID, and framework search paths to NSE build configs.
        if (targetUuid) {
          const updatedTargets = xcodeProject.pbxNativeTargetSection?.() ?? {};
          const targetObj = updatedTargets[targetUuid] as
            | { buildConfigurationList?: string }
            | undefined;
          const configLists = xcodeProject.hash?.project?.objects?.XCConfigurationList ?? {};
          const configList = targetObj?.buildConfigurationList
            ? (configLists[targetObj.buildConfigurationList] as
                | { buildConfigurations?: Array<{ value: string }> }
                | undefined)
            : undefined;
          const buildConfigs = xcodeProject.pbxXCBuildConfigurationSection?.() ?? {};

          for (const ref of configList?.buildConfigurations ?? []) {
            const cfg = buildConfigs[ref.value] as
              | { buildSettings?: Record<string, unknown> }
              | undefined;
            if (!cfg?.buildSettings) continue;
            cfg.buildSettings.CODE_SIGN_ENTITLEMENTS = `"${entitlementsRelPath}"`;
            cfg.buildSettings.INFOPLIST_FILE = `"${infoPlistRelPath}"`;
            cfg.buildSettings.PRODUCT_BUNDLE_IDENTIFIER = `"${plan.iosBundleIdentifier}"`;
            cfg.buildSettings.SWIFT_VERSION = "5.0";
            cfg.buildSettings.TARGETED_DEVICE_FAMILY = `"1,2"`;
            cfg.buildSettings.FRAMEWORK_SEARCH_PATHS = [
              `"$(inherited)"`,
              `"$(PROJECT_DIR)/../modules/waylode-crypto/ios/Frameworks"`,
            ];
          }
        }

        return modConfig;
      });
    }

    if (configPlugins.withAndroidManifest) {
      const appAndroidPackage = config.android?.package ?? "com.gitpulse.mobile";
      const useFullyQualifiedAndroidNames = androidPackage !== appAndroidPackage;
      const serviceManifestName = useFullyQualifiedAndroidNames
        ? `${androidPackage}.push.WaylodeMessagingService`
        : ".push.WaylodeMessagingService";
      const receiverManifestName = useFullyQualifiedAndroidNames
        ? `${androidPackage}.push.WaylodeNotificationActionReceiver`
        : ".push.WaylodeNotificationActionReceiver";

      nextConfig = configPlugins.withAndroidManifest(nextConfig, (modConfig) => {
        const app = modConfig.modResults.manifest.application?.[0];
        if (app) {
          const services = (app.service as Array<Record<string, unknown>> | undefined) ?? [];
          const hasService = services.some(
            (s) =>
              (s.$ as Record<string, string> | undefined)?.["android:name"] ===
              serviceManifestName,
          );
          if (!hasService) {
            services.push({
              $: {
                "android:name": serviceManifestName,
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
              receiverManifestName,
          );
          if (!hasReceiver) {
            receivers.push({
              $: {
                "android:name": receiverManifestName,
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

export default withWaylodePushExtensions;
