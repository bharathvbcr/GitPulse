#!/usr/bin/env node
/**
 * Offline sync & validation tool for `waylode-dist-manifest.json`.
 *
 * Consumes Ed25519-signed `waylode-sidecar-manifest.json` files produced by
 * `DevCouncil/scripts/generate-sidecar-manifest.mjs` and
 * `Manvi/scripts/generate-sidecar-manifest.mjs`, verifies their signatures and
 * schema compatibility against the vendored `devmap-store` / `dc-store`
 * constants in `src-tauri/vendored/`, and writes the committed distribution
 * lockfile `waylode-dist-manifest.json`.
 *
 * Security invariants:
 * - Never consults `releases/latest` redirects or `.sha256` sidecar files.
 * - Requires HTTPS-only download URLs matching `/releases/download/<tag>/<asset_name>`.
 * - Enforces Ed25519 signature verification over the canonical v1 payload
 *   (including `workbench_schema`) before accepting any upstream manifest.
 * - Refuses schema-incompatible releases and Windows `manvi` entries.
 */
import crypto from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_OUT_PATH = path.join(REPO_ROOT, "waylode-dist-manifest.json");
const DEFAULT_DEVMAP_REPO = "https://github.com/bharathvbcr/DevCouncil";
const DEFAULT_MANVI_REPO = "https://github.com/bharathvbcr/Manvi";

/** SPKI DER prefix for a raw 32-byte Ed25519 public key (RFC 8410). */
const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

const ALLOWED_FORMATS = new Set(["tar.gz", "tar.xz", "zip", "raw"]);

/**
 * Parse an Ed25519 verifying key from SPKI PEM, base64 32-byte raw key, or
 * 64-char hex raw key.
 * @param {string} raw
 * @returns {crypto.KeyObject}
 */
export function parseVerifyingKey(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) {
    throw new Error("WAYLODE_RELEASE_MANIFEST_PUBLIC_KEY (--public-key) is empty");
  }
  if (trimmed.includes("BEGIN PUBLIC KEY")) {
    const key = crypto.createPublicKey({ key: trimmed, format: "pem", type: "spki" });
    if (key.asymmetricKeyType !== "ed25519") {
      throw new Error(
        `verifying key must be Ed25519 (got ${key.asymmetricKeyType ?? "unknown"})`,
      );
    }
    return key;
  }
  const rawBytes = /^[0-9a-fA-F]{64}$/.test(trimmed)
    ? Buffer.from(trimmed, "hex")
    : Buffer.from(trimmed, "base64");
  if (rawBytes.length !== 32) {
    throw new Error(`Ed25519 public key must be 32 bytes (got ${rawBytes.length})`);
  }
  return crypto.createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, rawBytes]),
    format: "der",
    type: "spki",
  });
}

/**
 * Parse one or more Ed25519 verifying keys from either:
 * - a labeled key list (`id=<base64-or-hex>,id2=<base64-or-hex>` or newline-separated,
 *   matching `WAYLODE_SIDECAR_VERIFYING_KEYS` in `src-tauri/build.rs`), OR
 * - a single SPKI PEM / 64-char hex / 32-byte base64 public key.
 * @param {string} raw
 * @returns {crypto.KeyObject[]}
 */
