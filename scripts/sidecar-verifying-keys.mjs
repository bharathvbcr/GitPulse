#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
/**
 * Reads `WAYLODE_SIDECAR_VERIFYING_KEYS`: the public Ed25519 keys an app built
 * with them uses to check the signed list of helper downloads (devmap, manvi).
 *
 * Run directly it is the release's one decision about that variable:
 *   - not set: the release goes on, and the run says that its apps cannot check
 *     signed helper downloads and will not offer them;
 *   - set but unreadable: exit 1, before anything is built;
 *   - set: the run names the keys. It does not say that anything was verified.
 *
 * `src-tauri/build_support/verifying_keys.rs` reads the same format when the app
 * is built. `src-tauri/build_support/verifying_keys.cases.txt` holds the two to
 * each other. No error repeats the value: a release log is public.
 */
import crypto from "node:crypto";
import { appendFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const VERIFYING_KEYS_VARIABLE = "WAYLODE_SIDECAR_VERIFYING_KEYS";

/** What to do about a private key in the variable, worded as in the build script. */
const LEAKED =
  "STOP: GitHub shows variables in public logs, so treat that private key as leaked. Delete the variable and make a new key pair";

/** SPKI DER prefix for a raw 32-byte Ed25519 public key (RFC 8410). */
const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

/**
 * @param {Buffer} raw 32 bytes
 * @returns {crypto.KeyObject}
 */
export function publicKeyFromRawBytes(raw) {
  return crypto.createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, raw]),
    format: "der",
    type: "spki",
  });
}

/**
 * @param {string} text
 * @returns {Buffer | null} the bytes of 64 hex digits or canonical base64
 */
function decodeKey(text) {
  if (/^[0-9a-fA-F]+$/.test(text) && text.length % 64 === 0) return Buffer.from(text, "hex");
  const bytes = Buffer.from(text, "base64");
  return bytes.length > 0 && bytes.toString("base64") === text ? bytes : null;
}

/**
 * @param {string | undefined} raw
 * @returns {Array<{ id: string, bytes: Buffer }>} empty when the variable is
 */
export function parseVerifyingKeys(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) return [];
  if (trimmed.includes("PRIVATE KEY")) {
    throw new Error(`it holds a private key; only public keys belong here. ${LEAKED}`);
  }
  if (trimmed.includes("BEGIN PUBLIC KEY")) {
    throw new Error("it holds a PEM block; write each key as `<id>=<32 raw bytes in base64 or hex>`");
  }
  /** @type {Array<{ id: string, bytes: Buffer }>} */
  const keys = [];
  const entries = trimmed
    .split(/\r?\n/)
    .filter((line) => line.trim())
    .flatMap((line) => line.split(","));
  entries.forEach((entry, index) => {
    const fail = (/** @type {string} */ what) => new Error(`entry ${index + 1}: ${what}`);
    const at = entry.indexOf("=");
    if (at < 0) throw fail("must be written as `<id>=<base64-or-hex>`");
    const id = entry.slice(0, at).trim();
    if (!/^[A-Za-z0-9._-]{1,64}$/.test(id)) throw fail("the id must be 1 to 64 of A-Z a-z 0-9 . _ -");
    const bytes = decodeKey(entry.slice(at + 1).trim());
    if (!bytes) throw fail("the key is neither 64 hex digits nor base64 of 32 bytes");
    if (bytes.length === 64) throw fail(`64 bytes look like a private key pair; a public key has 32. ${LEAKED}`);
    if (bytes.length === 48) throw fail(`48 bytes look like a private key file; a public key has 32. ${LEAKED}`);
    if (bytes.length !== 32) throw fail(`a public key has 32 bytes, this one has ${bytes.length}`);
    if (bytes.every((byte) => byte === 0)) throw fail("the key is all zeros");
    if (keys.some((key) => key.id === id)) throw fail("the id is already used");
    if (keys.some((key) => key.bytes.equals(bytes))) throw fail("the key is already listed under another id");
    keys.push({ id, bytes });
  });
  return keys;
}

/**
 * What a release run says about the variable.
 * @param {string | undefined} raw
 * @returns {{ ok: boolean, annotation: string, summary: string }}
 */
export function describeForRelease(raw) {
  let keys;
  try {
    keys = parseVerifyingKeys(raw);
  } catch (error) {
    const reason = `${VERIFYING_KEYS_VARIABLE} cannot be read: ${error instanceof Error ? error.message : String(error)}.`;
    return {
      ok: false,
      annotation: `::error title=Helper download keys are malformed::${reason} Nothing is built.`,
      summary: `### Helper download keys: malformed\n\n${reason} Nothing is built.\n`,
    };
  }
  if (keys.length === 0) {
    const says =
      `${VERIFYING_KEYS_VARIABLE} is not set. The apps built in this run cannot check signed helper downloads ` +
      "(devmap, manvi), so they will not offer them. No helper signature was checked.";
    return {
      ok: true,
      annotation: `::warning title=This release cannot check signed helper downloads::${says}`,
      summary: `### Helper download keys: none\n\n${says} See docs/RELEASE_SIGNING.md, "Helper downloads".\n`,
    };
  }
  const listed = keys.map(({ id, bytes }) => `${id} (sha256 ${crypto.createHash("sha256").update(bytes).digest("hex").slice(0, 16)})`);
  const says = `The apps built in this run trust ${keys.length} key(s) for signed helper downloads: ${listed.join(", ")}. No helper signature was checked in this step.`;
  return {
    ok: true,
    annotation: `::notice title=Helper download keys::${says}`,
    summary: `### Helper download keys: ${keys.length}\n\n${says}\n`,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { ok, annotation, summary } = describeForRelease(process.env[VERIFYING_KEYS_VARIABLE]);
  console.log(annotation);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary);
  process.exitCode = ok ? 0 : 1;
}
