#!/usr/bin/env node
/**
 * Sign updater installers (and optional delta patches) with `tauri signer sign`,
 * generate and sign `Waylode_<version>_update-meta.json`, and verify every
 * Minisign signature against `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).
 *
 * Channels are unified to `stable` and `labs` (never emitting `beta`, `preview`,
 * or `nightly` in new metadata).
 *
 * Exit codes: 0 every signature written & verified · 1 refused/failed · 2 bad args.
 */
import { spawnSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  expectedGpgSignatureNames,
  expectedStagedNames,
  platformAssets,
  signedInstallerNames,
  updateMetaName,
} from "./check-release-assets.mjs";
import { CHANNELS_WRITTEN, channelOf, parseReleaseVersion } from "./check-release-version.mjs";
import { notesFor, readTagAnnotation } from "./release-inputs.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const ED25519_SPKI = Buffer.from("302a300506032b6570032100", "hex");
const TRUSTED_PREFIX = "trusted comment: ";
const TAURI_CONF = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "src-tauri", "tauri.conf.json");

/** @typedef {{ keyId: Buffer, key: import("node:crypto").KeyObject }} MinisignPublicKey */

/** @param {string} text @param {string} what */
function strictBase64(text, what) {
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(text) || text.length % 4 !== 0) throw new Error(`${what} is not base64`);
  return Buffer.from(text, "base64");
}

/** @param {string} pubkey @returns {MinisignPublicKey} */
export function parseUpdaterPublicKey(pubkey) {
  const lines = strictBase64(pubkey.trim(), "updater public key").toString("utf8").split(/\r?\n/).filter(Boolean);
  const body = lines.find((line) => !line.startsWith("untrusted comment:"));
  const raw = body ? strictBase64(body, "updater public key body") : Buffer.alloc(0);
  if (raw.length !== 42 || raw.toString("latin1", 0, 2) !== "Ed") {
    throw new Error("updater public key is not a minisign Ed25519 key");
  }
  return {
    keyId: raw.subarray(2, 10),
    key: createPublicKey({ key: Buffer.concat([ED25519_SPKI, raw.subarray(10)]), format: "der", type: "spki" }),
  };
}

/** @param {string} [confPath] @returns {string} */
export function loadUpdaterPubkey(confPath = TAURI_CONF) {
  const conf = JSON.parse(readFileSync(confPath, "utf8"));
  const pubkey = conf?.plugins?.updater?.pubkey;
  if (typeof pubkey !== "string" || pubkey.trim() === "") {
    throw new Error("updater public key missing from tauri.conf.json");
  }
  return pubkey;
}

/**
 * Verifies one detached Minisign signature and its trusted comment bindings
 * (`file:<name>` and `version:<version>`).
 *
 * @param {{ file?: string, content?: Buffer, contentless?: boolean, name: string, version: string, sigText: string, publicKey: MinisignPublicKey }} input
 */
export function verifyUpdaterSignature({ file, content: given, contentless = false, name, version, sigText, publicKey }) {
  if (file === undefined && given === undefined && !contentless) {
    throw new Error(`verifying ${name}.sig needs the signed bytes (or contentless: true)`);
  }
  const lines = strictBase64(sigText.trim(), `${name}.sig`).toString("utf8").split(/\r?\n/);
  if (lines.length < 4 || !lines[0].startsWith("untrusted comment:") || !lines[2].startsWith(TRUSTED_PREFIX)) {
    throw new Error(`${name}.sig is not a minisign signature`);
  }
  const body = strictBase64(lines[1], `${name}.sig signature`);
  const global = strictBase64(lines[3], `${name}.sig global signature`);
  if (body.length !== 74 || global.length !== 64) throw new Error(`${name}.sig is not a minisign signature`);
  const algorithm = body.toString("latin1", 0, 2);
  if (algorithm !== "Ed" && algorithm !== "ED") throw new Error(`${name}.sig has an unknown algorithm ${JSON.stringify(algorithm)}`);
  if (!body.subarray(2, 10).equals(publicKey.keyId)) {
    throw new Error(`${name}.sig was made by a different key than the updater public key in tauri.conf.json`);
  }
  const trusted = lines[2].slice(TRUSTED_PREFIX.length);
  const fields = trusted.split(/\s+/);
  if (!fields.includes(`file:${name}`)) throw new Error(`${name}.sig trusted comment does not name file:${name}`);
  if (!fields.includes(`version:${version}`)) throw new Error(`${name}.sig trusted comment does not carry version:${version}`);
  const signature = body.subarray(10);
  if (file !== undefined || given !== undefined) {
    const content = given ?? readFileSync(/** @type {string} */ (file));
    const signed = algorithm === "ED" ? createHash("blake2b512").update(content).digest() : content;
    if (!verify(null, signed, publicKey.key, signature)) {
      throw new Error(`${name}.sig does not verify against the updater public key`);
    }
  }
  if (!verify(null, Buffer.concat([signature, Buffer.from(trusted, "utf8")]), publicKey.key, global)) {
    throw new Error(`${name}.sig trusted comment does not verify against the updater public key`);
  }
}

