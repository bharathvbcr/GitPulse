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

export const WAYLODE_PROTOCOL_XCFRAMEWORK_REL_PATH =
  "../modules/waylode-crypto/ios/Frameworks/WaylodeProtocol.xcframework";

interface XcodeProjectLike {
  pbxTargetByName(name: string): unknown;
  getFirstTarget(): { uuid: string; target?: { name?: string } };
  getFirstProject(): { firstProject?: { mainGroup?: string } };
  addPbxGroup(files: string[], name: string, path: string): { uuid: string };
  addToPbxGroup(groupKey: string, parentGroupKey: string): void;
  addTarget(
    name: string,
    type: string,
    subfolder?: string,
    bundleId?: string,
  ): { uuid: string; pbxNativeTarget: { buildConfigurationList?: string; productReference?: string; buildPhases?: Array<{ value: string; comment?: string }> } };
  addBuildPhase(
    files: string[],
    buildPhaseType: string,
    comment: string,
    target?: string,
    folderType?: string,
    buildPath?: string,
  ): unknown;
  addFramework(
    path: string,
    opt?: { target?: string; customFramework?: boolean; embed?: boolean; link?: boolean },
  ): unknown;
  addTargetDependency(target: string, dependencyTargets: string[]): unknown;
  pbxXCBuildConfigurationSection(): Record<
    string,
    { isa?: string; name?: string; buildSettings?: Record<string, unknown> } | string
  >;
  pbxXCConfigurationList(): Record<
    string,
    { buildConfigurations?: Array<{ value: string }> } | string
  >;
  hash?: {
    project?: {
      objects?: Record<string, Record<string, Record<string, unknown> | string>>;
    };
  };
}

function hasNativeTarget(xcodeProject: XcodeProjectLike, name: string): boolean {
  if (xcodeProject.pbxTargetByName(name) || xcodeProject.pbxTargetByName(`"${name}"`)) {
    return true;
  }
  const nativeTargets = xcodeProject.hash?.project?.objects?.PBXNativeTarget ?? {};
  for (const [key, entry] of Object.entries(nativeTargets)) {
    if (key.endsWith("_comment") || typeof entry !== "object" || entry === null) {
      continue;
    }
    const targetName = typeof entry.name === "string" ? entry.name.replace(/^"|"$/g, "") : "";
    if (targetName === name) {
      return true;
    }
  }
  return false;
}

/**
 * Wires the pure-Swift `WaylodeNotificationService` `.appex` target into the iOS Xcode project:
 * - Attaches `NotificationService.swift`, `Info.plist`, and `WaylodeNotificationService.entitlements`
 * - Links `WaylodeProtocol.xcframework` into the NSE target (ZERO Hermes or React Native linkage)
 * - Adds target dependency and `"Embed App Extensions"` build phase on the host app target
 */
export function configureIosNotificationServiceTarget(
  xcodeProject: XcodeProjectLike,
  plan: ConfigPluginManifestResult,
): void {
  if (hasNativeTarget(xcodeProject, plan.iosExtensionName)) {
    return;
  }

  const extName = plan.iosExtensionName;
  const extFiles = [
    "NotificationService.swift",
    "Info.plist",
    "WaylodeNotificationService.entitlements",
  ];

  // Ensure PBXCopyFilesBuildPhase section exists before addTarget("app_extension")
  const objects = xcodeProject.hash?.project?.objects;
  if (objects && !objects.PBXCopyFilesBuildPhase) {
    objects.PBXCopyFilesBuildPhase = {};
  }

  const extGroup = xcodeProject.addPbxGroup(extFiles, extName, extName);
  const mainGroupKey = xcodeProject.getFirstProject()?.firstProject?.mainGroup;
  if (mainGroupKey) {
    xcodeProject.addToPbxGroup(extGroup.uuid, mainGroupKey);
  }

  const target = xcodeProject.addTarget(
    extName,
    "app_extension",
    extName,
    plan.iosBundleIdentifier,
  );

  // Compile pure Swift NSE source only (never Hermes or React Native)
  xcodeProject.addBuildPhase(
    [`${extName}/NotificationService.swift`],
    "PBXSourcesBuildPhase",
    "Sources",
    target.uuid,
  );

  // Link WaylodeProtocol.xcframework into the NSE Frameworks phase
  xcodeProject.addBuildPhase(
    [],
    "PBXFrameworksBuildPhase",
    "Frameworks",
    target.uuid,
  );
  xcodeProject.addFramework(WAYLODE_PROTOCOL_XCFRAMEWORK_REL_PATH, {
    target: target.uuid,
    customFramework: true,
    embed: false,
    link: true,
  });

  // Configure NSE build settings (entitlements, Info.plist, Swift 5.9, XCFramework search paths)
  const configListUuid = target.pbxNativeTarget?.buildConfigurationList;
  const configLists = xcodeProject.pbxXCConfigurationList();
  const buildConfigs = xcodeProject.pbxXCBuildConfigurationSection();
  const configList = configListUuid ? configLists[configListUuid] : undefined;
  const configRefs =
    configList && typeof configList === "object" ? configList.buildConfigurations ?? [] : [];

  for (const ref of configRefs) {
    const cfg = buildConfigs[ref.value];
    if (cfg && typeof cfg === "object" && cfg.buildSettings) {
      cfg.buildSettings.PRODUCT_NAME = `"${extName}"`;
      cfg.buildSettings.PRODUCT_BUNDLE_IDENTIFIER = `"${plan.iosBundleIdentifier}"`;
      cfg.buildSettings.INFOPLIST_FILE = `"${extName}/Info.plist"`;
      cfg.buildSettings.CODE_SIGN_ENTITLEMENTS = `"${extName}/WaylodeNotificationService.entitlements"`;
      cfg.buildSettings.SWIFT_VERSION = "5.9";
      cfg.buildSettings.IPHONEOS_DEPLOYMENT_TARGET = "16.4";
      cfg.buildSettings.TARGETED_DEVICE_FAMILY = '"1,2"';
      cfg.buildSettings.SKIP_INSTALL = "YES";
      cfg.buildSettings.GENERATE_INFOPLIST_FILE = "NO";
      cfg.buildSettings.FRAMEWORK_SEARCH_PATHS = [
        '"$(inherited)"',
        '"$(SRCROOT)/../modules/waylode-crypto/ios/Frameworks"',
      ];
    }
  }

  // Wire target dependency and Embed App Extensions build phase on the main app target
  const mainTarget = xcodeProject.getFirstTarget();
  if (mainTarget?.uuid) {
    xcodeProject.addTargetDependency(mainTarget.uuid, [target.uuid]);

    const copyPhases = (objects?.PBXCopyFilesBuildPhase ?? {}) as Record<
      string,
      Record<string, unknown> | string
    >;
    const hasEmbedPhase = Object.values(copyPhases).some(
      (phase) =>
        typeof phase === "object" &&
        phase !== null &&
        (phase.name === '"Embed App Extensions"' || phase.name === "Embed App Extensions") &&
        Number(phase.dstSubfolderSpec) === 13,
    );
    if (!hasEmbedPhase) {
      xcodeProject.addBuildPhase(
        [`${extName}.appex`],
        "PBXCopyFilesBuildPhase",
        "Embed App Extensions",
        mainTarget.uuid,
        "app_extension",
      );
    }
  }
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

  // Wire @expo/config-plugins dangerous/manifest/xcode mods lazily if installed during `expo prebuild`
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
        configureIosNotificationServiceTarget(modConfig.modResults, plan);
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

export default withWaylodePushExtensions;
