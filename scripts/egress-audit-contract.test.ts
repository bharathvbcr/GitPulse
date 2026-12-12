import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { devCspForPort } from "./dev-port.mjs";

/**
 * CI-backed egress and privacy audit contract.
 *
 * Enforces the invariants documented in PRIVACY.md and TELEMETRY.md:
 *   1. Zero analytics / telemetry SDKs in desktop, mobile, or Rust manifests.
 *   2. All outbound network preferences default to opt-in (`false`).
 *   3. Webview CSP forbids direct remote `https:` image loads (`img-src 'self' data: blob:`).
 *   4. Every outbound Rust network seam checks `crate::offline::ensure_online(...)`.
 */

function readRepoFile(relativePath: string): string {
  return readFileSync(new URL(`../${relativePath}`, import.meta.url), "utf8");
}

function bodyOf(source: string, signaturePrefix: string): string {
  const start = source.indexOf(signaturePrefix);
  expect(start, `${signaturePrefix} must exist`).toBeGreaterThanOrEqual(0);
  const end = source.indexOf("\n}\n", start);
  expect(end, `${signaturePrefix} must be closed`).toBeGreaterThan(start);
  return source.slice(start, end);
}

const BANNED_ANALYTICS_PATTERNS = [
  /posthog/i,
  /\bsentry\b/i,
  /mixpanel/i,
  /amplitude/i,
  /analytics-node|@segment\//i,
  /google-analytics|react-ga|gtag/i,
  /plausible-tracker/i,
  /fathom-client/i,
  /datadog|dd-trace/i,
  /bugsnag/i,
  /rollbar/i,
  /opentelemetry/i,
  /honeybadger/i,
  /newrelic/i,
  /logrocket/i,
  /fullstory/i,
  /hotjar/i,
  /matomo/i,
];

function collectPackageNames(packageJsonRaw: string): string[] {
  const pkg = JSON.parse(packageJsonRaw) as {
    dependencies?: Record<string, string>;
    devDependencies?: Record<string, string>;
    optionalDependencies?: Record<string, string>;
    peerDependencies?: Record<string, string>;
  };
  return [
    ...Object.keys(pkg.dependencies ?? {}),
    ...Object.keys(pkg.devDependencies ?? {}),
    ...Object.keys(pkg.optionalDependencies ?? {}),
    ...Object.keys(pkg.peerDependencies ?? {}),
  ];
}

function collectCargoDependencyNames(cargoTomlRaw: string): string[] {
  const names: string[] = [];
  let inDeps = false;
  for (const rawLine of cargoTomlRaw.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    if (line.startsWith("[")) {
      inDeps = /dependencies\b/.test(line);
      continue;
    }
    if (!inDeps) continue;
    const eq = line.indexOf("=");
    if (eq > 0) {
      names.push(line.slice(0, eq).trim().replace(/^"|"$/g, ""));
    }
  }
  return names;
}

