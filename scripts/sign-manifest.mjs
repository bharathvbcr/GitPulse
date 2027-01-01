#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Build, sign, and verify Waylode updater manifests (`Waylode_<v>_update-meta.json`
 * and its detached minisign signature `Waylode_<v>_update-meta.json.sig`).
 *
 * Security invariants:
 * - Reads `plugins.updater.pubkey` and `plugins.updater.endpoints` from
 *   `src-tauri/tauri.conf.json` (or `--tauri-conf <path>`).
 * - Rejects the synthetic `WAYLODE1` (`5741594c4f444531`) placeholder key ID.
 * - Rejects empty or non-HTTPS `plugins.updater.endpoints`.
 * - Verifies Ed25519 minisign boxes (both legacy `Ed` and prehashed `ED`
 *   BLAKE2b-512) using Node's built-in `node:crypto` without external deps.
 */

import { createHash, createPublicKey, verify as cryptoVerify } from "node:crypto";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { releaseNotesUrl, strictBase64, validateReleaseNotesUrl } from "./sign-updater-assets.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_TAURI_CONF = path.join(REPO_ROOT, "src-tauri", "tauri.conf.json");

/** Synthetic placeholder key ID (`"WAYLODE1"` in ASCII) that must always be rejected. */
export const SYNTHETIC_PLACEHOLDER_KEY_ID_HEX = "5741594c4f444531";

const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

/**
 * Decode and validate a minisign public key string (base64-encoded 2-line minisign
 * pubkey file, as stored in `tauri.conf.json -> plugins.updater.pubkey`).
 *
 * @param {string} pubkeyBase64
 * @returns {{ keyIdHex: string, rawKey: Buffer, publicKey: import("node:crypto").KeyObject }}
 */
export function parseUpdaterPublicKey(pubkeyBase64) {
  if (typeof pubkeyBase64 !== "string" || pubkeyBase64.trim() === "") {
    throw new Error("plugins.updater.pubkey is missing or empty");
  }
  const decodedText = Buffer.from(pubkeyBase64.trim(), "base64").toString("utf8");
  const lines = decodedText
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (lines.length < 2) {
    throw new Error("Invalid minisign pubkey format (expected 2 lines)");
  }
  const keyBytes = Buffer.from(lines[1], "base64");
  if (keyBytes.length !== 42 || keyBytes.subarray(0, 2).toString("ascii") !== "Ed") {
    throw new Error(`Invalid minisign public key payload length/header (${keyBytes.length} bytes)`);
  }
  const keyIdHex = keyBytes.subarray(2, 10).toString("hex");
  if (keyIdHex === SYNTHETIC_PLACEHOLDER_KEY_ID_HEX) {
    throw new Error(
      `Synthetic placeholder key ID ${SYNTHETIC_PLACEHOLDER_KEY_ID_HEX} (WAYLODE1) is forbidden`,
    );
  }
  const rawKey = keyBytes.subarray(10, 42);
  const publicKey = createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, rawKey]),
    format: "der",
    type: "spki",
  });
  return { keyIdHex, rawKey, publicKey };
}

/**
 * Load and validate `plugins.updater` from `tauri.conf.json`.
 *
 * @param {string} [tauriConfPath]
 * @returns {{ pubkey: ReturnType<typeof parseUpdaterPublicKey>, endpoints: string[] }}
 */
export function loadUpdaterConfig(tauriConfPath = DEFAULT_TAURI_CONF) {
  const conf = JSON.parse(readFileSync(tauriConfPath, "utf8"));
  const updater = conf?.plugins?.updater;
  if (!updater || typeof updater !== "object") {
    throw new Error(`Missing plugins.updater section in ${tauriConfPath}`);
  }
  const pubkey = parseUpdaterPublicKey(updater.pubkey);
  const endpoints = Array.isArray(updater.endpoints) ? updater.endpoints : [];
  if (endpoints.length === 0) {
    throw new Error(`plugins.updater.endpoints must contain at least one HTTPS URL in ${tauriConfPath}`);
  }
  for (const endpoint of endpoints) {
    if (typeof endpoint !== "string" || !endpoint.startsWith("https://")) {
      throw new Error(`Invalid updater endpoint (must be https://): ${String(endpoint)}`);
    }
    const parsed = new URL(endpoint);
    if (!parsed.hostname || parsed.username || parsed.password) {
      throw new Error(`Invalid updater endpoint URL: ${endpoint}`);
    }
  }
  return { pubkey, endpoints };
}

