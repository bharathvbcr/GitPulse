#!/usr/bin/env node
/**
 * Zero-dependency build-time synchronizer for `contracts/identity-migration.json`.
 *
 * Keeps packaging and OS protocol registration aligned across Primary and Labs:
 *   - `src-tauri/tauri.conf.json` (hardenedRuntime, NSIS installMode/hooks, updater pubkey)
 *   - `src-tauri/Info.plist` (`CFBundleURLTypes` for canonical + legacy URL schemes)
 *   - `src-tauri/windows/nsis-hooks.nsh` (`NSIS_HOOK_POSTINSTALL` / `NSIS_HOOK_POSTUNINSTALL`
 *     URL protocol handlers while preserving `NSIS_HOOK_PREINSTALL`)
 *   - `contracts/CHECKSUMS` (SHA-256 for `identity-migration.json` and `edition-boundary.schema.json`)
 *
 * Usage:
 *   node scripts/sync-identity-manifest.mjs          # sync files in-place
 *   node scripts/sync-identity-manifest.mjs --check  # exit 1 if any file is out of sync
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const IDENTITY_MANIFEST_REL = path.join("contracts", "identity-migration.json");
export const EDITION_CONTRACT_REL = path.join("contracts", "edition-boundary.schema.json");
export const CHECKSUMS_REL = path.join("contracts", "EDITION_CHECKSUMS");
export const TAURI_CONF_REL = path.join("src-tauri", "tauri.conf.json");
export const INFO_PLIST_REL = path.join("src-tauri", "Info.plist");
export const NSIS_HOOKS_REL = path.join("src-tauri", "windows", "nsis-hooks.nsh");

const NSIS_BEGIN_MARKER = "; BEGIN GENERATED: identity-migration-url-schemes";
const NSIS_END_MARKER = "; END GENERATED: identity-migration-url-schemes";

/** @param {Buffer | string} content */
function sha256Hex(content) {
  return createHash("sha256").update(content).digest("hex");
}

/**
 * Validates the parsed `contracts/identity-migration.json` structure.
 * @param {any} manifest
 */
export function validateManifest(manifest) {
  if (!manifest || typeof manifest !== "object") {
    throw new Error("identity-migration.json must be a JSON object");
  }
  if (manifest.schema_version !== 1) {
    throw new Error(`unsupported identity-migration.json schema_version: ${manifest.schema_version}`);
  }
  if (!manifest.canonical?.bundle_identifier || !manifest.canonical?.product_name || !manifest.canonical?.main_binary_name) {
    throw new Error("identity-migration.json missing canonical identity fields");
  }
  if (!Array.isArray(manifest.legacy_bundle_identifiers) || manifest.legacy_bundle_identifiers.length === 0) {
    throw new Error("identity-migration.json missing legacy_bundle_identifiers");
  }
  if (!Array.isArray(manifest.legacy_config_dirs) || manifest.legacy_config_dirs.length === 0) {
    throw new Error("identity-migration.json missing legacy_config_dirs");
  }
  if (!Array.isArray(manifest.url_schemes?.all) || manifest.url_schemes.all.length === 0) {
    throw new Error("identity-migration.json missing url_schemes.all");
  }
  for (const scheme of manifest.url_schemes.all) {
    if (typeof scheme !== "string" || !/^[a-z][a-z0-9+.-]*$/.test(scheme)) {
      throw new Error(`invalid URL scheme in identity-migration.json: ${JSON.stringify(scheme)}`);
    }
  }
  if (typeof manifest.packaging?.macos?.hardened_runtime !== "boolean") {
    throw new Error("identity-migration.json missing packaging.macos.hardened_runtime");
  }
  if (typeof manifest.packaging?.windows?.nsis_install_mode !== "string") {
    throw new Error("identity-migration.json missing packaging.windows.nsis_install_mode");
  }
  if (typeof manifest.packaging?.windows?.nsis_hooks !== "string") {
    throw new Error("identity-migration.json missing packaging.windows.nsis_hooks");
  }
  if (typeof manifest.packaging?.updater?.pubkey !== "string" || !manifest.packaging.updater.pubkey.trim()) {
    throw new Error("identity-migration.json missing packaging.updater.pubkey");
  }
  return manifest;
}

/**
 * Reads and validates `contracts/identity-migration.json` from `repoRoot`.
 * @param {string} repoRoot
 */
export function loadIdentityManifest(repoRoot) {
  const manifestPath = path.join(repoRoot, IDENTITY_MANIFEST_REL);
  if (!existsSync(manifestPath)) {
    throw new Error(`${IDENTITY_MANIFEST_REL} is missing`);
  }
  return validateManifest(JSON.parse(readFileSync(manifestPath, "utf8")));
}

/**
 * Applies manifest packaging fields to a parsed `tauri.conf.json` object (returns a new JSON string).
 * @param {string} currentText
 * @param {any} manifest
 * @returns {string}
 */