export const SIGN_TIMEOUT_MS = 120_000;
export const UPDATE_META_SCHEMA = 1;

/** @typedef {(file: string, version: string) => { status: number | null, stderr: string }} Signer */

/** @type {Signer} */
export function tauriSigner(file, version) {
  const result = spawnSync("bun", ["run", "tauri", "signer", "sign", "--app-version", version, file], {
    encoding: "utf8",
    timeout: SIGN_TIMEOUT_MS,
    stdio: ["ignore", "ignore", "pipe"],
    env: process.env,
  });
  return { status: result.error || result.signal ? null : result.status, stderr: (result.stderr ?? "").slice(0, 400) };
}

/** @param {string | Buffer} data */
const sha256 = (data) => createHash("sha256").update(data).digest("hex");

/**
 * Builds the signed `waylode.meta` payload with unified `stable`/`labs` channels.
 *
 * @param {{ version: string, notes: string, minSupported?: string | null, critical?: boolean, payloadSha256: (file: string) => string }} input
 */
export function buildUpdateMeta({ version, notes, minSupported = null, critical = false, payloadSha256 }) {
  const kind = channelOf(version);
  if (kind === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  /** @type {Record<string, { file: string, sha256: string }>} */
  const platforms = {};
  for (const [key, file] of Object.entries(platformAssets(version))) {
    platforms[key] = { file, sha256: payloadSha256(file) };
  }
  return {
    schema: UPDATE_META_SCHEMA,
    version,
    channels: [...CHANNELS_WRITTEN[kind]],
    min_supported: minSupported,
    critical,
    notes_sha256: sha256(notes),
    platforms,
  };
}

/** @param {ReturnType<typeof buildUpdateMeta>} meta */
export function serializeUpdateMeta(meta) {
  return `${JSON.stringify(meta, null, 2)}\n`;
}

/** @param {string} text @param {string} version */
export function validateUpdateMeta(text, version) {
  /** @type {Record<string, unknown>} */
  let meta;
  try {
    meta = JSON.parse(text);
  } catch {
    throw new Error("update metadata is not JSON");
  }
  const kind = channelOf(version);
  if (kind === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (meta.schema !== UPDATE_META_SCHEMA) throw new Error(`update metadata schema ${JSON.stringify(meta.schema)} is not ${UPDATE_META_SCHEMA}`);
  if (meta.version !== version) throw new Error(`update metadata is for ${JSON.stringify(meta.version)}, not ${version}`);
  if (JSON.stringify(meta.channels) !== JSON.stringify(CHANNELS_WRITTEN[kind])) {
    throw new Error(`update metadata channels ${JSON.stringify(meta.channels)} are not those of a ${kind} release`);
  }
  if (meta.min_supported !== null && (typeof meta.min_supported !== "string" || parseReleaseVersion(meta.min_supported) === null)) {
    throw new Error("update metadata min_supported is not a release version or null");
  }
  if (typeof meta.critical !== "boolean") throw new Error("update metadata critical is not a boolean");
  if (typeof meta.notes_sha256 !== "string" || !/^[0-9a-f]{64}$/.test(meta.notes_sha256)) {
    throw new Error("update metadata notes_sha256 is not a sha256");
  }
  const expected = platformAssets(version);
  const platforms = /** @type {Record<string, { file?: unknown, sha256?: unknown }>} */ (meta.platforms ?? {});
  if (JSON.stringify(Object.keys(platforms).sort()) !== JSON.stringify(Object.keys(expected).sort())) {
    throw new Error("update metadata platforms are not exactly this release's platform keys");
  }
  for (const [key, file] of Object.entries(expected)) {
    const entry = platforms[key];
    if (entry?.file !== file) throw new Error(`update metadata names ${JSON.stringify(entry?.file)} for ${key}, expected ${file}`);
    if (typeof entry.sha256 !== "string" || !/^[0-9a-f]{64}$/.test(entry.sha256)) {
      throw new Error(`update metadata sha256 of ${key} is malformed`);
    }
  }
  return meta;
}

/**
 * Signs every staged installer (plus any optional `.delta` / `.nsis.patch` files)
 * and writes & signs `Waylode_<version>_update-meta.json`.
 *
 * @param {{
 *   dir: string, version: string, pubkey?: string, notes: string, minSupported?: string | null, critical?: boolean,
 *   sign?: Signer, env?: Record<string, string | undefined>,
 * }} options
 */
export function signUpdaterAssets({ dir, version, pubkey, notes, minSupported = null, critical = false, sign = tauriSigner, env = process.env }) {
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (typeof pubkey !== "string" || pubkey.trim() === "") throw new Error("updater public key missing from tauri.conf.json");
  const publicKey = parseUpdaterPublicKey(pubkey);
  if (typeof notes !== "string" || notes === "") throw new Error("release notes are empty; the signed metadata hashes them");
  if (!env.TAURI_SIGNING_PRIVATE_KEY) throw new Error("TAURI_SIGNING_PRIVATE_KEY is not set; refusing to look signed without a key");
  if (!existsSync(dir) || !statSync(dir).isDirectory()) throw new Error(`${dir} is not a directory`);
  const present = new Set(readdirSync(dir));
  const stale = [...present].filter((name) => name.endsWith(".sig"));
  if (stale.length > 0) throw new Error(`${dir} already holds signatures (${stale.join(", ")}); refusing to overwrite`);

  const staged = expectedStagedNames(version);
  const allowedGpg = new Set(expectedGpgSignatureNames(version));
  const deltaFiles = [...present].filter((name) => name.endsWith(".delta") || name.endsWith(".nsis.patch"));
  const missing = staged.filter((name) => !present.has(name));
  if (missing.length > 0) throw new Error(`cannot sign: missing ${missing.join(", ")}`);
  const extra = [...present].filter(
    (name) => !staged.includes(name) && !allowedGpg.has(name) && !deltaFiles.includes(name),
  );
  if (extra.length > 0) throw new Error(`cannot sign: unexpected files ${extra.join(", ")}`);

  /** @param {string} name */
  const signAndVerify = (name) => {
    const file = path.join(dir, name);
    const result = sign(file, version);
    if (result.status !== 0) throw new Error(`signing ${name} failed (exit ${String(result.status)}): ${result.stderr.trim()}`);
    const sigFile = `${file}.sig`;
    if (!existsSync(sigFile)) throw new Error(`signing ${name} produced no ${name}.sig`);
    verifyUpdaterSignature({ file, name, version, sigText: readFileSync(sigFile, "utf8"), publicKey });
  };

  const toSign = [...signedInstallerNames(version), ...deltaFiles];
  for (const name of toSign) signAndVerify(name);

  const meta = buildUpdateMeta({
    version,
    notes,
    minSupported,
    critical,
    payloadSha256: (name) => sha256(readFileSync(path.join(dir, name))),
  });
  const metaName = updateMetaName(version);
  const metaPath = path.join(dir, metaName);
  writeFileSync(metaPath, serializeUpdateMeta(meta), "utf8");
  signAndVerify(metaName);

  return { signed: [...toSign, metaName], meta };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ dir?: string, version?: string, tag?: string, changelog: string, conf: string }} */
  const options = {
    changelog: path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "CHANGELOG.md"),
    conf: TAURI_CONF,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = argv[i + 1];
    if (!["--dir", "--version", "--tag", "--changelog", "--conf"].includes(arg)) {
      throw new Error(`unknown argument: ${arg}`);
    }
    if (value === undefined || value === "") throw new Error(`${arg} requires a value`);
    if (arg === "--dir") options.dir = path.resolve(value);
    else if (arg === "--version") options.version = value;
    else if (arg === "--tag") options.tag = value;
    else if (arg === "--changelog") options.changelog = path.resolve(value);
    else if (arg === "--conf") options.conf = path.resolve(value);
    i += 1;
  }
  if (!options.dir) throw new Error("--dir is required");
  if (!options.version) throw new Error("--version is required");
  if (!options.tag) throw new Error("--tag is required");
  return options;
}

