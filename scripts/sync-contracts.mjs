#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Deterministically syncs every shared contract and protocol copy from its
 * single canonical owner (declared in `scripts/contract-ownership.json`) to
 * downstream consumer repositories and regenerates each consumer's
 * `contracts/CHECKSUMS` manifest (plus GitPulse's `VENDOR.json` contracts
 * entry) in one step.
 *
 * Exit: 0 synced (or already clean under --check) · 1 drift under --check or
 * missing canonical owner · 2 usage.
 */
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { CONTRACT_OWNERSHIP } from "./check-schema-parity.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { contractFiles, findSibling, LOCAL_OWNED_CONTRACTS, MANVI_OWNED_CONTRACTS } from "./vendor-crates.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** @typedef {import("./check-schema-parity.mjs").ContractRepo} ContractRepo */
/** @typedef {import("./check-schema-parity.mjs").ContractOwnershipMap} ContractOwnershipMap */

/**
 * @param {Buffer | string} content
 * @returns {string}
 */
function sha256(content) {
  return createHash("sha256").update(content).digest("hex");
}

/**
 * Parses a `CHECKSUMS` file into a map of filename -> sha256 digest and its
 * recorded name ordering. Refuses malformed lines or duplicate entries.
 *
 * @param {string} body
 * @returns {{ entries: Map<string, string>, order: string[] } | { error: string }}
 */
export function parseChecksums(body) {
  /** @type {Map<string, string>} */
  const entries = new Map();
  /** @type {string[]} */
  const order = [];
  const trimmed = body.replace(/\n+$/, "");
  if (trimmed === "") return { entries, order };
  const lines = trimmed.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const at = line.indexOf("  ");
    const digest = at < 0 ? "" : line.slice(0, at);
    const name = at < 0 ? "" : line.slice(at + 2);
    if (!/^[0-9a-f]{64}$/.test(digest) || name === "") {
      return { error: `CHECKSUMS line ${i + 1} is not "<sha256>  <name>": ${JSON.stringify(line)}` };
    }
    if (entries.has(name)) {
      return { error: `CHECKSUMS names ${name} twice` };
    }
    entries.set(name, digest);
    order.push(name);
  }
  return { entries, order };
}

/**
 * Lists every regular, non-hidden contract file in `contractsDir` excluding
 * `CHECKSUMS` itself. Refuses symbolic links.
 *
 * @param {string} contractsDir
 * @returns {string[]}
 */
export function listContractFiles(contractsDir) {
  /** @type {string[]} */
  const names = [];
  for (const name of readdirSync(contractsDir).sort()) {
    if (name.startsWith(".") || name === "CHECKSUMS") continue;
    const full = path.join(contractsDir, name);
    const info = lstatSync(full);
    if (info.isSymbolicLink()) throw new Error(`refusing symbolic link: ${full}`);
    if (info.isFile()) names.push(name);
  }
  return names;
}

/**
 * Renders a deterministic `CHECKSUMS` body for all regular, non-hidden files
 * in `contractsDir` (excluding `CHECKSUMS`). Existing recorded entries keep
 * their order; any newly tracked files are appended in sorted order.
 *
 * @param {string} contractsDir
 * @param {string} [existingBody]
 * @returns {string}
 */
export function renderChecksums(contractsDir, existingBody = "") {
  const names = listContractFiles(contractsDir);
  /** @type {Map<string, number>} */
  const position = new Map();
  const parsed = parseChecksums(existingBody);
  if (!("error" in parsed)) {
    parsed.order.forEach((name, idx) => position.set(name, idx));
  }
  names.sort((a, b) => {
    const pa = position.get(a);
    const pb = position.get(b);
    if (pa !== undefined && pb !== undefined) return pa - pb;
    if (pa !== undefined) return -1;
    if (pb !== undefined) return 1;
    return a.localeCompare(b);
  });
  return names
    .map((name) => `${sha256(readFileSync(path.join(contractsDir, name)))}  ${name}\n`)
    .join("");
}

