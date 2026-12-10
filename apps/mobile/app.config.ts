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

export interface ValidateMobileAppConfigOptions {
  /** Base directory for resolving relative `codeSigningCertificate` paths (defaults to `apps/mobile`). */
  projectRoot?: string;
  /** When true, fails closed unless `codeSigningCertificate` exists on disk and contains a PEM certificate. */
  requireCertOnDisk?: boolean;
  /** True when local dev OTA override is active (forbidden in release/production builds). */
  devOtaOverride?: boolean;
  /** True when evaluating a release/production build. */
  isReleaseBuild?: boolean;
}

function isReleaseBuildEnv(): boolean {
  const easProfile = (process.env.EAS_BUILD_PROFILE ?? "").toLowerCase();
  return (
    process.env.NODE_ENV === "production" ||
    easProfile === "production" ||
    easProfile === "preview" ||
    process.env.WAYLODE_REQUIRE_OTA_CERT === "1"
  );
}

function isDevOtaOverrideEnv(): boolean {
  const raw = envCompat("WAYLODE_OTA_DEV_OVERRIDE", "GITPULSE_OTA_DEV_OVERRIDE");
  return raw === "1" || raw?.toLowerCase() === "true";
}

export function buildMobileAppConfig(context: Partial<ConfigContext> = {}): WaylodeMobileConfig {
  const base = context.config ?? {};
  const updatesUrl =
    envCompat("WAYLODE_UPDATES_URL", "GITPULSE_UPDATES_URL") ?? "https://u.expo.dev/00000000-0000-0000-0000-000000000000";
  const codeSigningCert =
    envCompat("WAYLODE_CODE_SIGNING_CERT", "GITPULSE_CODE_SIGNING_CERT") ?? WAYLODE_CODE_SIGNING_CERT_PATH;
  const isReleaseBuild = isReleaseBuildEnv();
  const devOtaOverride = isDevOtaOverrideEnv();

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
      enabled: !devOtaOverride,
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
      otaSecurityScope: "non-security-ui-only",
      otaDevOverride: devOtaOverride,
    },
  };

  validateMobileAppConfig(config, {
    projectRoot: context.projectRoot ?? __dirname,
    requireCertOnDisk: isReleaseBuild,
    devOtaOverride,
    isReleaseBuild,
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
    throw new Error("SECURITY VIOLATION: React Native New Architecture (newArchEnabled: true) is mandatory.");
  }

  if (options.devOtaOverride && options.isReleaseBuild) {
    throw new Error(
      "SECURITY VIOLATION (Opus M3): WAYLODE_OTA_DEV_OVERRIDE is strictly forbidden in release/production builds.",
    );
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

  if (options.requireCertOnDisk) {
    const projectRoot = options.projectRoot ?? __dirname;
    const resolvedCert = path.isAbsolute(updates.codeSigningCertificate)
      ? updates.codeSigningCertificate
      : path.resolve(projectRoot, updates.codeSigningCertificate);
    if (!fs.existsSync(resolvedCert)) {
      throw new Error(
        `SECURITY VIOLATION (Opus M3): Release OTA codeSigningCertificate missing on disk at "${resolvedCert}". Provision public cert via certificates/README.md or set WAYLODE_CODE_SIGNING_CERT.`,
      );
    }
    const pem = fs.readFileSync(resolvedCert, "utf8");
    if (!pem.includes("-----BEGIN CERTIFICATE-----")) {
      throw new Error(
        `SECURITY VIOLATION (Opus M3): OTA codeSigningCertificate at "${resolvedCert}" is not a valid PEM X.509 certificate.`,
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