export function usage() {
  return formatUsage({
    name: "sign-updater-assets",
    summary: "Sign updater installers, optional deltas, and Waylode_<v>_update-meta.json, then verify every signature.",
    flags: [
      { flag: "--dir <dir>", description: "directory containing staged installers" },
      { flag: "--version <version>", description: "release version" },
      { flag: "--tag <tag>", description: "release tag for annotation metadata" },
      { flag: "--changelog <file>", description: "CHANGELOG.md path" },
      { flag: "--conf <file>", description: "tauri.conf.json path" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 all signatures written & verified · 1 refused/failed · 2 bad arguments",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let options;
  try {
    options = parseArgs(argv);
  } catch (err) {
    console.error(`sign-updater-assets: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  try {
    const pubkey = loadUpdaterPubkey(options.conf);
    const annotation = readTagAnnotation(/** @type {string} */ (options.tag));
    const changelog = readFileSync(options.changelog, "utf8");
    const { notes } = notesFor({ version: /** @type {string} */ (options.version), changelog });
    const out = signUpdaterAssets({
      dir: /** @type {string} */ (options.dir),
      version: /** @type {string} */ (options.version),
      pubkey,
      notes,
      minSupported: annotation.minSupported,
      critical: annotation.critical,
    });
    console.log(`Signed and verified ${out.signed.length} updater artifacts for v${options.version}.`);
    return 0;
  } catch (err) {
    console.error(`sign-updater-assets: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
