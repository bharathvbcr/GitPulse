#!/usr/bin/env node
/**
 * Sync Waylode (GitPulse) DevCouncil pins from a published DevCouncil release's
 * `release-compat.json` manifest.
 *
 * Security & runtime invariant:
 *   Waylode runtime installs NEVER fetch remote manifests at user runtime.
 *   This CI/maintainer script fetches `release-compat.json` at pin-bump time,
 *   verifies schema compatibility against `MIN_READER_SCHEMA_VERSION` and
 *   archive SHA-256 format, and writes compile-time pins into:
 *     - src-tauri/src/tool_install/release.rs (PINNED_RELEASES)
 *     - src-tauri/src/tool_install/mod.rs (PUBLIC_DEVMAP_REV)
 *     - src/lib/tools/devcouncilInstall.ts (PUBLIC_DEVMAP_RELEASE_TAG, PUBLIC_DEVMAP_REV)
 *     - src-tauri/vendored/VENDOR.json (optional --update-vendor-commit, or re-vendor)
 *
 * Usage:
 *   node scripts/sync-devcouncil-pin.mjs --tag v0.3.0 [--dry-run] [--update-vendor-commit]
 *   node scripts/sync-devcouncil-pin.mjs --manifest /path/to/release-compat.json [--root DIR] [--dry-run]
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEVCOUNCIL_REPO = "https://github.com/bharathvbcr/DevCouncil";
const TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const SHA40_RE = /^[0-9a-f]{40}$/;
const SHA64_RE = /^[0-9a-f]{64}$/;

/**
 * Read MIN_READER_SCHEMA_VERSION and CURRENT_SCHEMA_VERSION from vendored devmap-store.
 * @param {string} root
 * @returns {{ currentSchema: number, minReaderSchema: number }}
 */
export function readVendoredStoreSchema(root) {
  const schemaPath = path.join(root, "src-tauri", "vendored", "devmap-store", "src", "schema.rs");
  const text = readFileSync(schemaPath, "utf8");
  const currentMatch = /pub const CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)\s*;/.exec(text);
  const minMatch = /pub const MIN_READER_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)\s*;/.exec(text);
  if (!currentMatch || !minMatch) {
    throw new Error(`could not parse store schema constants from ${schemaPath}`);
  }
  return {
    currentSchema: Number(currentMatch[1]),
    minReaderSchema: Number(minMatch[1]),
  };
}

/**
 * Validate release-compat.json structure and check schema compatibility against Waylode's
 * vendored devmap-store reader floor.
 * @param {any} manifest
 * @param {{ currentSchema: number, minReaderSchema: number }} localSchema
 * @param {string} [expectedTag]
 */
export function validateCompatManifest(manifest, localSchema, expectedTag) {
  if (!manifest || typeof manifest !== "object") {
    throw new Error("release-compat.json must be a JSON object");
  }
  if (manifest.schema_version !== 1) {
    throw new Error(`unsupported release-compat.json schema_version: ${manifest.schema_version}`);
  }
  if (typeof manifest.tag !== "string" || !TAG_RE.test(manifest.tag)) {
    throw new Error(`invalid release tag in manifest: ${JSON.stringify(manifest.tag)}`);
  }
  if (expectedTag && manifest.tag !== expectedTag) {
    throw new Error(`manifest tag ${manifest.tag} does not match requested tag ${expectedTag}`);
  }
  if (typeof manifest.commit !== "string" || !SHA40_RE.test(manifest.commit)) {
    throw new Error(`invalid 40-char commit SHA in manifest: ${JSON.stringify(manifest.commit)}`);
  }
  const store = manifest.schemas?.devmap_store;
  if (
    !store ||
    typeof store.current_schema_version !== "number" ||
    typeof store.min_reader_schema_version !== "number"
  ) {
    throw new Error("manifest is missing schemas.devmap_store version numbers");
  }
  if (store.current_schema_version < localSchema.minReaderSchema) {
    throw new Error(
      `incompatible DevCouncil release ${manifest.tag}: writes store schema ${store.current_schema_version}, ` +
        `below Waylode MIN_READER_SCHEMA_VERSION (${localSchema.minReaderSchema})`,
    );
  }
  if (!Array.isArray(manifest.archives) || manifest.archives.length === 0) {
    throw new Error("manifest lists no archives");
  }
  for (const archive of manifest.archives) {
    if (
      !archive ||
      typeof archive.name !== "string" ||
      typeof archive.target !== "string" ||
      typeof archive.format !== "string" ||
      !SHA64_RE.test(archive.sha256)
    ) {
      throw new Error(`malformed archive entry in manifest: ${JSON.stringify(archive)}`);
    }
  }
}