/**
 * Verifies that `contractsDir/CHECKSUMS` exists, parses cleanly, lists every
 * regular non-hidden file in `contractsDir` (no unlisted files), has no
 * dangling entries, and matches every file's SHA-256 digest.
 *
 * @param {string} contractsDir
 * @returns {string[]} list of problems (empty when clean)
 */
export function verifyChecksumsCompleteness(contractsDir) {
  const checksumsPath = path.join(contractsDir, "CHECKSUMS");
  if (!existsSync(checksumsPath)) return [`${checksumsPath}: missing`];
  const parsed = parseChecksums(readFileSync(checksumsPath, "utf8"));
  if ("error" in parsed) return [parsed.error];
  const onDisk = listContractFiles(contractsDir);
  /** @type {string[]} */
  const problems = [];
  for (const name of onDisk) {
    const actual = sha256(readFileSync(path.join(contractsDir, name)));
    const recorded = parsed.entries.get(name);
    if (recorded === undefined) {
      problems.push(`contracts/CHECKSUMS: ${name}: not recorded (actual ${actual})`);
    } else if (recorded !== actual) {
      problems.push(`contracts/CHECKSUMS: ${name}: recorded ${recorded}, actual ${actual}`);
    }
  }
  const onDiskSet = new Set(onDisk);
  for (const name of parsed.entries.keys()) {
    if (!onDiskSet.has(name)) {
      problems.push(`contracts/CHECKSUMS: ${name}: recorded but no such contract file`);
    }
  }
  return problems.sort();
}

/**
 * Writes `content` to `dest` atomically via a sibling temp file.
 *
 * @param {string} dest
 * @param {Buffer | string} content
 */
function writeAtomic(dest, content) {
  mkdirSync(path.dirname(dest), { recursive: true });
  const temp = path.join(path.dirname(dest), `.${path.basename(dest)}.syncing-${process.pid}`);
  writeFileSync(temp, content);
  renameSync(temp, dest);
}

/**
 * @param {string} repoDir
 * @returns {string | null}
 */
function gitHead(repoDir) {
  const out = spawnSync("git", ["rev-parse", "HEAD"], { cwd: repoDir, encoding: "utf8", timeout: 15_000 });
  const rev = String(out.stdout ?? "").trim();
  return out.status === 0 && /^[0-9a-f]{40}$/.test(rev) ? rev : null;
}

/**
 * Refreshes `GitPulse/src-tauri/vendored/VENDOR.json`'s `contracts` section
 * from DevCouncil's `backend/contracts/` without touching any vendored crate.
 *
 * @param {string} gitpulseRoot
 * @param {string} devcouncilRoot
 * @param {boolean} checkOnly
 * @returns {boolean} true if VENDOR.json changed (or would change under checkOnly)
 */
function syncVendorContractsManifest(gitpulseRoot, devcouncilRoot, checkOnly) {
  const manifestPath = path.join(gitpulseRoot, "src-tauri", "vendored", "VENDOR.json");
  const upstreamDir = path.join(devcouncilRoot, "backend", "contracts");
  if (!existsSync(manifestPath) || !existsSync(upstreamDir)) return false;
  const upstreamFiles = contractFiles(upstreamDir);
  if (!upstreamFiles || Object.keys(upstreamFiles).length === 0) return false;
  const raw = readFileSync(manifestPath, "utf8");
  const manifest = JSON.parse(raw);
  const head = gitHead(devcouncilRoot) ?? manifest.contracts?.origin?.commit ?? "";
  const nextContracts = {
    origin: {
      repo: "devcouncil",
      root_env: "GITPULSE_DEVCOUNCIL_ROOT",
      path: "backend/contracts",
      commit: head,
    },
    files: upstreamFiles,
  };
  manifest.contracts = nextContracts;
  const nextRaw = `${JSON.stringify(manifest, null, 2)}\n`;
  if (nextRaw === raw) return false;
  if (!checkOnly) writeAtomic(manifestPath, nextRaw);
  return true;
}

