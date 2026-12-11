import fs from "node:fs";
import path from "node:path";
import type { ConfigContext, ExpoConfig } from "expo/config";

export const WAYLODE_IOS_APP_GROUP = "group.com.gitpulse.mobile";
export const WAYLODE_BUNDLE_ID = "com.gitpulse.mobile";
export const WAYLODE_NSE_BUNDLE_ID = "com.gitpulse.mobile.NotificationService";
export const WAYLODE_ANDROID_PACKAGE = "com.gitpulse.mobile";
export const WAYLODE_CODE_SIGNING_CERT_PATH = "./certificates/code-signing-certificate.pem";
export const WAYLODE_DEFAULT_UPDATES_URL = "https://updates.gitpulse.dev/v1/manifest";
const ZERO_UUID_RE = /00000000-0000-0000-0000-000000000000/i;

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

export interface BuildMobileAppConfigOptions {
  /** Self-hosted OTA update URL supplied by enterprise MDM AppConfig. */
  mdmUpdatesUrl?: string;
}

/**
 * Resolves the effective OTA updates URL, giving precedence to an MDM-supplied
 * self-hosted update URL when valid and non-empty.
 */
export function resolveEffectiveUpdatesUrl(
  baseUrl: string,
  mdmUpdatesUrl?: string | null,
): string {
  const candidate = mdmUpdatesUrl?.trim() || baseUrl.trim();
  validateUpdatesUrl(candidate);
  return candidate;
}

function validateUpdatesUrl(rawUrl: string | undefined): void {
  const trimmed = rawUrl?.trim() ?? "";
  if (!trimmed) {
    throw new Error("SECURITY VIOLATION (Opus M3): expo-updates updates.url is mandatory.");
  }
  if (ZERO_UUID_RE.test(trimmed)) {
    throw new Error(
      "SECURITY VIOLATION (Opus M3): Placeholder zero-UUID updates.url is forbidden. Configure WAYLODE_UPDATES_URL or MDM updates_url.",
    );
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`SECURITY VIOLATION (Opus M3): Malformed updates.url "${trimmed}".`);
  }
  if (parsed.protocol !== "https:" || !parsed.hostname) {
    throw new Error(
      `SECURITY VIOLATION (Opus M3): updates.url must use https:// (got "${parsed.protocol}").`,
    );
  }
  if (parsed.username || parsed.password) {
    throw new Error("SECURITY VIOLATION (Opus M3): updates.url must not contain credentials.");
  }
}

export function buildMobileAppConfig(
  context: Partial<ConfigContext> = {},
  options: BuildMobileAppConfigOptions = {},
): WaylodeMobileConfig {
  const base = context.config ?? {};
  const mdmUpdatesUrl =
    options.mdmUpdatesUrl?.trim() ||
    envCompat("WAYLODE_MDM_UPDATES_URL", "GITPULSE_MDM_UPDATES_URL");
  const updatesUrl =
    mdmUpdatesUrl ??
    envCompat("WAYLODE_UPDATES_URL", "GITPULSE_UPDATES_URL") ??
    WAYLODE_DEFAULT_UPDATES_URL;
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

  validateMobileAppConfig(config);
  return config;
}

/**
 * Fails closed if mandatory Opus M3/M5 security invariants are missing from app.config.ts.
 */
export function validateMobileAppConfig(config: Partial<WaylodeMobileConfig>): void {
  if (config.newArchEnabled !== true) {
    throw new Error("SECURITY VIOLATION: React Native New Architecture (newArchEnabled: true) is mandatory.");
  }

  const updates = config.updates;
  validateUpdatesUrl(updates?.url);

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

  const resolvedCertPath = path.isAbsolute(updates.codeSigningCertificate)
    ? updates.codeSigningCertificate
    : path.resolve(__dirname, updates.codeSigningCertificate);
  if (!fs.existsSync(resolvedCertPath)) {
    throw new Error(
      `SECURITY VIOLATION (Opus M3): OTA codeSigningCertificate file not found at "${updates.codeSigningCertificate}". Provision an offline-generated X.509 certificate.`,
    );
  }
  const certPem = fs.readFileSync(resolvedCertPath, "utf8");
  if (certPem.includes("PRIVATE KEY")) {
    throw new Error(
      "SECURITY VIOLATION (Opus M3): Private signing keys MUST NEVER be stored in codeSigningCertificate.",
    );
  }
  if (!certPem.includes("-----BEGIN CERTIFICATE-----")) {
    throw new Error(
      `SECURITY VIOLATION (Opus M3): codeSigningCertificate "${updates.codeSigningCertificate}" is not a valid PEM X.509 certificate.`,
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