export function parseVerifyingKeys(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) {
    throw new Error("WAYLODE_SIDECAR_VERIFYING_KEYS / WAYLODE_RELEASE_MANIFEST_PUBLIC_KEY is empty");
  }
  if (trimmed.includes("PRIVATE KEY")) {
    throw new Error("refusing private key material; only Ed25519 public verifying keys are allowed");
  }
  if (trimmed.includes("BEGIN PUBLIC KEY")) {
    return [parseVerifyingKey(trimmed)];
  }
  // Detect labeled key list (`id=<key>`): note raw base64 may end with `=`, never `id=...`
  // where a non-empty label precedes `=` and is not the trailing padding character.
  const entries = [];
  for (const rawLine of trimmed.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    for (const part of line.split(",")) {
      const entry = part.trim();
      if (!entry) {
        throw new Error("WAYLODE_SIDECAR_VERIFYING_KEYS contains an empty entry");
      }
      entries.push(entry);
    }
  }
  const hasLabel = entries.some((entry) => {
    const eq = entry.indexOf("=");
    return eq > 0 && eq < entry.length - 1;
  });
  if (!hasLabel && entries.length === 1) {
    return [parseVerifyingKey(entries[0])];
  }
  const seenIds = new Set();
  const keys = [];
  for (const entry of entries) {
    const eq = entry.indexOf("=");
    if (eq <= 0 || eq === entry.length - 1) {
      throw new Error(`verifying key entry ${JSON.stringify(entry)} must be labeled as <id>=<base64-or-hex>`);
    }
    const id = entry.slice(0, eq).trim();
    const keyVal = entry.slice(eq + 1).trim();
    if (!/^[A-Za-z0-9._-]{1,64}$/.test(id)) {
      throw new Error(`invalid verifying key id ${JSON.stringify(id)}`);
    }
    if (seenIds.has(id)) {
      throw new Error(`duplicate verifying key id ${JSON.stringify(id)}`);
    }
    seenIds.add(id);
    keys.push(parseVerifyingKey(keyVal));
  }
  return keys;
}

/**
 * Byte-for-byte identical to DevCouncil & Manvi `canonicalSidecarManifestPayload`.
 * @param {{
 *   schema_version: number,
 *   tool: string,
 *   version: string,
 *   devmap_store_schema?: number | null,
 *   dc_store_schema?: number | null,
 *   workbench_schema?: number | null,
 *   assets: Array<{ target: string, asset_name: string, format: string, asset_url: string, sha256: string }>
 * }} manifest
 * @returns {Buffer}
 */
export function canonicalSidecarManifestPayload(manifest) {
  const cmpStr = (/** @type {string} */ a, /** @type {string} */ b) => (a < b ? -1 : a > b ? 1 : 0);
  const sorted = [...manifest.assets].sort(
    (a, b) => cmpStr(a.target, b.target) || cmpStr(a.asset_name, b.asset_name),
  );
  const opt = (/** @type {number | null | undefined} */ v) =>
    v === null || v === undefined ? "" : String(v);
  let out =
    `waylode-sidecar-manifest-v${manifest.schema_version}\n` +
    `tool=${manifest.tool.trim()}\n` +
    `version=${manifest.version.trim()}\n` +
    `devmap_store_schema=${opt(manifest.devmap_store_schema)}\n` +
    `dc_store_schema=${opt(manifest.dc_store_schema)}\n` +
    `workbench_schema=${opt(manifest.workbench_schema)}\n`;
  for (const entry of sorted) {
    out += `asset=${entry.target.trim()}|${entry.asset_name.trim()}|${entry.format.trim().toLowerCase()}|${entry.asset_url.trim()}|${entry.sha256.trim().toLowerCase()}\n`;
  }
  return Buffer.from(out, "utf8");
}

/**
 * @typedef {{
 *   target: string,
 *   asset_name: string,
 *   asset_url: string,
 *   format: string,
 *   sha256: string,
 * }} SidecarAsset
 *
 * @typedef {{
 *   version: string,
 *   devmap_store_schema?: number | null,
 *   dc_store_schema?: number | null,
 *   workbench_schema?: number | null,
 *   assets: SidecarAsset[],
 * }} SidecarReleasePin
 *
 * @typedef {{
 *   schema_version: number,
 *   tool: string,
 *   version: string,
 *   devmap_store_schema?: number | null,
 *   dc_store_schema?: number | null,
 *   workbench_schema?: number | null,
 *   assets: SidecarAsset[],
 *   signature?: string,
 * }} SignedUpstreamManifest
 *
 * @typedef {{
 *   schema_version: number,
 *   expected_schemas?: {
 *     devmap_store_schema: number,
 *     dc_store_schema: number,
 *     workbench_schema: number,
 *   },
 *   sidecars: {
 *     devmap?: SidecarReleasePin,
 *     manvi?: SidecarReleasePin,
 *   },
 * }} DistManifest
 *
 * @typedef {{
 *   min_devmap_store_schema: number,
 *   devmap_store_schema: number,
 *   dc_store_schema: number,
 *   workbench_schema: number,
 * }} VendoredSchemas
 */

