#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Digest-verified loader and integrity verifier for pinned contract packages
 * under `contracts/packages/contracts.lock.json`.
 *
 * Consumers (GitPulse and Manvi) use this module to read canonical contract
 * schemas from locked, SHA-256-verified `.tgz` packages in standalone offline
 * builds instead of trusting manually copied files.
 */
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SHA256_RE = /^[0-9a-f]{64}$/;

export const PACKAGES_DIR_REL = path.join("contracts", "packages");
export const LOCKFILE_REL = path.join(PACKAGES_DIR_REL, "contracts.lock.json");

/**
 * @typedef {{ sha256: string, consumer_path?: string }} PinnedFile
 * @typedef {{
 *   owner: string,
 *   version: string,
 *   commit: string,
 *   tarball: string,
 *   tarball_sha256: string,
 *   checksums_sha256: string,
 *   files: Record<string, PinnedFile>,
 * }} PinnedPackage
 * @typedef {{ version: number, packages: Record<string, PinnedPackage> }} ContractLock
 */

/**
 * @param {Buffer | Uint8Array | string} bytes
 * @returns {string}
 */
export function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

/**
 * @param {string} filePath
 * @returns {string}
 */
export function sha256File(filePath) {
  return sha256Hex(readFileSync(filePath));
}

/**
 * Parse a `<sha256>  <name>` CHECKSUMS manifest strictly.
 * @param {string} text
 * @returns {Map<string, string>}
 */
export function parseChecksumsText(text) {
  /** @type {Map<string, string>} */
  const map = new Map();
  const lines = text.replace(/\r?\n$/, "").split(/\r?\n/).filter((line) => line.length > 0);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const idx = line.indexOf("  ");
    const digest = idx === 64 ? line.slice(0, 64) : "";
    const name = idx === 64 ? line.slice(66) : "";
    if (!SHA256_RE.test(digest) || !name) {
      throw new Error(`CHECKSUMS line ${i + 1} is malformed: ${JSON.stringify(line)}`);
    }
    if (map.has(name)) {
      throw new Error(`CHECKSUMS lists ${name} more than once`);
    }
    map.set(name, digest);
  }
  return map;
}

/**
 * @param {string} [repoRoot]
 * @returns {ContractLock}
 */
export function readContractLock(repoRoot = REPO_ROOT) {
  const lockPath = path.join(repoRoot, LOCKFILE_REL);
  if (!existsSync(lockPath)) {
    throw new Error(`missing contract lockfile: ${LOCKFILE_REL}`);
  }
  /** @type {unknown} */
  const parsed = JSON.parse(readFileSync(lockPath, "utf8"));
  if (
    typeof parsed !== "object" ||
    parsed === null ||
    /** @type {{ version?: unknown }} */ (parsed).version !== 1 ||
    typeof (/** @type {{ packages?: unknown }} */ (parsed).packages) !== "object" ||
    /** @type {{ packages?: unknown }} */ (parsed).packages === null
  ) {
    throw new Error(`invalid contract lockfile schema: ${LOCKFILE_REL}`);
  }
  return /** @type {ContractLock} */ (parsed);
}

/**
 * `lstat`, or null when nothing is there. Never follows a link.
 * @param {string} target
 */
function lstatOrNull(target) {
  try {
    return lstatSync(target);
  } catch (err) {
    if (/** @type {NodeJS.ErrnoException} */ (err).code === "ENOENT") return null;
    throw err;
  }
}

/**
 * The bytes of `rel` below `root`, or null unless every step down is a real
 * directory and the last a regular file.
 * @param {string} root
 * @param {string} rel
 */
function readPlainFile(root, rel) {
  let current = root;
  const parts = rel.split("/");
  for (let i = 0; i < parts.length; i++) {
    if (!lstatOrNull(current)?.isDirectory()) return null;
    current = path.join(current, parts[i]);
  }
  return lstatOrNull(current)?.isFile() ? readFileSync(current) : null;
}

/**
 * Whether an earlier extraction still holds the pinned `CHECKSUMS` and every
 * file it lists, unchanged. A temp cleaner removes files and leaves folders, so
 * that a folder is there says nothing.
 * @param {string} extractRoot
 * @param {string} checksumsSha
 */
function extractionIsIntact(extractRoot, checksumsSha) {
  if (!lstatOrNull(extractRoot)?.isDirectory()) return false;
  const pkgDir = path.join(extractRoot, "package");
  const checksumsBytes = readPlainFile(pkgDir, "CHECKSUMS");
  if (checksumsBytes === null || sha256Hex(checksumsBytes) !== checksumsSha) return false;
  for (const [rel, sha] of parseChecksumsText(checksumsBytes.toString("utf8"))) {
    const bytes = readPlainFile(pkgDir, rel);
    if (bytes === null || sha256Hex(bytes) !== sha) return false;
  }
  return true;
}