export function renderTauriConf(currentText, manifest) {
  const conf = JSON.parse(currentText);
  conf.productName = manifest.canonical.product_name;
  conf.mainBinaryName = manifest.canonical.main_binary_name;
  conf.identifier = manifest.canonical.bundle_identifier;

  conf.bundle = conf.bundle ?? {};
  conf.bundle.macOS = conf.bundle.macOS ?? {};
  if (manifest.packaging.macos.hardened_runtime) {
    conf.bundle.macOS.hardenedRuntime = true;
  } else {
    conf.bundle.macOS.hardenedRuntime = false;
  }
  // Preserve ad-hoc signing fallback ("-") for certificate-free CI/release builds
  // when no explicit Developer ID / Apple Development identity is configured.
  if (conf.bundle.macOS.signingIdentity === undefined) {
    conf.bundle.macOS.signingIdentity = "-";
  }

  conf.bundle.windows = conf.bundle.windows ?? {};
  conf.bundle.windows.nsis = conf.bundle.windows.nsis ?? {};
  conf.bundle.windows.nsis.installerHooks = manifest.packaging.windows.nsis_hooks;
  conf.bundle.windows.nsis.installMode = manifest.packaging.windows.nsis_install_mode;

  conf.plugins = conf.plugins ?? {};
  conf.plugins.updater = conf.plugins.updater ?? {};
  conf.plugins.updater.pubkey = manifest.packaging.updater.pubkey;

  return `${JSON.stringify(conf, null, 2)}\n`;
}

/**
 * Renders the `<key>CFBundleURLTypes</key>` XML snippet for `src-tauri/Info.plist`.
 * @param {any} manifest
 * @returns {string}
 */
export function renderUrlTypesBlock(manifest) {
  const schemesXml = manifest.url_schemes.all
    .map((/** @type {string} */ scheme) => `        <string>${scheme}</string>`)
    .join("\n");
  return [
    "  <key>CFBundleURLTypes</key>",
    "  <array>",
    "    <dict>",
    "      <key>CFBundleTypeRole</key>",
    "      <string>Viewer</string>",
    "      <key>CFBundleURLName</key>",
    `      <string>${manifest.canonical.bundle_identifier}</string>`,
    "      <key>CFBundleURLSchemes</key>",
    "      <array>",
    schemesXml,
    "      </array>",
    "    </dict>",
    "  </array>",
  ].join("\n");
}

/**
 * Updates `src-tauri/Info.plist` with the manifest's `CFBundleURLTypes` block.
 * @param {string} currentText
 * @param {any} manifest
 * @returns {string}
 */
export function renderInfoPlist(currentText, manifest) {
  const block = renderUrlTypesBlock(manifest);
  const existingRe = /  <key>CFBundleURLTypes<\/key>\s*<array>[\s\S]*?<\/array>\s*(?=\n  <key>|\n<\/dict>)/;
  if (existingRe.test(currentText)) {
    return currentText.replace(existingRe, block);
  }
  const anchor = "  <key>NSRequiresAquaSystemAppearance</key>\n  <false/>\n";
  if (currentText.includes(anchor)) {
    return currentText.replace(anchor, `${anchor}${block}\n`);
  }
  const dictClose = "\n</dict>";
  if (currentText.includes(dictClose)) {
    return currentText.replace(dictClose, `\n${block}${dictClose}`);
  }
  throw new Error("Info.plist missing </dict> closing tag");
}

/**
 * Renders the generated NSIS URL protocol handler macros for `src-tauri/windows/nsis-hooks.nsh`.
 * @param {any} manifest
 * @returns {string}
 */
export function renderNsisProtocolHooks(manifest) {
  const product = manifest.canonical.product_name;
  const bin = manifest.canonical.main_binary_name;
  const schemes = manifest.url_schemes.all;

  const registerLines = schemes.flatMap((/** @type {string} */ scheme) => [
    `  WriteRegStr HKCU "Software\\Classes\\${scheme}" "" "URL:${product} Protocol"`,
    `  WriteRegStr HKCU "Software\\Classes\\${scheme}" "URL Protocol" ""`,
    `  WriteRegStr HKCU "Software\\Classes\\${scheme}\\DefaultIcon" "" '"$INSTDIR\\${bin}.exe",0'`,
    `  WriteRegStr HKCU "Software\\Classes\\${scheme}\\shell\\open\\command" "" '"$INSTDIR\\${bin}.exe" "%1"'`,
  ]);

  const unregisterLines = schemes.map(
    (/** @type {string} */ scheme) => `  DeleteRegKey HKCU "Software\\Classes\\${scheme}"`,
  );

  return [
    NSIS_BEGIN_MARKER,
    "; Registers canonical and legacy URL schemes from contracts/identity-migration.json.",
    "!macro NSIS_HOOK_POSTINSTALL",
    ...registerLines,
    "!macroend",
    "",
    "!macro NSIS_HOOK_POSTUNINSTALL",
    ...unregisterLines,
    "!macroend",
    NSIS_END_MARKER,
  ].join("\n");
}