/**
 * @param {string} filePath
 * @param {string} constName
 * @returns {number}
 */
function readRustIntConst(filePath, constName) {
  const src = readFileSync(filePath, "utf8");
  const re = new RegExp(`^\\s*pub const ${constName}\\s*:[^=]+=\\s*(\\d+)\\s*;`, "m");
  const match = src.match(re);
  if (!match) {
    throw new Error(`missing pub const ${constName} in ${filePath}`);
  }
  return Number(match[1]);
}

/**
 * Read vendored schema bounds from `src-tauri/vendored/`.
 * @param {string} [repoRoot]
 */
export function readVendoredSchemas(repoRoot = REPO_ROOT) {
  const devmapSchemaFile = path.join(repoRoot, "src-tauri", "vendored", "devmap-store", "src", "schema.rs");
  const dcStoreLibFile = path.join(repoRoot, "src-tauri", "vendored", "dc-store", "src", "lib.rs");
  const workbenchModFile = path.join(repoRoot, "src-tauri", "vendored", "dc-store", "src", "workbench", "mod.rs");
  return {
    min_devmap_store_schema: readRustIntConst(devmapSchemaFile, "MIN_READER_SCHEMA_VERSION"),
    devmap_store_schema: readRustIntConst(devmapSchemaFile, "CURRENT_SCHEMA_VERSION"),
    dc_store_schema: readRustIntConst(dcStoreLibFile, "SCHEMA_VERSION"),
    workbench_schema: readRustIntConst(workbenchModFile, "WORKBENCH_SCHEMA"),
  };
}

/**
 * @param {unknown} tag
 * @param {string} label
 */
function assertValidSemverTag(tag, label) {
  if (typeof tag !== "string" || !/^v\d+\.\d+\.\d+$/.test(tag)) {
    throw new Error(`${label} must be vMAJOR.MINOR.PATCH, got ${JSON.stringify(tag)}`);
  }
}

/**
 * @param {string} tool
 * @param {string} version
 * @param {unknown} asset
 * @param {string} label
 * @returns {SidecarAsset}
 */
function validateAssetEntry(tool, version, asset, label) {
  if (!asset || typeof asset !== "object") {
    throw new Error(`${label} must be an object`);
  }
  const { target, asset_name, asset_url, format, sha256 } = /** @type {Record<string, unknown>} */ (asset);
  if (typeof target !== "string" || !target.trim()) {
    throw new Error(`${label}.target must be a non-empty string`);
  }
  if (tool === "manvi" && target.includes("windows")) {
    throw new Error(`${label}: Windows manvi prebuilts are excluded (syscall::O_NOFOLLOW is Unix-only)`);
  }
  if (
    typeof asset_name !== "string" ||
    !asset_name.trim() ||
    asset_name.includes("/") ||
    asset_name.includes("\\") ||
    asset_name.includes("..")
  ) {
    throw new Error(`${label}.asset_name is invalid: ${JSON.stringify(asset_name)}`);
  }
  const expectedSuffix = `/releases/download/${version}/${asset_name}`;
  if (
    typeof asset_url !== "string" ||
    !asset_url.startsWith("https://") ||
    /[\s\x00-\x1f\x7f]/.test(asset_url) ||
    asset_url.includes("/releases/latest") ||
    asset_url.endsWith(".sha256") ||
    !asset_url.endsWith(expectedSuffix)
  ) {
    throw new Error(`${label}.asset_url is invalid: ${JSON.stringify(asset_url)}`);
  }
  const normFormat = typeof format === "string" ? format.trim().toLowerCase() : "";
  if (!ALLOWED_FORMATS.has(normFormat)) {
    throw new Error(`${label}.format must be one of tar.gz, tar.xz, zip, raw (got ${JSON.stringify(format)})`);
  }
  if (typeof sha256 !== "string" || !/^[0-9a-fA-F]{64}$/.test(sha256)) {
    throw new Error(`${label}.sha256 must be 64 hex chars (got ${JSON.stringify(sha256)})`);
  }
  return {
    target: target.trim(),
    asset_name: asset_name.trim(),
    asset_url: asset_url.trim(),
    format: normFormat,
    sha256: sha256.trim().toLowerCase(),
  };
}

