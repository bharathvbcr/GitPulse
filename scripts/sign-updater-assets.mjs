#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Sign the installers the updater applies, with `tauri signer sign`.
 *
 * The release matrix builds with no secret in reach, so its installers carry no
 * signature. This runs in release.yml's and nightly.yml's `sign` job, the only
 * job that holds TAURI_SIGNING_PRIVATE_KEY (and its password), over the staged
 * installers: it writes `<installer>.sig` beside each one named by
 * signedInstallerNames (scripts/check-release-assets.mjs). Each signature is
 * bound to the release version (`--app-version`), which sits in the signed
 * trusted comment, so an updater that requires a signed version rejects a
 * manifest pairing another version with this payload.
 *
 * The key reaches the CLI through the environment only, never argv. A missing
 * installer, a stale signature, or a CLI that writes nothing fails the run: an
 * installer without its signature is a release the updater cannot use, and it
 * must not look signed.
 *
 * Every signature is then VERIFIED here, with node:crypto only, against the
 * public key in src-tauri/tauri.conf.json (plugins.updater.pubkey): the secret
 * and the key every install trusts are otherwise unrelated, and a mismatch
 * would publish a release no installed app accepts. The trusted comment must
 * carry `file:<asset name>` and `version:<version>`. Without a pubkey in the
 * config the run fails ("updater public key missing from tauri.conf.json").
 *
 * Minisign format (checked against jedisct1/rust-minisign-verify, which the
 * updater uses): the .sig is base64 of a four-line box; line 2 is base64 of
 * algorithm (2 bytes: "Ed" = Ed25519 over the file, "ED" = Ed25519 over the
 * BLAKE2b-512 of the file) + key id (8) + signature (64); line 3 is
 * "trusted comment: <text>"; line 4 is base64 of the 64-byte global signature
 * over signature || trusted comment. The public key is base64 of a two-line
 * file whose second line is base64 of "Ed" + key id (8) + Ed25519 key (32).
 *
 * Exit codes: 0 every signature written · 1 refused or failed · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { writeFileSync } from "node:fs";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expectedGpgSignatureNames, expectedSignatureNames, expectedSigningStageNames, platformAssets, signedInstallerNames, updateMetaName } from "./check-release-assets.mjs";
import { CHANNELS_WRITTEN, channelOf, parseReleaseVersion, tagForVersion } from "./check-release-version.mjs";
import { notesFor, readTagAnnotation } from "./release-inputs.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

/** DER prefix of an Ed25519 SubjectPublicKeyInfo; the 32 key bytes follow. */
const ED25519_SPKI = Buffer.from("302a300506032b6570032100", "hex");
const TRUSTED_PREFIX = "trusted comment: ";
const TAURI_CONF = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "src-tauri", "tauri.conf.json");

/**
 * @typedef {{ keyId: Buffer, key: import("node:crypto").KeyObject }} MinisignPublicKey
 */

/** @param {string} text @param {string} what */
export function strictBase64(text, what) {
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(text) || text.length % 4 !== 0) throw new Error(`${what} is not base64`);
  return Buffer.from(text, "base64");
}

/**
 * The public key as tauri.conf.json carries it (base64 of a minisign key file).
 *
 * @param {string} pubkey
 * @returns {MinisignPublicKey}
 */
export function parseUpdaterPublicKey(pubkey) {
  const lines = strictBase64(pubkey.trim(), "updater public key").toString("utf8").split(/\r?\n/).filter(Boolean);
  const body = lines.find((line) => !line.startsWith("untrusted comment:"));
  const raw = body ? strictBase64(body, "updater public key body") : Buffer.alloc(0);
  if (raw.length !== 42 || raw.toString("latin1", 0, 2) !== "Ed") throw new Error("updater public key is not a minisign Ed25519 key");
  return { keyId: raw.subarray(2, 10), key: createPublicKey({ key: Buffer.concat([ED25519_SPKI, raw.subarray(10)]), format: "der", type: "spki" }) };
}

