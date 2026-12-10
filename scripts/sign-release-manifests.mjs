#!/usr/bin/env node
/**
 * Sign and verify release manifest supplements (SHA256SUMS.txt and both SBOMs)
 * with a dedicated ECDSA P-256 key held exclusively in the `release-signing`
 * GitHub Environment.
 *
 * Security posture:
 * - Zero external dependencies: uses Node.js built-in `node:crypto` only.
 * - Produces standard ASN.1 DER ECDSA-SHA256 detached `.sig` files that verify
 *   offline with `openssl dgst -sha256 -verify` (POSIX/macOS/Linux) and .NET
 *   `System.Security.Cryptography.ECDsa` (Windows PowerShell) without network
 *   access or Rekor/GitHub API calls.
 * - The private key reaches this script ONLY through the environment variable
 *   `RELEASE_MANIFEST_SIGNING_KEY` (and optional passphrase in
 *   `RELEASE_MANIFEST_SIGNING_KEY_PASSWORD`), never via argv.
 * - Fails closed if the staging directory has missing, extra, or stale `.sig`
 *   files, if the private key does not match the committed public key in
 *   `scripts/release-manifest-pubkey.pem`, or if any written signature fails
 *   immediate verification.
 *
 * Exit codes: 0 success · 1 refused or verification failed · 2 bad arguments.
 */
import { createHash, createPrivateKey, createPublicKey, sign as cryptoSign, verify as cryptoVerify } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { supplementNames } from "./check-release-assets.mjs";
import { parseReleaseVersion } from "./check-release-version.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

export const DEFAULT_PUBKEY_PATH = path.join(path.dirname(fileURLToPath(import.meta.url)), "release-manifest-pubkey.pem");
export const MAX_SIGNATURE_BYTES = 1024;

/**
 * The three supplement files signed by the `sign-manifests` job.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function signedManifestNames(version) {
  const names = supplementNames(version);
  return [names.checksums, names.spdx, names.cargo].sort();
}

/**
 * Detached `.sig` filenames produced by `sign-manifests`.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedManifestSignatureNames(version) {
  return signedManifestNames(version).map((name) => `${name}.sig`).sort();
}

/**
 * Parses and validates a PEM-encoded ECDSA P-256 (prime256v1) SPKI public key
 * and returns its KeyObject alongside its canonical SHA-256 DER fingerprint.
 *
 * @param {string} pem
 * @returns {{ pem: string, key: import("node:crypto").KeyObject, der: Buffer, fingerprintSha256: string }}
 */
export function parseManifestPublicKey(pem) {
  if (typeof pem !== "string" || pem.trim() === "") {
    throw new Error("release manifest public key is empty");
  }
  let key;
  try {
    key = createPublicKey({ key: pem, format: "pem" });
  } catch (error) {
    throw new Error(`release manifest public key is not valid PEM: ${error instanceof Error ? error.message : String(error)}`);
  }
  const details = key.asymmetricKeyDetails;
  if (key.asymmetricKeyType !== "ec" || details?.namedCurve !== "prime256v1") {
    throw new Error(`release manifest public key must be ECDSA prime256v1 (P-256), got ${String(key.asymmetricKeyType)}/${String(details?.namedCurve)}`);
  }
  const der = /** @type {Buffer} */ (key.export({ type: "spki", format: "der" }));
  const fingerprintSha256 = createHash("sha256").update(der).digest("hex");
  return { pem: pem.trim(), key, der, fingerprintSha256 };
}

/**
 * Loads the committed release manifest public key PEM from disk.
 *
 * @param {string} [pubkeyPath]
 */
export function loadManifestPubkey(pubkeyPath = DEFAULT_PUBKEY_PATH) {
  if (!existsSync(pubkeyPath)) {
    throw new Error(`release manifest public key not found at ${pubkeyPath}`);
  }
  return parseManifestPublicKey(readFileSync(pubkeyPath, "utf8"));
}

/**
 * Parses a PEM-encoded ECDSA P-256 private key from environment text.
 *
 * @param {string} pem
 * @param {string} [passphrase]
 * @returns {import("node:crypto").KeyObject}
 */
