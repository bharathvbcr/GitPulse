import fs from "node:fs";
import path from "node:path";
import type { ConfigContext, ExpoConfig } from "expo/config";

export const WAYLODE_IOS_APP_GROUP = "group.com.gitpulse.mobile";
export const WAYLODE_BUNDLE_ID = "com.gitpulse.mobile";
export const WAYLODE_NSE_BUNDLE_ID = "com.gitpulse.mobile.NotificationService";
export const WAYLODE_ANDROID_PACKAGE = "com.gitpulse.mobile";
export const WAYLODE_CODE_SIGNING_CERT_PATH = "./certificates/code-signing-certificate.pem";

export interface WaylodeUpdatesConfig {
  url: string;
  enabled: boolean;
  fallbackToCacheTimeout: number;
  codeSigningCertificate?: string;
  codeSigningMetadata: {
    keyid: string;
    alg: "rsa-v1_5-sha256";
  };
}

export interface WaylodeMobileConfig extends ExpoConfig {
  newArchEnabled: boolean;
  updates: WaylodeUpdatesConfig;
}

export interface ValidateMobileAppConfigOptions {
  /** Base directory used to resolve relative `codeSigningCertificate` paths. */
  projectRoot?: string;
  /** When true (default for release builds), fail closed if `codeSigningCertificate` does not exist on disk. */
  requireCertOnDisk?: boolean;
  /** Explicit local development mode where OTA updates are disabled. Forbidden in release builds. */
  localDevUpdatesDisabled?: boolean;
}

export function isReleaseBuildEnv(env: NodeJS.ProcessEnv = process.env): boolean {
  const profile = (env.EAS_BUILD_PROFILE ?? "").toLowerCase();
  const appEnv = (env.APP_ENV ?? "").toLowerCase();
  return (
    profile === "production" ||
    profile === "release" ||
    appEnv === "production" ||
    env.WAYLODE_REQUIRE_OTA_CERT === "1" ||
    (env.EAS_BUILD === "true" && profile !== "development")
  );
}

export function isLocalDevUpdatesDisabledEnv(env: NodeJS.ProcessEnv = process.env): boolean {
  return env.WAYLODE_LOCAL_DEV_UPDATES_DISABLED === "1";
}

export function resolveCodeSigningCertPath(
  certPath: string,
  projectRoot: string = __dirname,
): string {
  return path.isAbsolute(certPath) ? certPath : path.resolve(projectRoot, certPath);
}

export function buildMobileAppConfig(context: Partial<ConfigContext> = {}): WaylodeMobileConfig {
  const base = context.config ?? {};
  const projectRoot = context.projectRoot ?? __dirname;
  const releaseBuild = isReleaseBuildEnv();
  const localDevDisabled = isLocalDevUpdatesDisabledEnv();

  if (releaseBuild && localDevDisabled) {
    throw new Error(
      "SECURITY VIOLATION (Opus M3): WAYLODE_LOCAL_DEV_UPDATES_DISABLED=1 is forbidden for release builds.",
    );
  }

  const updatesUrl =
    envCompat("WAYLODE_UPDATES_URL", "GITPULSE_UPDATES_URL") ??
    "https://u.expo.dev/00000000-0000-0000-0000-000000000000";
  const codeSigningCert =
    envCompat("WAYLODE_CODE_SIGNING_CERT", "GITPULSE_CODE_SIGNING_CERT") ??
    WAYLODE_CODE_SIGNING_CERT_PATH;

  const codeSigningMetadata = {
    keyid: envCompat("WAYLODE_CODE_SIGNING_KEYID", "GITPULSE_CODE_SIGNING_KEYID") ?? "main",
    alg: "rsa-v1_5-sha256" as const,
  };

  const updates: WaylodeUpdatesConfig = localDevDisabled
    ? {
        url: updatesUrl,
        enabled: false,
        fallbackToCacheTimeout: 0,
        codeSigningMetadata,
      }
    : {
        url: updatesUrl,
        enabled: true,
        fallbackToCacheTimeout: 0,
        codeSigningCertificate: codeSigningCert,
        codeSigningMetadata,
      };

  const config: WaylodeMobileConfig = {
    ...base,
    name: "Waylode",
    slug: "gitpulse-mobile",
    // The OTA runtime (policy "appVersion" below): one value per Expo SDK major, so an update
    // built for one SDK never reaches a binary built for another. Moving the SDK major means
    // a new value here, in package.json, in plugins/templates/ios/Info.plist and in
    // __tests__/runtime-identity.test.ts. https://docs.expo.dev/eas-update/runtime-versions/
    version: "0.2.0",
    orientation: "portrait",
    scheme: "gitpulse",
    userInterfaceStyle: "dark",
    // React Native New Architecture (Fabric + TurboModules) mandatory for JSI/Expo Modules
    newArchEnabled: true,
    runtimeVersion: {
      policy: "appVersion",
    },
    // Opus M3: Mandatory offline-key code-signed OTA updates for release builds;
    // explicit local dev opt-out (WAYLODE_LOCAL_DEV_UPDATES_DISABLED=1) disables OTA updates locally.
    updates,
    ios: {
      supportsTablet: true,
      bundleIdentifier: WAYLODE_BUNDLE_ID,
      entitlements: {
        "com.apple.security.application-groups": [WAYLODE_IOS_APP_GROUP],
        "aps-environment": "production",
        "keychain-access-groups": [`$(AppIdentifierPrefix)${WAYLODE_IOS_APP_GROUP}`],
      },
      infoPlist: {
        AppIdentifierPrefix: "$(AppIdentifierPrefix)",
        NSFaceIDUsageDescription:
          "Waylode uses Face ID to authorize hardware-signed P-256 tool approval decisions and step-up terminal input.",
        NSCameraUsageDescription:
          "Waylode uses the camera to scan desktop QR codes for end-to-end encrypted device pairing.",
        UIBackgroundModes: ["remote-notification"],
        ITSAppUsesNonExemptEncryption: false,
      },
    },
    android: {
      package: WAYLODE_ANDROID_PACKAGE,
      // Opus M5: Explicitly request biometric & notification permissions; NEVER USE_FULL_SCREEN_INTENT.
      permissions: [
        "android.permission.USE_BIOMETRIC",
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.CAMERA",
        "android.permission.INTERNET",
        "android.permission.WAKE_LOCK",
      ],
      blockedPermissions: ["android.permission.USE_FULL_SCREEN_INTENT"],
    },
    plugins: [
      "expo-router",
      [
        "expo-updates",
        {
          username: "gitpulse",
        },
      ],
      [
        "expo-notifications",
        {
          color: "#0F172A",
          defaultChannel: "gitpulse_approvals",
        },
      ],
      [
        "expo-camera",
        {
          cameraPermission:
            "Waylode uses the camera to scan desktop QR pairing codes.",
        },
      ],
      [
        "./plugins/with-nse",
        {
          appGroup: WAYLODE_IOS_APP_GROUP,
          nseBundleIdentifier: WAYLODE_NSE_BUNDLE_ID,
          androidPackage: WAYLODE_ANDROID_PACKAGE,
        },
      ],
    ],
    experiments: {
      typedRoutes: true,
    },
    extra: {
      appGroup: WAYLODE_IOS_APP_GROUP,
      otaSecurityScope: localDevDisabled ? "local-dev-ota-disabled" : "non-security-ui-only",
    },
  };

  validateMobileAppConfig(config, {
    projectRoot,
    requireCertOnDisk: releaseBuild,
    localDevUpdatesDisabled: localDevDisabled,
  });
  return config;
}