/**
 * @param {string} tool
 * @param {Partial<SidecarReleasePin>} entry
 * @param {VendoredSchemas} vendored
 * @param {string} label
 */
function validateSidecarSchemas(tool, entry, vendored, label) {
  const { min_devmap_store_schema, devmap_store_schema, dc_store_schema, workbench_schema } = vendored;

  if (tool === "devmap") {
    const schema = entry.devmap_store_schema;
    if (typeof schema !== "number" || !Number.isSafeInteger(schema)) {
      throw new Error(`${label}.devmap_store_schema is required`);
    }
    if (schema < min_devmap_store_schema || schema > devmap_store_schema) {
      throw new Error(
        `${label}.devmap_store_schema (${schema}) outside vendored bounds [${min_devmap_store_schema}..=${devmap_store_schema}]`,
      );
    }
  } else if (entry.devmap_store_schema !== null && entry.devmap_store_schema !== undefined) {
    if (
      !Number.isSafeInteger(entry.devmap_store_schema) ||
      entry.devmap_store_schema < min_devmap_store_schema ||
      entry.devmap_store_schema > devmap_store_schema
    ) {
      throw new Error(
        `${label}.devmap_store_schema (${entry.devmap_store_schema}) outside vendored bounds [${min_devmap_store_schema}..=${devmap_store_schema}]`,
      );
    }
  }

  if (tool === "manvi") {
    if (entry.dc_store_schema !== dc_store_schema) {
      throw new Error(
        `${label}.dc_store_schema (${entry.dc_store_schema}) != vendored dc_store::SCHEMA_VERSION (${dc_store_schema})`,
      );
    }
    if (entry.workbench_schema !== workbench_schema) {
      throw new Error(
        `${label}.workbench_schema (${entry.workbench_schema}) != vendored dc_store::workbench::WORKBENCH_SCHEMA (${workbench_schema})`,
      );
    }
  } else {
    if (entry.dc_store_schema !== null && entry.dc_store_schema !== undefined && entry.dc_store_schema !== dc_store_schema) {
      throw new Error(
        `${label}.dc_store_schema (${entry.dc_store_schema}) != vendored dc_store::SCHEMA_VERSION (${dc_store_schema})`,
      );
    }
    if (entry.workbench_schema !== null && entry.workbench_schema !== undefined && entry.workbench_schema !== workbench_schema) {
      throw new Error(
        `${label}.workbench_schema (${entry.workbench_schema}) != vendored dc_store::workbench::WORKBENCH_SCHEMA (${workbench_schema})`,
      );
    }
  }
}

/**
 * Verify a signed upstream `waylode-sidecar-manifest.json` offline and convert
 * it into a normalized lockfile sidecar entry.
 * @param {SignedUpstreamManifest} signedManifest
 * @param {{ expectedTool: "devmap" | "manvi", publicKeyRaw: string, vendored?: VendoredSchemas }} opts
 * @returns {SidecarReleasePin}
 */