/**
 * The updater public key of src-tauri/tauri.conf.json, loud when it is absent.
 *
 * @param {string} [confPath]
 * @returns {string}
 */
export function loadUpdaterPubkey(confPath = TAURI_CONF) {
  const conf = JSON.parse(readFileSync(confPath, "utf8"));
  const pubkey = conf?.plugins?.updater?.pubkey;
  if (typeof pubkey !== "string" || pubkey.trim() === "") throw new Error("updater public key missing from tauri.conf.json");
  return pubkey;
}

/**
 * Verifies one detached signature and the identity it claims: the key id, the
 * trusted comment's `file:<name>` and `version:<version>`, the global
 * signature (which covers the signature bytes AND the trusted comment), and,
 * when the signed bytes are given (`file` or `content`), the signature over
 * them. `contentless: true` is the explicit opt-out for a caller that cannot
 * fetch the installer: the signature box is then authenticated, not the bytes,
 * and the caller must say so. With neither, the call is refused.
 *
 * @param {{ file?: string, content?: Buffer, contentless?: boolean, name: string, version: string, sigText: string, publicKey: MinisignPublicKey }} input
 */
export function verifyUpdaterSignature({ file, content: given, contentless = false, name, version, sigText, publicKey }) {
  if (file === undefined && given === undefined && !contentless) throw new Error(`verifying ${name}.sig needs the signed bytes (or contentless: true)`);
  const lines = strictBase64(sigText.trim(), `${name}.sig`).toString("utf8").split(/\r?\n/);
  if (lines.length < 4 || !lines[0].startsWith("untrusted comment:") || !lines[2].startsWith(TRUSTED_PREFIX)) throw new Error(`${name}.sig is not a minisign signature`);
  const body = strictBase64(lines[1], `${name}.sig signature`);
  const global = strictBase64(lines[3], `${name}.sig global signature`);
  if (body.length !== 74 || global.length !== 64) throw new Error(`${name}.sig is not a minisign signature`);
  const algorithm = body.toString("latin1", 0, 2);
  if (algorithm !== "Ed" && algorithm !== "ED") throw new Error(`${name}.sig has an unknown algorithm ${JSON.stringify(algorithm)}`);
  if (!body.subarray(2, 10).equals(publicKey.keyId)) throw new Error(`${name}.sig was made by a different key than the updater public key in tauri.conf.json`);
  const trusted = lines[2].slice(TRUSTED_PREFIX.length);
  const fields = trusted.split("\t");
  if (!fields.includes(`file:${name}`)) throw new Error(`${name}.sig trusted comment does not name file:${name}`);
  if (!fields.includes(`version:${version}`)) throw new Error(`${name}.sig trusted comment does not carry version:${version}`);
  const signature = body.subarray(10);
  if (file !== undefined || given !== undefined) {
    const content = given ?? readFileSync(/** @type {string} */ (file));
    const signed = algorithm === "ED" ? createHash("blake2b512").update(content).digest() : content;
    if (!verify(null, signed, publicKey.key, signature)) throw new Error(`${name}.sig does not verify against the updater public key`);
  }
  if (!verify(null, Buffer.concat([signature, Buffer.from(trusted, "utf8")]), publicKey.key, global)) throw new Error(`${name}.sig trusted comment does not verify against the updater public key`);
}

/** A CLI call is killed after this long; signing a 100 MB installer takes seconds. */
export const SIGN_TIMEOUT_MS = 120_000;

/**
 * @typedef {(file: string, version: string) => { status: number | null, stderr: string }} Signer
 */

/**
 * The real signer: the repository's pinned Tauri CLI, key from the environment.
 *
 * @type {Signer}
 */
export function tauriSigner(file, version) {
  const result = spawnSync("bun", ["run", "tauri", "signer", "sign", "--app-version", version, file], {
    encoding: "utf8", timeout: SIGN_TIMEOUT_MS, stdio: ["ignore", "ignore", "pipe"], env: process.env,
  });
  return { status: result.error || result.signal ? null : result.status, stderr: (result.stderr ?? "").slice(0, 400) };
}