/**
 * Updates `src-tauri/windows/nsis-hooks.nsh` while preserving `NSIS_HOOK_PREINSTALL` intact.
 * @param {string} currentText
 * @param {any} manifest
 * @returns {string}
 */
export function renderNsisHooks(currentText, manifest) {
  const generated = renderNsisProtocolHooks(manifest);
  const startIdx = currentText.indexOf(NSIS_BEGIN_MARKER);
  const endIdx = currentText.indexOf(NSIS_END_MARKER);
  if (startIdx !== -1 && endIdx !== -1 && endIdx > startIdx) {
    const before = currentText.slice(0, startIdx).trimEnd();
    const after = currentText.slice(endIdx + NSIS_END_MARKER.length).trimStart();
    return after ? `${before}\n\n${generated}\n\n${after}` : `${before}\n\n${generated}\n`;
  }
  return `${currentText.trimEnd()}\n\n${generated}\n`;
}

/**
 * Updates `contracts/CHECKSUMS` lines for `edition-boundary.schema.json` and `identity-migration.json`.
 * @param {string} repoRoot
 * @param {string} currentText
 * @returns {string}
 */
export function renderChecksums(repoRoot, currentText) {
  const lines = currentText.split(/\r?\n/).filter((l) => l.trim().length > 0);
  /** @type {Array<[string, string]>} */
  const entries = [];
  for (const line of lines) {
    const parts = line.trim().split(/\s{2,}/);
    if (parts.length === 2) entries.push([parts[1], parts[0]]);
  }
  const managed = ["edition-boundary.schema.json", "identity-migration.json"];
  for (const name of managed) {
    const full = path.join(repoRoot, "contracts", name);
    if (!existsSync(full)) continue;
    const hash = sha256Hex(readFileSync(full));
    const idx = entries.findIndex(([file]) => file === name);
    if (idx === -1) entries.push([name, hash]);
    else entries[idx] = [name, hash];
  }
  return `${entries.map(([file, hash]) => `${hash}  ${file}`).join("\n")}\n`;
}

/**
 * Computes desired file updates for `repoRoot` and either checks or writes them.
 * @param {string} repoRoot
 * @param {{ write?: boolean }} [opts]
 * @returns {{ ok: boolean, drifted: string[], updated: string[] }}
 */
export function syncIdentityManifest(repoRoot, opts = {}) {
  const write = opts.write ?? false;
  const manifest = loadIdentityManifest(repoRoot);

  /** @type {Array<{ rel: string, render: (current: string) => string }>} */
  const targets = [
    { rel: TAURI_CONF_REL, render: (cur) => renderTauriConf(cur, manifest) },
    { rel: INFO_PLIST_REL, render: (cur) => renderInfoPlist(cur, manifest) },
    { rel: NSIS_HOOKS_REL, render: (cur) => renderNsisHooks(cur, manifest) },
    { rel: CHECKSUMS_REL, render: (cur) => renderChecksums(repoRoot, cur) },
  ];

  /** @type {string[]} */
  const drifted = [];
  /** @type {string[]} */
  const updated = [];

  for (const target of targets) {
    const full = path.join(repoRoot, target.rel);
    if (!existsSync(full)) {
      drifted.push(`${target.rel} (missing)`);
      continue;
    }
    const current = readFileSync(full, "utf8");
    const desired = target.render(current);
    if (current !== desired) {
      if (write) {
        writeFileSync(full, desired, "utf8");
        updated.push(target.rel);
      } else {
        drifted.push(target.rel);
      }
    }
  }

  return { ok: drifted.length === 0, drifted, updated };
}

export function usage() {
  return formatUsage({
    name: "sync-identity-manifest",
    summary: "Synchronize or verify tauri.conf.json, Info.plist, nsis-hooks.nsh, and contracts/CHECKSUMS from contracts/identity-migration.json.",
    flags: [
      { flag: "--check", description: "Verify files match contracts/identity-migration.json without writing (exit 1 on drift)" },
      { flag: "--write", description: "Write synchronized files in place (default)" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 synchronized · 1 drift detected or invalid manifest · 2 usage",
  });
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  let check = false;
  for (const arg of argv) {
    if (arg === "--check") check = true;
    else if (arg === "--write") check = false;
    else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { check };
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const args = parseArgs(argv);
  if ("error" in args) {
    console.error(`FAIL: ${args.error}\n`);
    console.error(usage());
    return 2;
  }
  try {
    const res = syncIdentityManifest(REPO_ROOT, { write: !args.check });
    if (args.check) {
      if (res.ok) {
        console.log("OK: identity manifest packaging targets are in sync");
        return 0;
      }
      console.error(`FAIL: identity manifest drift in: ${res.drifted.join(", ")}`);
      console.error("Run `node scripts/sync-identity-manifest.mjs --write` to synchronize.");
      return 1;
    }
    if (res.updated.length === 0) {
      console.log("OK: identity manifest packaging targets already up to date");
    } else {
      console.log(`OK: updated ${res.updated.join(", ")}`);
    }
    return 0;
  } catch (err) {
    console.error(`FAIL: ${err instanceof Error ? err.message : String(err)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