export function verifyAndConvertSignedManifest(signedManifest, opts) {
  const { expectedTool, publicKeyRaw, vendored = readVendoredSchemas() } = opts;
  if (!signedManifest || typeof signedManifest !== "object") {
    throw new Error(`signed ${expectedTool} manifest must be a JSON object`);
  }
  if (signedManifest.schema_version !== 1) {
    throw new Error(
      `unsupported upstream manifest schema_version ${JSON.stringify(signedManifest.schema_version)} (expected 1)`,
    );
  }
  if (signedManifest.tool !== expectedTool) {
    throw new Error(
      `upstream manifest tool mismatch: expected ${expectedTool}, got ${JSON.stringify(signedManifest.tool)}`,
    );
  }
  assertValidSemverTag(signedManifest.version, `${expectedTool}.version`);
  if (!Array.isArray(signedManifest.assets) || signedManifest.assets.length === 0) {
    throw new Error(`upstream ${expectedTool} manifest must include at least one asset`);
  }
  if (typeof signedManifest.signature !== "string" || !signedManifest.signature.trim()) {
    throw new Error(`upstream ${expectedTool} manifest is missing Ed25519 signature`);
  }

  const publicKeys = parseVerifyingKeys(publicKeyRaw);
  const sigBytes = Buffer.from(signedManifest.signature.trim(), "base64");
  if (sigBytes.length !== 64) {
    throw new Error(`upstream ${expectedTool} manifest signature must decode to 64 bytes (got ${sigBytes.length})`);
  }
  const payload = canonicalSidecarManifestPayload(signedManifest);
  if (!publicKeys.some((publicKey) => crypto.verify(null, payload, publicKey, sigBytes))) {
    throw new Error(`Ed25519 signature verification failed for ${expectedTool} ${signedManifest.version}`);
  }

  validateSidecarSchemas(expectedTool, signedManifest, vendored, `upstream.${expectedTool}`);

  const seenTargets = new Set();
  const normalizedAssets = signedManifest.assets.map((asset, idx) => {
    const clean = validateAssetEntry(expectedTool, signedManifest.version, asset, `upstream.${expectedTool}.assets[${idx}]`);
    if (seenTargets.has(clean.target)) {
      throw new Error(`duplicate target ${clean.target} in upstream ${expectedTool} manifest`);
    }
    seenTargets.add(clean.target);
    return clean;
  });

  normalizedAssets.sort((a, b) => (a.target < b.target ? -1 : a.target > b.target ? 1 : 0));

  return {
    version: signedManifest.version,
    devmap_store_schema: signedManifest.devmap_store_schema ?? null,
    dc_store_schema: signedManifest.dc_store_schema ?? null,
    workbench_schema: signedManifest.workbench_schema ?? null,
    assets: normalizedAssets,
  };
}

/**
 * Validate an existing `waylode-dist-manifest.json` object against vendored
 * schema bounds and URL/digest invariants.
 * @param {DistManifest} distManifest
 * @param {VendoredSchemas} [vendored]
 */
export function validateDistManifest(distManifest, vendored = readVendoredSchemas()) {
  if (!distManifest || typeof distManifest !== "object") {
    throw new Error("waylode-dist-manifest.json must be a JSON object");
  }
  if (distManifest.schema_version !== 1) {
    throw new Error(
      `waylode-dist-manifest.json: unsupported schema_version ${JSON.stringify(distManifest.schema_version)} (expected 1)`,
    );
  }
  if (distManifest.expected_schemas) {
    const exp = distManifest.expected_schemas;
    if (exp.devmap_store_schema !== vendored.devmap_store_schema) {
      throw new Error(
        `expected_schemas.devmap_store_schema (${exp.devmap_store_schema}) != vendored (${vendored.devmap_store_schema})`,
      );
    }
    if (exp.dc_store_schema !== vendored.dc_store_schema) {
      throw new Error(
        `expected_schemas.dc_store_schema (${exp.dc_store_schema}) != vendored (${vendored.dc_store_schema})`,
      );
    }
    if (exp.workbench_schema !== vendored.workbench_schema) {
      throw new Error(
        `expected_schemas.workbench_schema (${exp.workbench_schema}) != vendored (${vendored.workbench_schema})`,
      );
    }
  }
  if (!distManifest.sidecars || typeof distManifest.sidecars !== "object" || Array.isArray(distManifest.sidecars)) {
    throw new Error("waylode-dist-manifest.json: sidecars must be an object");
  }
  for (const [tool, entry] of Object.entries(distManifest.sidecars)) {
    if (tool !== "devmap" && tool !== "manvi") {
      throw new Error(`waylode-dist-manifest.json: unsupported sidecar tool ${JSON.stringify(tool)}`);
    }
    const label = `sidecars.${tool}`;
    assertValidSemverTag(entry?.version, `${label}.version`);
    validateSidecarSchemas(tool, entry, vendored, label);
    if (!Array.isArray(entry.assets) || entry.assets.length === 0) {
      throw new Error(`${label}.assets must be a non-empty array`);
    }
    const seen = new Set();
    for (let i = 0; i < entry.assets.length; i++) {
      const clean = validateAssetEntry(tool, entry.version, entry.assets[i], `${label}.assets[${i}]`);
      if (seen.has(clean.target)) {
        throw new Error(`duplicate target ${clean.target} in ${label}`);
      }
      seen.add(clean.target);
    }
  }
}