export const UPDATE_META_SCHEMA = 1;

/** Default public release repository whose release pages signed metadata names. */
export const DEFAULT_RELEASE_REPO = "bharathvbcr/WayLode";
/** Exact allowlist of repositories permitted to publish releases and channel manifests. */
export const ALLOWED_RELEASE_REPOS = Object.freeze([
  "bharathvbcr/WayLode",
  "bharathvbcr/waylode-releases",
  "bharathvbcr/WayLode-labs",
]);

/**
 * Returns the canonical HTTPS GitHub release-tag notes URL for `version` on an
 * allowlisted repository.
 *
 * @param {string} version
 * @param {string} [repo]
 * @returns {string}
 */
export function releaseNotesUrl(version, repo = DEFAULT_RELEASE_REPO) {
  if (typeof repo !== "string" || !ALLOWED_RELEASE_REPOS.includes(repo)) {
    throw new Error(`release repo ${JSON.stringify(repo)} is not in allowlist (${ALLOWED_RELEASE_REPOS.join(", ")})`);
  }
  const tag = tagForVersion(version);
  if (tag === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  return `https://github.com/${repo}/releases/tag/${tag}`;
}

/**
 * Validates that `notesUrl` matches an allowlisted repository's exact
 * `/releases/tag/<tag>` URL for `version`.
 *
 * @param {unknown} notesUrl
 * @param {string} version
 * @param {string} [repo]
 * @returns {string}
 */
export function validateReleaseNotesUrl(notesUrl, version, repo) {
  if (typeof notesUrl !== "string") throw new Error("update metadata notes_url is not a string");
  const tag = tagForVersion(version);
  if (tag === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (repo !== undefined) {
    const expected = releaseNotesUrl(version, repo);
    if (notesUrl !== expected) {
      throw new Error(`update metadata notes_url ${JSON.stringify(notesUrl)} does not match ${JSON.stringify(expected)}`);
    }
    return notesUrl;
  }
  const allowed = ALLOWED_RELEASE_REPOS.map((r) => `https://github.com/${r}/releases/tag/${tag}`);
  if (!allowed.includes(notesUrl)) {
    throw new Error(`update metadata notes_url ${JSON.stringify(notesUrl)} is not an allowlisted release tag URL for ${version}`);
  }
  return notesUrl;
}

/**
 * @typedef {{
 *   schema: 1, version: string, edition?: unknown, channels: string[], min_supported: string | null, critical: boolean,
 *   notes_sha256: string, notes_url?: string, platforms: Record<string, { file: string, sha256: string }>,
 * }} UpdateMeta
 */

/** @param {string} text */
const sha256 = (text) => createHash("sha256").update(text, "utf8").digest("hex");

/**
 * The update metadata a release signs: what it is, which channels may offer
 * it, the hash of each platform payload and of the notes text, and the bound
 * release notes URL.
 *
 * @param {{ version: string, notes: string, minSupported?: string | null, critical?: boolean, repo?: string, notesUrl?: string, payloadSha256: (file: string) => string }} input
 * @returns {UpdateMeta}
 */
export function buildUpdateMeta({ version, notes, minSupported = null, critical = false, repo = DEFAULT_RELEASE_REPO, notesUrl, payloadSha256 }) {
  const kind = channelOf(version);
  if (kind === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  const resolvedNotesUrl = validateReleaseNotesUrl(
    notesUrl ?? releaseNotesUrl(version, repo),
    version,
    notesUrl === undefined ? repo : undefined,
  );
  /** @type {UpdateMeta["platforms"]} */
  const platforms = {};
  for (const [key, file] of Object.entries(platformAssets(version))) platforms[key] = { file, sha256: payloadSha256(file) };
  return {
    schema: UPDATE_META_SCHEMA, version, channels: [...CHANNELS_WRITTEN[kind]], min_supported: kind === "nightly" ? null : minSupported,
    critical: kind === "nightly" ? false : critical, notes_sha256: sha256(notes), notes_url: resolvedNotesUrl, platforms,
  };
}

/** @param {UpdateMeta} meta */
export function serializeUpdateMeta(meta) {
  return `${JSON.stringify(meta, null, 2)}\n`;
}

/**
 * Parses signed update metadata bytes and checks every field against the
 * version it must describe. Never trusts a field it has not checked.
 *
 * @param {string} text
 * @param {string} version
 * @param {{ repo?: string }} [options]
 * @returns {UpdateMeta}
 */
export function validateUpdateMeta(text, version, options = {}) {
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
  if (JSON.stringify(meta.channels) !== JSON.stringify(CHANNELS_WRITTEN[kind])) throw new Error(`update metadata channels ${JSON.stringify(meta.channels)} are not those of a ${kind} release`);
  if (meta.min_supported !== null && (typeof meta.min_supported !== "string" || parseReleaseVersion(meta.min_supported) === null)) throw new Error("update metadata min_supported is not a release version or null");
  if (typeof meta.critical !== "boolean") throw new Error("update metadata critical is not a boolean");
  if (typeof meta.notes_sha256 !== "string" || !/^[0-9a-f]{64}$/.test(meta.notes_sha256)) throw new Error("update metadata notes_sha256 is not a sha256");
  if (meta.notes_url !== undefined) validateReleaseNotesUrl(meta.notes_url, version, options.repo);
  const expected = platformAssets(version);
  const platforms = /** @type {Record<string, { file?: unknown, sha256?: unknown }>} */ (meta.platforms ?? {});
  if (JSON.stringify(Object.keys(platforms).sort()) !== JSON.stringify(Object.keys(expected).sort())) throw new Error("update metadata platforms are not exactly this release's platform keys");
  for (const [key, file] of Object.entries(expected)) {
    const entry = platforms[key];
    if (entry?.file !== file) throw new Error(`update metadata names ${JSON.stringify(entry?.file)} for ${key}, expected ${file}`);
    if (typeof entry.sha256 !== "string" || !/^[0-9a-f]{64}$/.test(entry.sha256)) throw new Error(`update metadata sha256 of ${key} is malformed`);
  }
  return /** @type {UpdateMeta} */ (/** @type {unknown} */ (meta));
}

/**
 * @param {{
 *   dir: string, version: string, pubkey?: string, notes: string, minSupported?: string | null, critical?: boolean,
 *   repo?: string, sign?: Signer, env?: Record<string, string | undefined>,
 * }} options
 * `pubkey` is plugins.updater.pubkey (see loadUpdaterPubkey). `dir` must hold
 * exactly the release's installers: an extra or missing file is refused before
 * anything is signed.
 * @returns {{ signed: string[], meta: UpdateMeta }}
 */
export function signUpdaterAssets({ dir, version, pubkey, notes, minSupported = null, critical = false, repo = DEFAULT_RELEASE_REPO, sign = tauriSigner, env = process.env }) {
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (typeof pubkey !== "string" || pubkey.trim() === "") throw new Error("updater public key missing from tauri.conf.json");
  const publicKey = parseUpdaterPublicKey(pubkey);
  if (typeof notes !== "string" || notes === "") throw new Error("release notes are empty; the signed metadata hashes them");
  if (!env.TAURI_SIGNING_PRIVATE_KEY) throw new Error("TAURI_SIGNING_PRIVATE_KEY is not set; refusing to look signed without a key");
  if (!existsSync(dir) || !statSync(dir).isDirectory()) throw new Error(`${dir} is not a directory`);
  const present = new Set(readdirSync(dir));
  const stale = [...present].filter((name) => name.endsWith(".sig"));
  if (stale.length > 0) throw new Error(`${dir} already holds signatures (${stale.join(", ")}); refusing to trust or overwrite them`);
  const staged = expectedSigningStageNames(version);
  const allowedGpg = new Set(expectedGpgSignatureNames(version));
  const missing = staged.filter((name) => !present.has(name));
  if (missing.length > 0) throw new Error(`cannot sign: missing ${missing.join(", ")}`);
  const extra = [...present].filter((name) => !staged.includes(name) && !allowedGpg.has(name));
  if (extra.length > 0) throw new Error(`cannot sign: unexpected files ${extra.join(", ")} (the staging directory must hold exactly the release's staged assets)`);

  /** @param {string} name */
  const signAndVerify = (name) => {
    const file = path.join(dir, name);
    const result = sign(file, version);
    if (result.status !== 0) throw new Error(`signing ${name} failed (exit ${String(result.status)}): ${result.stderr.trim()}`);
    const sigFile = `${file}.sig`;
    if (!existsSync(sigFile)) throw new Error(`signing ${name} produced no ${name}.sig`);
    verifyUpdaterSignature({ file, name, version, sigText: readFileSync(sigFile, "utf8"), publicKey });
  };
  for (const name of signedInstallerNames(version)) signAndVerify(name);

  // The signed metadata describes the payloads that were just signed.
  const meta = buildUpdateMeta({
    version, notes, minSupported, critical, repo,
    payloadSha256: (file) => createHash("sha256").update(readFileSync(path.join(dir, file))).digest("hex"),
  });
  writeFileSync(path.join(dir, updateMetaName(version)), serializeUpdateMeta(meta));
  signAndVerify(updateMetaName(version));

  const signed = expectedSignatureNames(version);
  const after = new Set(readdirSync(dir));
  const unexpected = [...after].filter((name) => name.endsWith(".sig") && !signed.includes(name));
  if (unexpected.length > 0) throw new Error(`unexpected signature files: ${unexpected.join(", ")}`);
  return { signed, meta };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ dir?: string, version?: string, tag?: string, changelog?: string }} */
  const options = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = argv[i + 1];
    if (arg === "--dir" || arg === "--version" || arg === "--tag" || arg === "--changelog") {
      if (value === undefined || value === "") throw new Error(`${arg} requires a value`);
      options[/** @type {"dir" | "version" | "tag" | "changelog"} */ (arg.slice(2))] = value;
      i += 1;
    } else throw new Error(`unknown argument: ${arg}`);
  }
  if (!options.dir) throw new Error("--dir is required");
  if (!options.version) throw new Error("--version is required");
  if (!options.tag) throw new Error("--tag is required");
  return { dir: path.resolve(options.dir), version: options.version, tag: options.tag, changelog: path.resolve(options.changelog ?? path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "CHANGELOG.md")) };
}