/**
 * Select devmap prebuilt archives compatible with release.rs AssetFormat (tar.xz / tar.gz).
 * @param {any} manifest
 */
export function selectDevmapPins(manifest) {
  const formatMap = {
    "tar.xz": "AssetFormat::TarXz",
    "tar.gz": "AssetFormat::TarGz",
  };
  const pins = [];
  const seenTargets = new Set();
  for (const archive of manifest.archives) {
    if (!archive.name.startsWith("devmap-cli-")) continue;
    const rustFormat = formatMap[archive.format];
    if (!rustFormat) continue; // release.rs unpack_asset supports TarXz, TarGz, Raw (not Zip)
    if (seenTargets.has(archive.target)) continue;
    seenTargets.add(archive.target);
    pins.push({
      tool: "devmap",
      version: manifest.tag,
      target: archive.target,
      asset_name: archive.name,
      format: rustFormat,
      sha256: archive.sha256.toLowerCase(),
    });
  }
  pins.sort((a, b) => a.target.localeCompare(b.target));
  if (pins.length === 0) {
    throw new Error(`manifest ${manifest.tag} contains no supported devmap-cli tar.xz/tar.gz archives`);
  }
  return pins;
}

/**
 * Render the PINNED_RELEASES Rust array literal for devmap pins.
 * @param {ReturnType<typeof selectDevmapPins>} pins
 * @returns {string}
 */
export function renderPinnedReleasesConst(pins) {
  const entries = pins.map(
    (p) =>
      `    PinnedRelease {\n` +
      `        tool: "${p.tool}",\n` +
      `        version: "${p.version}",\n` +
      `        target: "${p.target}",\n` +
      `        asset_name: "${p.asset_name}",\n` +
      `        format: ${p.format},\n` +
      `        sha256: "${p.sha256}",\n` +
      `    },`,
  );
  return `pub const PINNED_RELEASES: &[PinnedRelease] = &[\n${entries.join("\n")}\n];`;
}

/**
 * Apply pin updates to Waylode files under root.
 * @param {object} opts
 * @param {string} opts.root
 * @param {any} opts.manifest
 * @param {boolean} [opts.dryRun]
 * @param {boolean} [opts.updateVendorCommit]
 */
