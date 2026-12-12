import fs from "node:fs";
import path from "node:path";
import type { ConfigContext, ExpoConfig } from "expo/config";

export const WAYLODE_IOS_APP_GROUP = "group.com.gitpulse.mobile";
export const WAYLODE_BUNDLE_ID = "com.gitpulse.mobile";
export const WAYLODE_NSE_BUNDLE_ID = "com.gitpulse.mobile.NotificationService";
export const WAYLODE_ANDROID_PACKAGE = "com.gitpulse.mobile";
export const WAYLODE_CODE_SIGNING_CERT_PATH = "./certificates/code-signing-certificate.pem";
export const WAYLODE_PLACEHOLDER_UPDATES_URL = "https://u.expo.dev/00000000-0000-0000-0000-000000000000";
const PLACEHOLDER_UUID = "00000000-0000-0000-0000-000000000000";

export interface ValidateMobileAppConfigOptions {
  /** Enforce release-only checks (certificate exists on disk, non-placeholder updates.url). */
  release?: boolean;
  /** Root directory used to resolve relative `codeSigningCertificate` paths. */
  projectRoot?: string;
}

export function isReleaseMobileBuild(env: NodeJS.ProcessEnv = process.env): boolean {
  const easProfile = env.EAS_BUILD_PROFILE?.toLowerCase();
  if (easProfile === "development") {
    return false;
  }
  if (easProfile === "production" || easProfile === "preview") {
    return true;
  }
  if (env.EAS_BUILD === "true") {
    return true;
  }
  const appVariant = env.APP_VARIANT?.toLowerCase();
  if (appVariant === "development") {
    return false;
  }
  if (appVariant === "production" || appVariant === "release") {
    return true;
  }
  if (env.WAYLODE_RELEASE_BUILD === "1" || env.WAYLODE_RELEASE_BUILD === "true") {
    return true;
  }
  return env.NODE_ENV === "production";
}

function isValidReleaseUpdatesUrl(rawUrl: string): boolean {
  if (
    rawUrl.length === 0 ||
    rawUrl === WAYLODE_PLACEHOLDER_UPDATES_URL ||
    rawUrl.toLowerCase().includes(PLACEHOLDER_UUID)
  ) {
    return false;
  }
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === "https:" && parsed.hostname.length > 0;
  } catch {
    return false;
  }
}

export interface WaylodeUpdatesConfig {
  url: string;
  enabled: boolean;
  fallbackToCacheTimeout: number;
  codeSigningCertificate: string;
  codeSigningMetadata: {
    keyid: string;
    alg: "rsa-v1_5-sha256";
  };
}

export interface WaylodeMobileConfig extends ExpoConfig {
  newArchEnabled: boolean;
  updates: WaylodeUpdatesConfig;
}

export function buildMobileAppConfig(context: Partial<ConfigContext> = {}): WaylodeMobileConfig {
  const base = context.config ?? {};
  const updatesUrl =
    envCompat("WAYLODE_UPDATES_URL", "GITPULSE_UPDATES_URL") ?? WAYLODE_PLACEHOLDER_UPDATES_URL;
  const codeSigningCert =
    envCompat("WAYLODE_CODE_SIGNING_CERT", "GITPULSE_CODE_SIGNING_CERT") ?? WAYLODE_CODE_SIGNING_CERT_PATH;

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
    // Opus M3: Mandatory offline-key code-signed OTA updates.
    // Security-critical approval sheet & P-256 hardware signing remain strictly native/Rust.
    updates: {
      url: updatesUrl,
      enabled: true,
      fallbackToCacheTimeout: 0,
      codeSigningCertificate: codeSigningCert,
      codeSigningMetadata: {
        keyid: envCompat("WAYLODE_CODE_SIGNING_KEYID", "GITPULSE_CODE_SIGNING_KEYID") ?? "main",
        alg: "rsa-v1_5-sha256",
      },
    },
    ios: {
      supportsTablet: true,
      bundleIdentifier: WAYLODE_BUNDLE_ID,
      entitlements: {
        "com.apple.security.application-groups": [WAYLODE_IOS_APP_GROUP],
        "aps-environment": "production",
        "keychain-access-groups": [`$(AppIdentifierPrefix)${WAYLODE_IOS_APP_GROUP}`],
      },
      infoPlist: {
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
      otaSecurityScope: "non-security-ui-only",
    },
  };

  validateMobileAppConfig(config, {
    release: isReleaseMobileBuild(),
    projectRoot: context.projectRoot ?? __dirname,
  });
  return config;
}

/**
 * Fails closed if mandatory Opus M3/M5 security invariants are missing from app.config.ts.
 *
 * When `options.release` is true (auto-enabled for production/EAS release prebuilds), also
 * fails closed if `updates.url` still uses the zeroed placeholder UUID or if the configured
 * OTA code-signing certificate file does not exist on disk.
 */
export function validateMobileAppConfig(
  config: Partial<WaylodeMobileConfig>,
  options: ValidateMobileAppConfigOptions = {},
): void {
  if (config.newArchEnabled !== true) {
    throw new Error("SECURITY VIOLATION: React Native New Architecture (newArchEnabled: true) is mandatory.");
  }

  const updates = config.updates;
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

  if (options.release === true) {
    const trimmedUrl = updates.url?.trim() ?? "";
    if (!isValidReleaseUpdatesUrl(trimmedUrl)) {
      throw new Error(
        `SECURITY VIOLATION (Opus M3): Release builds require a real HTTPS updates.url (got '${trimmedUrl || "<empty>"}'; placeholder ${WAYLODE_PLACEHOLDER_UPDATES_URL} is forbidden). Set WAYLODE_UPDATES_URL.`,
      );
    }

    const rootDir = options.projectRoot ?? __dirname;
    const resolvedCertPath = path.isAbsolute(updates.codeSigningCertificate)
      ? updates.codeSigningCertificate
      : path.resolve(rootDir, updates.codeSigningCertificate);
    let certExists = false;
    try {
      certExists = fs.statSync(resolvedCertPath).isFile();
    } catch {
      certExists = false;
    }
    if (!certExists) {
      throw new Error(
        `SECURITY VIOLATION (Opus M3): Release OTA code-signing certificate file is missing on disk at '${resolvedCertPath}'. Generate it offline per apps/mobile/certificates/README.md.`,
      );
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