/**
 * Verify a minisign `.sig` against `payloadBytes` and a parsed pubkey. Two forms
 * are read: the four-line box, and the single base64 line holding that box
 * which the Tauri CLI writes.
 *
 * @param {Buffer} payloadBytes
 * @param {string} signatureText
 * @param {{ keyIdHex: string, publicKey: import("node:crypto").KeyObject }} parsedKey
 * @returns {boolean}
 */
export function verifyMinisignBox(payloadBytes, signatureText, parsedKey) {
  const trimmed = String(signatureText).trim();
  const box = trimmed.includes("\n")
    ? trimmed
    : strictBase64(trimmed, "minisign signature").toString("utf8").trim();
  const lines = box.split(/\r?\n/).map((line) => line.trim());
  if (lines.length !== 4 || !lines[0].startsWith("untrusted comment:")) {
    throw new Error("Invalid minisign signature box (expected 4 lines)");
  }
  const sigBox = strictBase64(lines[1], "minisign signature line");
  if (sigBox.length !== 74) {
    throw new Error(`Invalid minisign signature box length (${sigBox.length})`);
  }
  const alg = sigBox.subarray(0, 2).toString("ascii");
  if (alg !== "Ed" && alg !== "ED") {
    throw new Error(`Unsupported minisign algorithm '${alg}'`);
  }
  const sigKeyIdHex = sigBox.subarray(2, 10).toString("hex");
  if (sigKeyIdHex !== parsedKey.keyIdHex) {
    throw new Error(`Signature key ID ${sigKeyIdHex} does not match pubkey ${parsedKey.keyIdHex}`);
  }
  const signature = sigBox.subarray(10, 74);
  const message =
    alg === "ED" ? createHash("blake2b512").update(payloadBytes).digest() : payloadBytes;
  if (!cryptoVerify(null, message, parsedKey.publicKey, signature)) {
    return false;
  }

  // Verify the global signature over (signature || trusted_comment_bytes).
  const trustedLine = lines[2];
  if (!trustedLine.startsWith("trusted comment:")) {
    throw new Error("Missing 'trusted comment:' line in minisign signature box");
  }
  const trustedComment = trustedLine.slice("trusted comment:".length).trimStart();
  const globalSig = strictBase64(lines[3], "minisign global signature line");
  if (globalSig.length !== 64) {
    throw new Error(`Invalid minisign global signature length (${globalSig.length})`);
  }
  const globalPayload = Buffer.concat([signature, Buffer.from(trustedComment, "utf8")]);
  return cryptoVerify(null, globalPayload, parsedKey.publicKey, globalSig);
}

/**
 * Build the deterministic `Waylode_<v>_update-meta.json` payload from a release
 * tag and `Waylode_<v>_SHA256SUMS.txt` file.
 *
 * @param {{
 *   version: string,
 *   channel: "stable" | "preview",
 *   checksumsPath: string,
 *   repo?: string,
 *   pubDate?: string,
 * }} opts
 */
export function buildUpdateMeta({
  version,
  channel,
  checksumsPath,
  repo = "bharathvbcr/GitPulse",
  pubDate = new Date().toISOString(),
}) {
  const cleanVersion = version.replace(/^v/, "");
  const checksumsBytes = readFileSync(checksumsPath);
  const sha256 = createHash("sha256").update(checksumsBytes).digest("hex");
  const tag = `v${cleanVersion}`;
  const checksumsName = `Waylode_${cleanVersion}_SHA256SUMS.txt`;
  const notesUrl = validateReleaseNotesUrl(releaseNotesUrl(cleanVersion, repo), cleanVersion, repo);
  return {
    version: cleanVersion,
    channel,
    sha256,
    signature: "",
    url: `https://github.com/${repo}/releases/download/${tag}/${checksumsName}`,
    target: "all",
    notes_url: notesUrl,
    pub_date: pubDate,
  };
}

/**
 * Invoke `tauri signer sign --app-version <version>` to produce a detached `.sig`
 * for `filePath`.
 *
 * @param {string} filePath
 * @param {string} version
 * @param {(program: string, args: string[], options: { encoding: "utf8", env: NodeJS.ProcessEnv }) => { status: number | null, stdout?: string, stderr?: string, error?: Error }} [runner]
 */