/**
 * Fails closed if mandatory Opus M3/M5 security invariants are missing from app.config.ts.
 */
export function validateMobileAppConfig(
  config: Partial<WaylodeMobileConfig>,
  options: ValidateMobileAppConfigOptions = {},
): void {
  if (config.newArchEnabled !== true) {
    throw new Error(
      "SECURITY VIOLATION: React Native New Architecture (newArchEnabled: true) is mandatory.",
    );
  }

  const updates = config.updates;
  const allowDisabledOtaForLocalDev =
    options.localDevUpdatesDisabled === true &&
    options.requireCertOnDisk !== true &&
    updates?.enabled === false;

  if (!allowDisabledOtaForLocalDev) {
    if (!updates?.codeSigningCertificate || updates.codeSigningCertificate.trim().length === 0) {
      throw new Error(
        "SECURITY VIOLATION (Opus M3): expo-updates codeSigningCertificate is mandatory.",
      );
    }

    const certLower = updates.codeSigningCertificate.toLowerCase();
    if (certLower.includes("private") || certLower.endsWith(".key")) {
      throw new Error(
        "SECURITY VIOLATION (Opus M3): Private signing keys MUST NEVER be referenced in app.config.ts.",
      );
    }

    if (
      !updates.codeSigningMetadata ||
      !updates.codeSigningMetadata.keyid ||
      updates.codeSigningMetadata.alg !== "rsa-v1_5-sha256"
    ) {
      throw new Error(
        "SECURITY VIOLATION (Opus M3): expo-updates codeSigningMetadata must specify keyid and alg 'rsa-v1_5-sha256'.",
      );
    }

    if (options.requireCertOnDisk) {
      const resolvedPath = resolveCodeSigningCertPath(
        updates.codeSigningCertificate,
        options.projectRoot ?? __dirname,
      );
      if (!fs.existsSync(resolvedPath)) {
        throw new Error(
          `SECURITY VIOLATION (Opus M3): OTA codeSigningCertificate does not exist on disk at "${resolvedPath}". Generate it offline per certificates/README.md or set WAYLODE_LOCAL_DEV_UPDATES_DISABLED=1 for local dev builds.`,
        );
      }
    }
  }

  const iosGroups = (
    config.ios?.entitlements as Record<string, unknown> | undefined
  )?.["com.apple.security.application-groups"];
  if (!Array.isArray(iosGroups) || !iosGroups.includes(WAYLODE_IOS_APP_GROUP)) {
    throw new Error(
      `SECURITY VIOLATION (Opus M2): iOS entitlements must include App Group ${WAYLODE_IOS_APP_GROUP}.`,
    );
  }

  const androidPerms = config.android?.permissions ?? [];
  if (androidPerms.includes("android.permission.USE_FULL_SCREEN_INTENT")) {
    throw new Error(
      "SECURITY VIOLATION (Opus M5): Android USE_FULL_SCREEN_INTENT is forbidden.",
    );
  }
}

/** The renamed env var wins unless it is empty or unset; then the pre-rename name (as main's env_compat does). */
const envCompat = (name: string, legacy: string): string | undefined =>
  process.env[name] || process.env[legacy] || undefined;

export default function expoConfig(context: ConfigContext): WaylodeMobileConfig {
  return buildMobileAppConfig(context);
}