export function parseManifestPrivateKey(pem, passphrase) {
  if (typeof pem !== "string" || pem.trim() === "") {
    throw new Error("RELEASE_MANIFEST_SIGNING_KEY is empty");
  }
  let key;
  try {
    key = createPrivateKey({
      key: pem,
      format: "pem",
      ...(passphrase ? { passphrase } : {}),
    });
  } catch (error) {
    throw new Error(`RELEASE_MANIFEST_SIGNING_KEY could not be loaded: ${error instanceof Error ? error.message : String(error)}`);
  }
  const details = key.asymmetricKeyDetails;
  if (key.asymmetricKeyType !== "ec" || details?.namedCurve !== "prime256v1") {
    throw new Error(`RELEASE_MANIFEST_SIGNING_KEY must be ECDSA prime256v1 (P-256), got ${String(key.asymmetricKeyType)}/${String(details?.namedCurve)}`);
  }
  return key;
}

/**
 * Signs raw bytes with ECDSA-SHA256, returning an ASN.1 DER signature buffer.
 *
 * @param {Buffer | string} content
 * @param {import("node:crypto").KeyObject} privateKey
 * @returns {Buffer}
 */
export function signManifestBuffer(content, privateKey) {
  const bytes = typeof content === "string" ? Buffer.from(content, "utf8") : content;
  return cryptoSign("sha256", bytes, privateKey);
}

/**
 * Verifies a detached ASN.1 DER ECDSA-SHA256 signature against raw bytes and
 * a parsed P-256 public key. Throws on any mismatch or malformed signature.
 *
 * @param {{ content: Buffer | string, signature: Buffer, publicKey: { key: import("node:crypto").KeyObject }, name?: string }} input
 */
export function verifyManifestSignature({ content, signature, publicKey, name = "manifest" }) {
  if (!Buffer.isBuffer(signature) || signature.length === 0 || signature.length > MAX_SIGNATURE_BYTES) {
    throw new Error(`${name}.sig is empty or oversized (${Buffer.isBuffer(signature) ? signature.length : "non-buffer"} bytes)`);
  }
  const bytes = typeof content === "string" ? Buffer.from(content, "utf8") : content;
  if (!cryptoVerify("sha256", bytes, publicKey.key, signature)) {
    throw new Error(`${name}.sig does not verify against the pinned release manifest public key`);
  }
}

/**
 * Signs `Waylode_<v>_SHA256SUMS.txt` and both SBOMs in `dir`, verifies that
 * the private key matches `pubkeyPem`, and verifies every written `.sig` file.
 *
 * @param {{
 *   dir: string,
 *   version: string,
 *   pubkeyPem?: string,
 *   env?: Record<string, string | undefined>,
 * }} options
 * @returns {{ signed: string[], signatures: string[], fingerprintSha256: string }}
 */