export function applyPinSync({ root = DEFAULT_ROOT, manifest, dryRun = false, updateVendorCommit = false }) {
  const localSchema = readVendoredStoreSchema(root);
  validateCompatManifest(manifest, localSchema);
  const pins = selectDevmapPins(manifest);
  const updated = [];

  // 1. src-tauri/src/tool_install/release.rs
  const releaseRsRel = "src-tauri/src/tool_install/release.rs";
  const releaseRsPath = path.join(root, releaseRsRel);
  const releaseRs = readFileSync(releaseRsPath, "utf8");
  const pinnedBlockRe = /pub const PINNED_RELEASES:\s*&\[PinnedRelease\]\s*=\s*&\[[\s\S]*?\];/;
  if (!pinnedBlockRe.test(releaseRs)) {
    throw new Error(`could not locate PINNED_RELEASES in ${releaseRsRel}`);
  }
  const nextReleaseRs = releaseRs.replace(pinnedBlockRe, renderPinnedReleasesConst(pins));
  if (nextReleaseRs !== releaseRs) {
    if (!dryRun) writeFileSync(releaseRsPath, nextReleaseRs, "utf8");
    updated.push(releaseRsRel);
  }

  // 2. src-tauri/src/tool_install/mod.rs
  const modRsRel = "src-tauri/src/tool_install/mod.rs";
  const modRsPath = path.join(root, modRsRel);
  const modRs = readFileSync(modRsPath, "utf8");
  const revRe = /^(pub const PUBLIC_DEVMAP_REV:\s*&str\s*=\s*")([0-9a-f]{40})(";)$/m;
  if (!revRe.test(modRs)) {
    throw new Error(`could not locate PUBLIC_DEVMAP_REV in ${modRsRel}`);
  }
  const nextModRs = modRs.replace(revRe, `$1${manifest.commit}$3`);
  if (nextModRs !== modRs) {
    if (!dryRun) writeFileSync(modRsPath, nextModRs, "utf8");
    updated.push(modRsRel);
  }

  // 3. src/lib/tools/devcouncilInstall.ts
  const installTsRel = "src/lib/tools/devcouncilInstall.ts";
  const installTsPath = path.join(root, installTsRel);
  const installTs = readFileSync(installTsPath, "utf8");
  let nextInstallTs = installTs;
  const tagConstRe = /^(export const PUBLIC_DEVMAP_RELEASE_TAG\s*=\s*")([^"]*)(";)$/m;
  const revConstRe = /^(export const PUBLIC_DEVMAP_REV\s*=\s*")([^"]*)(";)$/m;
  if (!tagConstRe.test(nextInstallTs) || !revConstRe.test(nextInstallTs)) {
    throw new Error(`could not locate PUBLIC_DEVMAP_RELEASE_TAG/PUBLIC_DEVMAP_REV in ${installTsRel}`);
  }
  nextInstallTs = nextInstallTs
    .replace(tagConstRe, `$1${manifest.tag}$3`)
    .replace(revConstRe, `$1${manifest.commit}$3`);
  if (nextInstallTs !== installTs) {
    if (!dryRun) writeFileSync(installTsPath, nextInstallTs, "utf8");
    updated.push(installTsRel);
  }

  // 4. src-tauri/vendored/VENDOR.json (when requested)
  if (updateVendorCommit) {
    const vendorRel = "src-tauri/vendored/VENDOR.json";
    const vendorPath = path.join(root, vendorRel);
    const vendor = JSON.parse(readFileSync(vendorPath, "utf8"));
    let vendorChanged = false;
    for (const crate of vendor.crates ?? []) {
      if (crate?.origin?.repo === "devcouncil" && crate.origin.commit !== manifest.commit) {
        crate.origin.commit = manifest.commit;
        vendorChanged = true;
      }
    }
    if (vendorChanged) {
      if (!dryRun) writeFileSync(vendorPath, `${JSON.stringify(vendor, null, 2)}\n`, "utf8");
      updated.push(vendorRel);
    }
  }

  return {
    tag: manifest.tag,
    commit: manifest.commit,
    storeSchema: manifest.schemas.devmap_store,
    localSchema,
    pinsCount: pins.length,
    dryRun,
    updated,
  };
}

/**
 * Fetch release-compat.json for a specific DevCouncil tag over HTTPS (never releases/latest).
 * @param {string} tag
 */
export async function fetchCompatManifest(tag) {
  if (!TAG_RE.test(tag)) {
    throw new Error(`refusing invalid DevCouncil release tag: ${JSON.stringify(tag)}`);
  }
  const url = `${DEVCOUNCIL_REPO}/releases/download/${tag}/release-compat.json`;
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) {
    throw new Error(`failed to fetch ${url}: HTTP ${res.status}`);
  }
  return await res.json();
}

function parseCliArgs(argv) {
  const opts = {
    root: DEFAULT_ROOT,
    tag: "",
    manifestPath: "",
    dryRun: false,
    updateVendorCommit: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    switch (arg) {
      case "--tag":
        opts.tag = argv[++i] ?? "";
        break;
      case "--manifest":
        opts.manifestPath = argv[++i] ?? "";
        break;
      case "--root":
        opts.root = path.resolve(argv[++i] ?? "");
        break;
      case "--dry-run":
        opts.dryRun = true;
        break;
      case "--update-vendor-commit":
        opts.updateVendorCommit = true;
        break;
      default:
        throw new Error(`unknown argument: ${arg}`);
    }
  }
  if (!opts.tag && !opts.manifestPath) {
    throw new Error("pass either --tag vX.Y.Z or --manifest /path/to/release-compat.json");
  }
  return opts;
}

async function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  const manifest = opts.manifestPath
    ? JSON.parse(readFileSync(opts.manifestPath, "utf8"))
    : await fetchCompatManifest(opts.tag);
  if (opts.tag) {
    const localSchema = readVendoredStoreSchema(opts.root);
    validateCompatManifest(manifest, localSchema, opts.tag);
  }
  const summary = applyPinSync({
    root: opts.root,
    manifest,
    dryRun: opts.dryRun,
    updateVendorCommit: opts.updateVendorCommit,
  });
  process.stdout.write(`${JSON.stringify(summary, null, 2)}\n`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    process.stderr.write(`sync-devcouncil-pin: ${err.message}\n`);
    process.exit(1);
  });
}