export function signWithTauriSigner(filePath, version, runner = spawnSync) {
  const cleanVersion = version.replace(/^v/, "");
  const result = runner(
    "bunx",
    ["tauri", "signer", "sign", "--app-version", cleanVersion, filePath],
    {
      encoding: "utf8",
      env: process.env,
    },
  );
  if (result.error) {
    throw new Error(`Failed to invoke tauri signer: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(
      `tauri signer sign exited with ${String(result.status)}: ${(result.stderr ?? "").trim()}`,
    );
  }
  const sigPath = `${filePath}.sig`;
  if (!existsSync(sigPath)) {
    throw new Error(`Expected signature file at ${sigPath} after signing`);
  }
  return sigPath;
}

/** @param {string[]} argv */
function parseArgs(argv) {
  /** @type {Record<string, string | boolean>} */
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (!token.startsWith("--")) continue;
    const key = token.slice(2);
    const next = argv[i + 1];
    if (!next || next.startsWith("--")) {
      args[key] = true;
    } else {
      args[key] = next;
      i += 1;
    }
  }
  return args;
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  const args = parseArgs(argv);
  const tauriConfPath =
    typeof args["tauri-conf"] === "string" ? path.resolve(args["tauri-conf"]) : DEFAULT_TAURI_CONF;
  const config = loadUpdaterConfig(tauriConfPath);

  if (args.verify) {
    const manifestPath = typeof args.manifest === "string" ? path.resolve(args.manifest) : "";
    const sigPath =
      typeof args.sig === "string" ? path.resolve(args.sig) : manifestPath ? `${manifestPath}.sig` : "";
    if (!manifestPath || !existsSync(manifestPath)) {
      throw new Error("Missing --manifest <path> for --verify");
    }
    if (!sigPath || !existsSync(sigPath)) {
      throw new Error(`Missing signature file at ${sigPath || "(unset)"}`);
    }
    const payload = readFileSync(manifestPath);
    const sigText = readFileSync(sigPath, "utf8");
    const ok = verifyMinisignBox(payload, sigText, config.pubkey);
    if (!ok) {
      throw new Error(`Minisign signature verification failed for ${manifestPath}`);
    }
    console.log(
      JSON.stringify({
        verified: true,
        manifest: path.basename(manifestPath),
        signature: path.basename(sigPath),
        keyId: config.pubkey.keyIdHex,
      }),
    );
    return 0;
  }

  if (args["check-config"]) {
    console.log(
      JSON.stringify({
        ok: true,
        keyId: config.pubkey.keyIdHex,
        endpoints: config.endpoints,
      }),
    );
    return 0;
  }

  const version = typeof args.version === "string" ? args.version.replace(/^v/, "") : "";
  const checksumsPath = typeof args.checksums === "string" ? path.resolve(args.checksums) : "";
  const outDir = typeof args["out-dir"] === "string" ? path.resolve(args["out-dir"]) : "";
  const repo = typeof args.repo === "string" ? args.repo : "bharathvbcr/GitPulse";
  if (!version || !checksumsPath || !outDir) {
    throw new Error(
      "Usage: sign-manifest.mjs --version <v> --checksums <path> --out-dir <dir> [--channel stable|preview] [--repo owner/repo] [--tauri-conf path] | --verify --manifest <path> [--sig <path>] | --check-config",
    );
  }
  const channel =
    args.channel === "preview" || (args.channel === undefined && version.includes("-"))
      ? "preview"
      : "stable";

  mkdirSync(outDir, { recursive: true });
  const metaName = `Waylode_${version}_update-meta.json`;
  const metaPath = path.join(outDir, metaName);
  const meta = buildUpdateMeta({ version, channel, checksumsPath, repo });
  writeFileSync(metaPath, `${JSON.stringify(meta, null, 2)}\n`, "utf8");

  const sigPath = signWithTauriSigner(metaPath, version);
  const verified = verifyMinisignBox(readFileSync(metaPath), readFileSync(sigPath, "utf8"), config.pubkey);
  if (!verified) {
    throw new Error(`Post-sign verification failed for ${metaPath}`);
  }
  console.log(
    JSON.stringify({
      signed: true,
      manifest: metaPath,
      signature: sigPath,
      keyId: config.pubkey.keyIdHex,
    }),
  );
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    process.exitCode = main();
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}