export function signReleaseManifests({ dir, version, pubkeyPem, env = process.env }) {
  if (parseReleaseVersion(version) === null) {
    throw new Error(`not a release version: ${JSON.stringify(version)}`);
  }
  const pub = parseManifestPublicKey(pubkeyPem ?? readFileSync(DEFAULT_PUBKEY_PATH, "utf8"));
  const privatePem = env.RELEASE_MANIFEST_SIGNING_KEY;
  if (typeof privatePem !== "string" || privatePem.trim() === "") {
    throw new Error("RELEASE_MANIFEST_SIGNING_KEY is not set; refusing to sign manifests without a key");
  }
  const privateKey = parseManifestPrivateKey(privatePem, env.RELEASE_MANIFEST_SIGNING_KEY_PASSWORD || undefined);
  const derivedDer = /** @type {Buffer} */ (createPublicKey(privateKey).export({ type: "spki", format: "der" }));
  if (!derivedDer.equals(pub.der)) {
    throw new Error("RELEASE_MANIFEST_SIGNING_KEY does not match the pinned public key in scripts/release-manifest-pubkey.pem");
  }
  if (!existsSync(dir) || !statSync(dir).isDirectory()) {
    throw new Error(`${dir} is not a directory`);
  }
  const present = new Set(readdirSync(dir));
  const stale = [...present].filter((name) => name.endsWith(".sig"));
  if (stale.length > 0) {
    throw new Error(`${dir} already holds signatures (${stale.join(", ")}); refusing to trust or overwrite them`);
  }
  const expected = signedManifestNames(version);
  const missing = expected.filter((name) => !present.has(name));
  if (missing.length > 0) {
    throw new Error(`cannot sign manifests: missing ${missing.join(", ")}`);
  }
  const extra = [...present].filter((name) => !expected.includes(name));
  if (extra.length > 0) {
    throw new Error(`cannot sign manifests: unexpected files ${extra.join(", ")} (staging directory must hold only SHA256SUMS.txt and both SBOMs)`);
  }

  /** @type {string[]} */
  const signatures = [];
  for (const name of expected) {
    const filePath = path.join(dir, name);
    const content = readFileSync(filePath);
    if (content.length === 0) {
      throw new Error(`cannot sign empty manifest file: ${name}`);
    }
    const sig = signManifestBuffer(content, privateKey);
    const sigName = `${name}.sig`;
    const sigPath = path.join(dir, sigName);
    writeFileSync(sigPath, sig, { mode: 0o644 });
    // Re-read from disk and verify against the pinned public key.
    verifyManifestSignature({ content, signature: readFileSync(sigPath), publicKey: pub, name });
    signatures.push(sigName);
  }
  return { signed: expected, signatures: signatures.sort(), fingerprintSha256: pub.fingerprintSha256 };
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(formatUsage({
      name: "sign-release-manifests",
      summary: "Sign or verify Waylode release checksums and SBOMs with the release-signing ECDSA P-256 key.",
      flags: [
        { flag: "--dir <path> --version <semver>", description: "sign SHA256SUMS.txt and both SBOMs in <path> using RELEASE_MANIFEST_SIGNING_KEY" },
        { flag: "--verify --file <path> --sig <path>", description: "verify a detached .sig file offline against the pinned public key" },
        { flag: "--fingerprint", description: "print the SHA-256 SPKI DER fingerprint of the pinned public key" },
        { flag: "--pubkey <path>", description: "optional path to an ECDSA P-256 PEM public key (defaults to scripts/release-manifest-pubkey.pem)" },
      ],
      exits: "0 verified/signed · 1 failed or refused · 2 bad arguments",
    }));
    return 0;
  }

  let dir = "";
  let version = "";
  let pubkeyPath = DEFAULT_PUBKEY_PATH;
  let verifyMode = false;
  let fingerprintMode = false;
  let file = "";
  let sig = "";

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--dir" && i + 1 < argv.length) { dir = argv[++i]; continue; }
    if (arg === "--version" && i + 1 < argv.length) { version = argv[++i]; continue; }
    if (arg === "--pubkey" && i + 1 < argv.length) { pubkeyPath = argv[++i]; continue; }
    if (arg === "--verify") { verifyMode = true; continue; }
    if (arg === "--fingerprint") { fingerprintMode = true; continue; }
    if (arg === "--file" && i + 1 < argv.length) { file = argv[++i]; continue; }
    if (arg === "--sig" && i + 1 < argv.length) { sig = argv[++i]; continue; }
    console.error(`Unknown or incomplete argument: ${arg}`);
    return 2;
  }

  try {
    if (fingerprintMode) {
      const pub = loadManifestPubkey(pubkeyPath);
      console.log(JSON.stringify({ fingerprint_sha256: pub.fingerprintSha256, pubkey: pubkeyPath }));
      return 0;
    }
    if (verifyMode) {
      if (!file || !sig) {
        console.error("--verify requires --file <path> and --sig <path>");
        return 2;
      }
      const pub = loadManifestPubkey(pubkeyPath);
      verifyManifestSignature({
        content: readFileSync(file),
        signature: readFileSync(sig),
        publicKey: pub,
        name: path.basename(file),
      });
      console.log(JSON.stringify({ ok: true, file: path.basename(file), fingerprint_sha256: pub.fingerprintSha256 }));
      return 0;
    }
    if (!dir || !version) {
      console.error("Signing requires --dir <path> and --version <semver>");
      return 2;
    }
    const pub = loadManifestPubkey(pubkeyPath);
    const result = signReleaseManifests({ dir, version, pubkeyPem: pub.pem });
    console.log(JSON.stringify(result));
    return 0;
  } catch (error) {
    console.error(`Manifest signing failed: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