/**
 * @param {string} name
 * @param {string | undefined} override
 * @param {string} repoRoot
 */
function resolveCheckout(name, override, repoRoot) {
  const found = override ?? findSibling(name, repoRoot);
  return existsSync(found) ? found : null;
}

/**
 * Syncs all shared contracts declared in `ownership` from their canonical
 * owners to present consumer checkouts, regenerates `contracts/CHECKSUMS` in
 * each synced consumer repo, and updates GitPulse's `VENDOR.json` contracts
 * manifest.
 *
 * @param {{
 *   checkouts: Partial<Record<ContractRepo, string | null>>,
 *   ownership?: ContractOwnershipMap,
 *   checkOnly?: boolean,
 *   repos?: Set<ContractRepo> | null,
 * }} options
 * @returns {{
 *   ok: boolean,
 *   updated: string[],
 *   unchanged: string[],
 *   checksumsUpdated: string[],
 *   absent: string[],
 *   errors: string[],
 * }}
 */
export function syncContracts({
  checkouts,
  ownership = CONTRACT_OWNERSHIP,
  checkOnly = false,
  repos = null,
}) {
  /** @type {string[]} */
  const updated = [];
  /** @type {string[]} */
  const unchanged = [];
  /** @type {string[]} */
  const checksumsUpdated = [];
  /** @type {string[]} */
  const absent = [];
  /** @type {string[]} */
  const errors = [];
  /** @type {Set<ContractRepo>} */
  const touchedRepos = new Set();

  for (const entry of ownership.contracts) {
    const ownerCheckout = checkouts[entry.owner.repo] ?? null;
    for (const consumer of entry.consumers) {
      if (repos !== null && !repos.has(consumer.repo)) continue;
      const consumerCheckout = checkouts[consumer.repo] ?? null;
      const label = `${consumer.repo}:${consumer.path}`;
      if (ownerCheckout === null) {
        errors.push(`${label}: canonical owner ${entry.owner.repo} checkout not found`);
        continue;
      }
      if (consumerCheckout === null) {
        absent.push(`${label}: ${consumer.repo} checkout not found`);
        continue;
      }
      const src = path.join(ownerCheckout, entry.owner.path);
      if (!existsSync(src)) {
        errors.push(`${label}: canonical owner file ${src} is missing`);
        continue;
      }
      const dst = path.join(consumerCheckout, consumer.path);
      const srcBytes = readFileSync(src);
      const dstBytes = existsSync(dst) ? readFileSync(dst) : null;
      touchedRepos.add(consumer.repo);
      if (dstBytes !== null && dstBytes.equals(srcBytes)) {
        unchanged.push(label);
      } else {
        updated.push(label);
        if (!checkOnly) writeAtomic(dst, srcBytes);
      }
    }
  }

  for (const repo of [...touchedRepos].sort()) {
    const root = checkouts[repo];
    if (!root) continue;
    const contractsDir = path.join(root, "contracts");
    if (!existsSync(contractsDir)) continue;
    const checksumsPath = path.join(contractsDir, "CHECKSUMS");
    const existing = existsSync(checksumsPath) ? readFileSync(checksumsPath, "utf8") : "";
    const rendered = renderChecksums(contractsDir, existing);
    if (rendered !== existing) {
      checksumsUpdated.push(`${repo}:contracts/CHECKSUMS`);
      if (!checkOnly) writeAtomic(checksumsPath, rendered);
    }
  }

  const gitpulseRoot = checkouts.GitPulse ?? null;
  const devcouncilRoot = checkouts.DevCouncil ?? null;
  if (gitpulseRoot && devcouncilRoot && (repos === null || repos.has("GitPulse"))) {
    // Ensure GitPulse/contracts/CHECKSUMS keeps DevCouncil entries first and
    // non-DevCouncil entries after, and keep VENDOR.json contracts aligned.
    const vendorChanged = syncVendorContractsManifest(gitpulseRoot, devcouncilRoot, checkOnly);
    if (vendorChanged) {
      checksumsUpdated.push("GitPulse:src-tauri/vendored/VENDOR.json");
    }
  }

  const ok = errors.length === 0 && (!checkOnly || (updated.length === 0 && checksumsUpdated.length === 0));
  return { ok, updated, unchanged, checksumsUpdated, absent, errors };
}