export function usage() {
  return formatUsage({
    name: "sign-updater-assets",
    summary: "Sign the staged installers the updater applies with `tauri signer sign`, binding each signature to the release version.",
    flags: [
      { flag: "--dir <dir>", description: "the staged installers; <installer>.sig is written beside each signed one" },
      { flag: "--version <version>", description: "the release version (X.Y.Z, X.Y.Z-beta.N or X.Y.Z-nightly.YYYYMMDD)" },
      { flag: "--tag <tag>", description: "the release tag; its annotation lines (Waylode-Min-Supported, Waylode-Critical) go into the signed metadata" },
      { flag: "--changelog <file>", description: "CHANGELOG.md whose section for the version is hashed into the metadata (default: the repository's)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 every signature written and verified against plugins.updater.pubkey · 1 refused or failed (including a missing pubkey) · 2 bad arguments (needs TAURI_SIGNING_PRIVATE_KEY, optionally TAURI_SIGNING_PRIVATE_KEY_PASSWORD, in the environment)",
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
    const annotation = readTagAnnotation(options.tag);
    const { notes } = notesFor({ version: options.version, changelog: readFileSync(options.changelog, "utf8") });
    const { signed } = signUpdaterAssets({ dir: options.dir, version: options.version, pubkey: loadUpdaterPubkey(), notes, minSupported: annotation.minSupported, critical: annotation.critical });
    console.log(`Signed ${signed.length} assets at ${options.version}: ${signed.map((name) => name.replace(/\.sig$/, "")).join(", ")}`);
    return 0;
  } catch (err) {
    console.error(`sign-updater-assets: refused: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