/**
 * Every folder and file below `root`, parents first. Anything else, a link
 * included, is refused.
 * @param {string} root
 * @returns {{ rel: string, isDirectory: boolean }[]}
 */
function listTree(root, rel = "") {
  return readdirSync(path.join(root, rel), { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1)).flatMap((dirent) => {
    const name = path.join(rel, dirent.name);
    if (dirent.isDirectory()) return [{ rel: name, isDirectory: true }, ...listTree(root, name)];
    if (dirent.isFile()) return [{ rel: name, isDirectory: false }];
    throw new Error(`${path.join(root, name)} is neither a file nor a folder; refusing to use it`);
  });
}

/**
 * The default cache folder. The temp folder is shared between users on Linux,
 * so the name carries the user's id.
 */
function defaultCacheRoot() {
  const uid = process.getuid?.();
  return path.join(tmpdir(), uid === undefined ? "waylode-contracts-cache" : `waylode-contracts-cache-${uid}`);
}

/**
 * Create the cache folder, or refuse the one that is there unless it is a real
 * folder of ours that nobody else can write.
 *
 * Windows gives each user a temp folder of their own and Node reports no owner
 * or write bits for it, so only the real-folder check applies there.
 *
 * @param {string} cacheRoot
 */
function requireOwnCacheRoot(cacheRoot) {
  mkdirSync(cacheRoot, { recursive: true, mode: 0o700 });
  const stat = lstatSync(cacheRoot);
  if (!stat.isDirectory()) {
    throw new Error(`contracts cache ${cacheRoot} is not a folder; refusing to use it`);
  }
  if (process.getuid === undefined) return;
  if (stat.uid !== process.getuid()) {
    throw new Error(`contracts cache ${cacheRoot} belongs to another user; refusing to use it`);
  }
  if ((stat.mode & 0o022) !== 0) {
    throw new Error(`contracts cache ${cacheRoot} is writable by group or others; refusing to use it`);
  }
}

/**
 * Extract a digest-verified tarball to `<cacheRoot>/<tarballSha>`.
 *
 * A folder already there is filled in, one file at a time, by atomic renames:
 * nothing is removed or moved aside, so a reader of a good copy, or a second
 * process doing the same, only ever sees the package's own bytes. A folder that
 * holds anything the package does not is refused before anything is written.
 *
 * @param {string} tarballPath
 * @param {string} cacheRoot
 * @param {string} tarballSha
 */