/**
 * Build a complete `waylode-dist-manifest.json` object from verified upstream
 * manifests (preserving existing entries for tools not being updated if `base`
 * is provided).
 * @param {{
 *   devmapSigned?: SignedUpstreamManifest | null,
 *   manviSigned?: SignedUpstreamManifest | null,
 *   publicKeyRaw: string,
 *   base?: DistManifest | null,
 *   vendored?: VendoredSchemas,
 * }} params
 * @returns {DistManifest}
 */
export function buildDistManifest({ devmapSigned, manviSigned, publicKeyRaw, base, vendored = readVendoredSchemas() }) {
  /** @type {{ devmap?: SidecarReleasePin, manvi?: SidecarReleasePin }} */
  const sidecars = {};
  if (base?.sidecars?.devmap) sidecars.devmap = base.sidecars.devmap;
  if (base?.sidecars?.manvi) sidecars.manvi = base.sidecars.manvi;

  if (devmapSigned) {
    sidecars.devmap = verifyAndConvertSignedManifest(devmapSigned, {
      expectedTool: "devmap",
      publicKeyRaw,
      vendored,
    });
  }
  if (manviSigned) {
    sidecars.manvi = verifyAndConvertSignedManifest(manviSigned, {
      expectedTool: "manvi",
      publicKeyRaw,
      vendored,
    });
  }

  const dist = {
    schema_version: 1,
    expected_schemas: {
      devmap_store_schema: vendored.devmap_store_schema,
      dc_store_schema: vendored.dc_store_schema,
      workbench_schema: vendored.workbench_schema,
    },
    sidecars,
  };
  validateDistManifest(dist, vendored);
  return dist;
}

/**
 * @param {string} url
 */
async function fetchHttpsJson(url) {
  if (!url.startsWith("https://") || url.includes("/releases/latest")) {
    throw new Error(`refusing non-pinned or non-HTTPS manifest URL: ${url}`);
  }
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) {
    throw new Error(`failed to fetch ${url}: HTTP ${res.status}`);
  }
  if (!res.url.startsWith("https://")) {
    throw new Error(`refusing non-HTTPS redirect target: ${res.url}`);
  }
  return res.json();
}

/**
 * @param {string[]} argv
 */