/**
 * Helper exported for tests: whether a contract file name in GitPulse is not
 * owned by DevCouncil.
 * @param {string} name
 */
export function isNonDevCouncilContract(name) {
  return LOCAL_OWNED_CONTRACTS.has(name) || MANVI_OWNED_CONTRACTS.has(name);
}

export function usage() {
  return formatUsage({
    name: "sync-contracts",
    summary: "Sync shared contract and protocol copies from their canonical owners and regenerate CHECKSUMS manifests.",
    flags: [
      { flag: "--check", description: "Verify copies and CHECKSUMS without writing any files" },
      { flag: "--repo <name>", description: "Limit syncing to one consumer repo (Manvi or GitPulse); repeatable" },
      { flag: "--json", description: "Emit machine-readable JSON output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 synced or clean · 1 drift under --check or unreadable owner · 2 usage",
  });
}

/**
 * @param {string[]} argv
 * @returns {{ checkOnly: boolean, json: boolean, repos: Set<ContractRepo> | null } | { error: string }}
 */
export function parseArgs(argv) {
  let checkOnly = false;
  let json = false;
  /** @type {Set<ContractRepo> | null} */
  let repos = null;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--check") checkOnly = true;
    else if (arg === "--json") json = true;
    else if (arg === "--repo" && argv[i + 1]) {
      const value = argv[++i];
      if (value !== "Manvi" && value !== "GitPulse") {
        return { error: `--repo must be Manvi or GitPulse, got ${JSON.stringify(value)}` };
      }
      if (repos === null) repos = new Set();
      repos.add(value);
    } else {
      return { error: `unknown option ${JSON.stringify(arg)}` };
    }
  }
  return { checkOnly, json, repos };
}

/**
 * @param {string[]} [argv]
 * @param {NodeJS.ProcessEnv} [env]
 */
export function main(argv = process.argv.slice(2), env = process.env) {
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
  const checkouts = {
    DevCouncil: resolveCheckout("DevCouncil", env.WAYLODE_DEVCOUNCIL_ROOT ?? env.GITPULSE_DEVCOUNCIL_ROOT, REPO_ROOT),
    Manvi: resolveCheckout("Manvi", env.WAYLODE_MANVI_ROOT ?? env.GITPULSE_MANVI_ROOT, REPO_ROOT),
    GitPulse: REPO_ROOT,
  };
  const result = syncContracts({ checkouts, checkOnly: args.checkOnly, repos: args.repos });
  if (args.json) {
    console.log(JSON.stringify(result));
    return result.ok ? 0 : 1;
  }
  const verb = args.checkOnly ? "would update" : "updated";
  for (const item of result.updated) console.log(`  ${verb.padEnd(14)} ${item}`);
  for (const item of result.checksumsUpdated) console.log(`  ${verb.padEnd(14)} ${item}`);
  for (const item of result.absent) console.log(`  ${"absent".padEnd(14)} ${item}`);
  for (const item of result.errors) console.error(`  ${"error".padEnd(14)} ${item}`);
  console.log(
    `${result.ok ? "OK" : "FAIL"}: ${result.updated.length} ${verb}, ${result.checksumsUpdated.length} manifest(s) ${verb}, ${result.unchanged.length} unchanged, ${result.absent.length} absent, ${result.errors.length} error(s)`,
  );
  return result.ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