function extractPackage(tarballPath, cacheRoot, tarballSha) {
  const extractRoot = path.join(cacheRoot, tarballSha);
  const stage = mkdtempSync(path.join(cacheRoot, `.stage-${tarballSha.slice(0, 12)}-`));
  try {
    execFileSync("tar", ["-xzf", tarballPath, "-C", stage]);
    if (lstatOrNull(extractRoot) === null) {
      try {
        renameSync(stage, extractRoot);
        return;
      } catch (err) {
        // Another reader published it first; fill in whatever it lacks.
        if (lstatOrNull(extractRoot) === null) throw err;
      }
    }
    if (!lstatOrNull(extractRoot)?.isDirectory()) {
      throw new Error(`contracts cache entry ${extractRoot} is not a folder; refusing to use it`);
    }

    const wanted = listTree(stage);
    const types = new Map(wanted.map((item) => [item.rel, item.isDirectory]));
    for (const found of listTree(extractRoot)) {
      if (types.get(found.rel) !== found.isDirectory) {
        throw new Error(
          `contracts cache entry ${extractRoot} holds ${found.rel}, which the package does not; refusing to touch it`,
        );
      }
    }
    for (const { rel, isDirectory } of wanted) {
      const target = path.join(extractRoot, rel);
      if (isDirectory) {
        mkdirSync(target, { recursive: true });
        continue;
      }
      const source = path.join(stage, rel);
      const wantedSha = sha256File(source);
      const present = lstatOrNull(target) !== null;
      if (present && sha256File(target) === wantedSha) continue;
      try {
        renameSync(source, target);
      } catch (err) {
        // Windows will not replace a file that is open; another process that
        // already put the right one there has done this step.
        if (lstatOrNull(target)?.isFile() && sha256File(target) === wantedSha) continue;
        throw err;
      }
      if (present) {
        process.stderr.write(`contracts cache: replaced ${target}, which differed from the package\n`);
      }
    }
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

/**
 * Verify a pinned package's tarball digest, extract into a digest-keyed cache
 * directory unless an intact extraction is there, and verify embedded
 * `CHECKSUMS` and all pinned file digests.
 *
 * @param {string} pkgName
 * @param {string} [repoRoot]
 * @param {{ cacheRoot?: string }} [opts]
 * @returns {{ pkgDir: string, entry: PinnedPackage, checksums: Map<string, string> }}
 */
export function ensureExtractedPackage(pkgName, repoRoot = REPO_ROOT, opts = {}) {
  const lock = readContractLock(repoRoot);
  const entry = lock.packages[pkgName];
  if (!entry) {
    throw new Error(`package ${pkgName} is not pinned in ${LOCKFILE_REL}`);
  }
  if (!SHA256_RE.test(entry.tarball_sha256)) {
    throw new Error(`invalid tarball_sha256 for ${pkgName} in ${LOCKFILE_REL}`);
  }
  if (!SHA256_RE.test(entry.checksums_sha256)) {
    throw new Error(`invalid checksums_sha256 for ${pkgName} in ${LOCKFILE_REL}`);
  }

  const tarballPath = path.join(repoRoot, PACKAGES_DIR_REL, entry.tarball);
  if (!existsSync(tarballPath)) {
    throw new Error(`missing locked tarball for ${pkgName}: ${path.join(PACKAGES_DIR_REL, entry.tarball)}`);
  }
  const actualTarballSha = sha256File(tarballPath);
  if (actualTarballSha !== entry.tarball_sha256) {
    throw new Error(
      `tarball SHA-256 mismatch for ${pkgName}: expected ${entry.tarball_sha256}, got ${actualTarballSha}`,
    );
  }

  const cacheRoot = opts.cacheRoot ?? defaultCacheRoot();
  requireOwnCacheRoot(cacheRoot);
  const extractRoot = path.join(cacheRoot, entry.tarball_sha256);
  const pkgDir = path.join(extractRoot, "package");

  if (!extractionIsIntact(extractRoot, entry.checksums_sha256)) {
    extractPackage(tarballPath, cacheRoot, entry.tarball_sha256);
  }

  const checksumsPath = path.join(pkgDir, "CHECKSUMS");
  if (!existsSync(checksumsPath)) {
    throw new Error(`extracted package ${pkgName} is missing CHECKSUMS`);
  }
  const checksumsBytes = readFileSync(checksumsPath);
  const actualChecksumsSha = sha256Hex(checksumsBytes);
  if (actualChecksumsSha !== entry.checksums_sha256) {
    throw new Error(
      `CHECKSUMS SHA-256 mismatch for ${pkgName}: expected ${entry.checksums_sha256}, got ${actualChecksumsSha}`,
    );
  }

  const checksums = parseChecksumsText(checksumsBytes.toString("utf8"));
  for (const [rel, expectedSha] of checksums.entries()) {
    const filePath = path.join(pkgDir, rel);
    if (!existsSync(filePath)) {
      throw new Error(`extracted package ${pkgName} is missing ${rel} listed in CHECKSUMS`);
    }
    const actualSha = sha256File(filePath);
    if (actualSha !== expectedSha) {
      throw new Error(`extracted file ${pkgName}:${rel} failed CHECKSUMS verification`);
    }
  }

  for (const [rel, spec] of Object.entries(entry.files)) {
    if (!SHA256_RE.test(spec.sha256)) {
      throw new Error(`invalid sha256 for ${pkgName}:${rel} in ${LOCKFILE_REL}`);
    }
    const pkgSha = checksums.get(rel);
    if (!pkgSha) {
      throw new Error(`pinned file ${pkgName}:${rel} is not present in package CHECKSUMS`);
    }
    if (pkgSha !== spec.sha256) {
      throw new Error(
        `lockfile digest mismatch for ${pkgName}:${rel}: lock=${spec.sha256}, package=${pkgSha}`,
      );
    }
  }

  return { pkgDir, entry, checksums };
}

/**
 * Load a UTF-8 contract file directly from its SHA-256-verified pinned package.
 * Refuses any file that is not explicitly pinned in `contracts.lock.json`.
 *
 * @param {string} pkgName
 * @param {string} relPath
 * @param {string} [repoRoot]
 * @param {{ cacheRoot?: string }} [opts]
 * @returns {string}
 */
export function loadContractText(pkgName, relPath, repoRoot = REPO_ROOT, opts = {}) {
  const { pkgDir, entry } = ensureExtractedPackage(pkgName, repoRoot, opts);
  const spec = entry.files[relPath];
  if (!spec) {
    throw new Error(`unpinned contract file requested: ${pkgName}:${relPath}`);
  }
  const abs = path.join(pkgDir, relPath);
  const bytes = readFileSync(abs);
  const actualSha = sha256Hex(bytes);
  if (actualSha !== spec.sha256) {
    throw new Error(`digest mismatch reading ${pkgName}:${relPath}: expected ${spec.sha256}, got ${actualSha}`);
  }
  return bytes.toString("utf8");
}

/**
 * Load and parse a JSON contract directly from its SHA-256-verified pinned package.
 *
 * @template [T=unknown]
 * @param {string} pkgName
 * @param {string} relPath
 * @param {string} [repoRoot]
 * @param {{ cacheRoot?: string }} [opts]
 * @returns {T}
 */
export function loadContractJson(pkgName, relPath, repoRoot = REPO_ROOT, opts = {}) {
  return /** @type {T} */ (JSON.parse(loadContractText(pkgName, relPath, repoRoot, opts)));
}

/**
 * Verify every pinned contract package and every materialized consumer copy
 * listed in `contracts/packages/contracts.lock.json`.
 *
 * @param {string} [repoRoot]
 * @param {{ cacheRoot?: string }} [opts]
 * @returns {{ ok: boolean, errors: string[], verifiedFiles: number }}
 */
export function verifyPinnedConsumer(repoRoot = REPO_ROOT, opts = {}) {
  /** @type {string[]} */
  const errors = [];
  let verifiedFiles = 0;
  /** @type {ContractLock} */
  let lock;
  try {
    lock = readContractLock(repoRoot);
  } catch (err) {
    return { ok: false, errors: [err instanceof Error ? err.message : String(err)], verifiedFiles: 0 };
  }

  for (const [pkgName, entry] of Object.entries(lock.packages)) {
    try {
      ensureExtractedPackage(pkgName, repoRoot, opts);
    } catch (err) {
      errors.push(`${pkgName}: ${err instanceof Error ? err.message : String(err)}`);
      continue;
    }
    for (const [rel, spec] of Object.entries(entry.files)) {
      verifiedFiles += 1;
      if (!spec.consumer_path) continue;
      const consumerAbs = path.join(repoRoot, spec.consumer_path);
      if (!existsSync(consumerAbs)) {
        errors.push(`${spec.consumer_path} is missing (pinned from ${pkgName}:${rel})`);
        continue;
      }
      const actual = sha256File(consumerAbs);
      if (actual !== spec.sha256) {
        errors.push(
          `${spec.consumer_path} was altered or drifted from pinned ${pkgName}:${rel} (expected ${spec.sha256.slice(0, 12)}, got ${actual.slice(0, 12)})`,
        );
      }
    }
  }

  return { ok: errors.length === 0, errors, verifiedFiles };
}

/**
 * Verify `contracts/CHECKSUMS` covers every regular, non-hidden file in
 * `contracts/` (leaving no consumed contract untracked) and matches every file
 * byte for byte.
 *
 * @param {string} [repoRoot]
 * @returns {{ ok: boolean, errors: string[], count: number }}
 */
export function verifyLocalChecksums(repoRoot = REPO_ROOT) {
  const contractsDir = path.join(repoRoot, "contracts");
  const checksumsPath = path.join(contractsDir, "CHECKSUMS");
  if (!existsSync(checksumsPath)) {
    return { ok: false, errors: ["contracts/CHECKSUMS is missing"], count: 0 };
  }
  /** @type {Map<string, string>} */
  let recorded;
  try {
    recorded = parseChecksumsText(readFileSync(checksumsPath, "utf8"));
  } catch (err) {
    return { ok: false, errors: [err instanceof Error ? err.message : String(err)], count: 0 };
  }

  const onDisk = readdirSync(contractsDir, { withFileTypes: true })
    .filter((entry) => entry.isFile() && !entry.name.startsWith(".") && entry.name !== "CHECKSUMS")
    .map((entry) => entry.name)
    .sort();

  /** @type {string[]} */
  const errors = [];
  for (const name of onDisk) {
    const actual = sha256File(path.join(contractsDir, name));
    const expected = recorded.get(name);
    if (!expected) {
      errors.push(`contracts/${name} is untracked in contracts/CHECKSUMS (actual ${actual.slice(0, 12)})`);
    } else if (expected !== actual) {
      errors.push(`contracts/${name} differs from contracts/CHECKSUMS (recorded ${expected.slice(0, 12)}, actual ${actual.slice(0, 12)})`);
    }
  }
  const diskSet = new Set(onDisk);
  for (const name of recorded.keys()) {
    if (!diskSet.has(name)) {
      errors.push(`contracts/${name} is recorded in contracts/CHECKSUMS but does not exist on disk`);
    }
  }

  return { ok: errors.length === 0, errors, count: onDisk.length };
}