function parseCliArgs(argv) {
  const opts = {
    check: false,
    outPath: DEFAULT_OUT_PATH,
    publicKey: process.env.WAYLODE_SIDECAR_VERIFYING_KEYS || process.env.WAYLODE_RELEASE_MANIFEST_PUBLIC_KEY || "",
    devmapManifestPath: "",
    manviManifestPath: "",
    devmapTag: "",
    manviTag: "",
    devmapRepo: DEFAULT_DEVMAP_REPO,
    manviRepo: DEFAULT_MANVI_REPO,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--check") opts.check = true;
    else if (arg === "--out" && argv[i + 1]) opts.outPath = path.resolve(argv[++i]);
    else if ((arg === "--public-key" || arg === "--verifying-keys") && argv[i + 1]) opts.publicKey = argv[++i];
    else if (arg === "--devmap-manifest" && argv[i + 1]) opts.devmapManifestPath = path.resolve(argv[++i]);
    else if (arg === "--manvi-manifest" && argv[i + 1]) opts.manviManifestPath = path.resolve(argv[++i]);
    else if (arg === "--devmap-tag" && argv[i + 1]) opts.devmapTag = argv[++i];
    else if (arg === "--manvi-tag" && argv[i + 1]) opts.manviTag = argv[++i];
    else if (arg === "--devmap-repo" && argv[i + 1]) opts.devmapRepo = argv[++i];
    else if (arg === "--manvi-repo" && argv[i + 1]) opts.manviRepo = argv[++i];
    else if (arg === "--help" || arg === "-h") {
      console.log(
        [
          "Usage: node scripts/sync-sidecar-manifest.mjs [options]",
          "  --check                     Validate committed waylode-dist-manifest.json against vendored schemas",
          "  --devmap-manifest FILE      Path to signed DevCouncil waylode-sidecar-manifest.json",
          "  --manvi-manifest FILE       Path to signed Manvi waylode-sidecar-manifest.json",
          "  --devmap-tag vX.Y.Z         Fetch signed DevCouncil manifest for an exact release tag over HTTPS",
          "  --manvi-tag vX.Y.Z          Fetch signed Manvi manifest for an exact release tag over HTTPS",
          "  --public-key KEY            Ed25519 verifying key(s) (labeled id=key list, SPKI PEM, 32-byte base64, or 64-hex); defaults to $WAYLODE_SIDECAR_VERIFYING_KEYS or $WAYLODE_RELEASE_MANIFEST_PUBLIC_KEY",
          "  --verifying-keys LIST       Alias for --public-key accepting WAYLODE_SIDECAR_VERIFYING_KEYS format",
          "  --out FILE                  Output lockfile path (default: waylode-dist-manifest.json)",
        ].join("\n"),
      );
      process.exit(0);
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return opts;
}

async function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  const vendored = readVendoredSchemas();

  if (opts.check) {
    const existing = JSON.parse(readFileSync(opts.outPath, "utf8"));
    validateDistManifest(existing, vendored);
    console.log(
      `OK: ${path.relative(REPO_ROOT, opts.outPath)} valid (devmap_store=${vendored.devmap_store_schema}, dc_store=${vendored.dc_store_schema}, workbench=${vendored.workbench_schema}, sidecars=${Object.keys(existing.sidecars).join(",") || "none"})`,
    );
    return;
  }

  let devmapSigned = null;
  let manviSigned = null;
  if (opts.devmapManifestPath) {
    devmapSigned = JSON.parse(readFileSync(opts.devmapManifestPath, "utf8"));
  } else if (opts.devmapTag) {
    assertValidSemverTag(opts.devmapTag, "--devmap-tag");
    const url = `${opts.devmapRepo.replace(/\/+$/, "")}/releases/download/${opts.devmapTag}/waylode-sidecar-manifest.json`;
    devmapSigned = await fetchHttpsJson(url);
  }
  if (opts.manviManifestPath) {
    manviSigned = JSON.parse(readFileSync(opts.manviManifestPath, "utf8"));
  } else if (opts.manviTag) {
    assertValidSemverTag(opts.manviTag, "--manvi-tag");
    const url = `${opts.manviRepo.replace(/\/+$/, "")}/releases/download/${opts.manviTag}/waylode-sidecar-manifest.json`;
    manviSigned = await fetchHttpsJson(url);
  }

  if (!devmapSigned && !manviSigned) {
    throw new Error("provide at least one of --devmap-manifest, --manvi-manifest, --devmap-tag, --manvi-tag, or --check");
  }

  let base = null;
  try {
    base = JSON.parse(readFileSync(opts.outPath, "utf8"));
  } catch {
    base = null;
  }

  const dist = buildDistManifest({
    devmapSigned,
    manviSigned,
    publicKeyRaw: opts.publicKey,
    base,
    vendored,
  });
  writeFileSync(opts.outPath, `${JSON.stringify(dist, null, 2)}\n`, "utf8");
  console.log(`Wrote verified distribution lockfile to ${opts.outPath}`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}