describe("egress audit contract", () => {
  it("declares zero analytics or telemetry packages in desktop, mobile, and Rust manifests", () => {
    const desktopPkgs = collectPackageNames(readRepoFile("package.json"));
    const mobilePkgs = collectPackageNames(readRepoFile("apps/mobile/package.json"));
    const cargoDeps = collectCargoDependencyNames(readRepoFile("src-tauri/Cargo.toml"));

    for (const [manifest, deps] of [
      ["package.json", desktopPkgs],
      ["apps/mobile/package.json", mobilePkgs],
      ["src-tauri/Cargo.toml", cargoDeps],
    ] as const) {
      expect(deps.length, `${manifest} should have parsed dependencies`).toBeGreaterThan(0);
      for (const dep of deps) {
        for (const pattern of BANNED_ANALYTICS_PATTERNS) {
          expect(dep, `${manifest} must not declare analytics dependency ${dep}`).not.toMatch(
            pattern,
          );
        }
      }
    }
  });

  it("defaults all outbound network preferences to opt-in (false)", () => {
    const interfaceStore = readRepoFile("src/lib/stores/interfaceStore.ts");
    const defaultsStart = interfaceStore.indexOf("const DEFAULTS: InterfacePrefs = {");
    expect(defaultsStart).toBeGreaterThanOrEqual(0);
    const defaultsEnd = interfaceStore.indexOf("\n};", defaultsStart);
    expect(defaultsEnd).toBeGreaterThan(defaultsStart);
    const defaultsBlock = interfaceStore.slice(defaultsStart, defaultsEnd);

    // `includeBetaUpdates` is not in this list: it sends nothing. It only
    // chooses the channel a check compares against, and a check runs only
    // when `checkForUpdates` (which is listed, and off) allows it or the
    // person asks for one. A beta build defaults it to its own channel.
    expect(defaultsBlock).toMatch(/\bincludeBetaUpdates:\s*isBetaVersion\(APP_VERSION\)/);
    for (const pref of [
      "showGithubAvatars",
      "autoScanGithubAlerts",
      "checkForUpdates",
      "offlineMode",
    ]) {
      expect(defaultsBlock, `${pref} must default to false`).toMatch(
        new RegExp(`\\b${pref}:\\s*false\\b`),
      );
    }
  });

  it("enforces strict img-src 'self' data: blob: without https: in production and dev CSPs", () => {
    const tauriConf = JSON.parse(readRepoFile("src-tauri/tauri.conf.json")) as {
      app: { security: { csp: Record<string, string>; devCsp: Record<string, string> } };
    };
    for (const csp of [
      tauriConf.app.security.csp,
      tauriConf.app.security.devCsp,
      devCspForPort(5173),
    ]) {
      expect(csp["img-src"]).toBe("'self' data: blob:");
      // Remote media is the one exception, and only by a click: Markdown
      // audio and video render as click-to-load cards, so nothing is fetched
      // until the reader asks. scripts/dev-port.test.ts pins the exact value.
      expect(csp["media-src"]).toBe("blob: https:");
      for (const [directive, value] of Object.entries(csp)) {
        if (directive === "media-src") continue;
        expect(value.split(/\s+/), `${directive} must not admit https:`).not.toContain("https:");
      }
    }
  });

  it("guards all Rust outbound network seams with crate::offline::ensure_online", () => {
    const githubMod = readRepoFile("src-tauri/src/github/mod.rs");
    const forgeMod = readRepoFile("src-tauri/src/github/forge/mod.rs");
    const tunnelRs = readRepoFile("src-tauri/src/remote/tunnel.rs");
    const updatesMod = readRepoFile("src-tauri/src/updates/mod.rs");
    const remoteImageRs = readRepoFile("src-tauri/src/remote_image.rs");
    const offlineRs = readRepoFile("src-tauri/src/offline.rs");

    expect(offlineRs).toContain('pub const OFFLINE_ENV_VAR: &str = "WAYLODE_OFFLINE"');
    expect(bodyOf(githubMod, "fn capture_gh_args(")).toContain("crate::offline::ensure_online(");
    expect(bodyOf(forgeMod, "fn forge_http_client(")).toContain("crate::offline::ensure_online(");
    expect(bodyOf(updatesMod, "pub fn check_for_update_with_options(")).toContain(
      "crate::offline::ensure_online(",
    );
    expect(bodyOf(remoteImageRs, "pub fn fetch_remote_image(")).toContain(
      "crate::offline::ensure_online(",
    );

    const wsConnectIdx = tunnelRs.indexOf("tokio_tungstenite::connect_async_tls_with_config");
    expect(wsConnectIdx).toBeGreaterThan(0);
    const guardWindow = tunnelRs.slice(Math.max(0, wsConnectIdx - 600), wsConnectIdx);
    expect(guardWindow).toContain("crate::offline::ensure_online(");
  });
});
