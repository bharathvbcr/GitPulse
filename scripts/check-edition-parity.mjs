#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Automated cross-repo edition & UI parity check between GitPulse (Primary OSS)
 * and GitPulse-labs (Labs), modeled on `scripts/check-schema-parity.mjs`.
 *
 * Modes:
 * - `--mode primary` (public GitPulse):
 *   1. `contracts/edition-boundary.schema.json` (and `contracts/public-boundary-denylist.json`)
 *      match their recorded SHA-256 in `contracts/CHECKSUMS` (and the spec copy).
 *   2. Every Labs-only path in `contracts/public-boundary-denylist.json` is absent.
 *      That file is published, so it holds the SHA-256 of each path, never a name.
 *   3. Static source scan confirms no proprietary Labs crate names, Tauri command IDs,
 *      or internal Labs domains exist in Primary source directories.
 *   4. Rust `Tier::as_str` in `src-tauri/src/remote/config.rs` matches all wire tiers.
 * - `--mode labs` (GitPulse-labs):
 *   1. `contracts/edition-boundary.schema.json` matches `contracts/CHECKSUMS` and spec copy.
 *   2. Rust `RelayCapability` and `Tier::as_str` match `edition-boundary.schema.json` 1-to-1.
 *   3. Rust `src-tauri/src/features/registry.rs` settings surfaces match `src/lib/features/client.ts`.
 *   4. Sibling `contracts/edition-boundary.schema.json` is byte-for-byte identical.
 *   5. Every Labs-only path in `GitPulse-labs` is covered by `contracts/public-boundary-denylist.json`
 *      with no stale entries.
 *   6. Every differing shared `src/**\/*.svelte` component is in `contracts/svelte-parity-allowlist.json`
 *      with no stale allowlist entries.
 *   7. Sibling `distribution/install.sh` and `distribution/install.ps1` are byte-for-byte identical.
 *
 * Pass `--require-sibling` in CI so a missing sibling checkout fails closed
 * (`unverifiable`, exit 1) instead of reporting `absent` and exiting 0.
 *
 * Exit: 0 every present check matches · 1 a check is stale, unverifiable, or required-absent · 2 usage.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { rustConstant, withoutComments } from "./check-schema-parity.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const EDITION_CONTRACT_REL = path.join("contracts", "edition-boundary.schema.json");
export const SPEC_CONTRACT_REL = path.join(
  "specs",
  "003-primary-and-labs-editions",
  "contracts",
  "edition-boundary.schema.json",
);
export const CHECKSUMS_REL = path.join("contracts", "CHECKSUMS");
export const ALLOWLIST_REL = path.join("contracts", "svelte-parity-allowlist.json");
export const DENYLIST_REL = path.join("contracts", "public-boundary-denylist.json");
export const LABS_FORBIDDEN_OSS_LICENSE_FILES = Object.freeze(["LICENSE-MIT", "LICENSE-APACHE"]);
export const PRIMARY_FORBIDDEN_LABS_DIRS = Object.freeze([
  "cloud",
  "src-tauri/src/account",
  "src-tauri/src/team",
]);
export const PRIMARY_REQUIRED_OSS_LICENSE_FILES = Object.freeze([
  "LICENSE",
  "LICENSE-MIT",
  "LICENSE-APACHE",
]);
export const DC_STORE_CARGO_REL = path.join("src-tauri", "vendored", "dc-store", "Cargo.toml");
export const DC_STORE_WORKBENCH_REL = path.join(
  "src-tauri",
  "vendored",
  "dc-store",
  "src",
  "workbench",
  "mod.rs",
);
export const DC_STORE_LIB_REL = path.join("src-tauri", "vendored", "dc-store", "src", "lib.rs");
/** DevCouncil's declaration of the schema numbers it owns, taken byte for byte
 *  from DevCouncil `protocols/schema-versions/v1.json` at the vendored commit. */
export const SCHEMA_VERSIONS_REL = path.join("protocols", "schema-versions", "v1.json");
export const INSTALLER_PARITY_RELS = Object.freeze([
  path.join("distribution", "install.sh"),
  path.join("distribution", "install.ps1"),
]);

/** @typedef {"match" | "stale" | "unverifiable" | "absent"} Verdict */
/** @typedef {"primary" | "labs"} Mode */
/** @typedef {{ reader: string, verdict: Verdict, detail: string }} Row */

/** @param {Buffer} bytes */
function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

/**
 * Parses `contracts/CHECKSUMS` into a filename -> sha256 map.
 * @param {string} text
 * @returns {Map<string, string>}
 */
export function parseChecksums(text) {
  const map = new Map();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const parts = line.split(/\s{2,}/);
    if (parts.length === 2) {
      map.set(parts[1], parts[0]);
    }
  }
  return map;
}

/**
 * Extracts all capability strings from `contracts/edition-boundary.schema.json`
 * (`examples[0].wire_tiers[*].capabilities`) and returns a Map of cap -> tier_id.
 * @param {string} jsonText
 * @returns {{ tiers: string[], capabilities: Map<string, string> }}
 */
export function parseEditionSchemaCapabilities(jsonText) {
  const doc = JSON.parse(jsonText);
  const wireTiers = doc?.examples?.[0]?.wire_tiers;
  if (!Array.isArray(wireTiers) || wireTiers.length === 0) {
    throw new Error("edition-boundary.schema.json missing examples[0].wire_tiers");
  }
  /** @type {string[]} */
  const tiers = [];
  /** @type {Map<string, string>} */
  const capabilities = new Map();
  for (const tier of wireTiers) {
    if (typeof tier?.tier_id !== "string") {
      throw new Error("wire_tiers entry missing tier_id");
    }
    tiers.push(tier.tier_id);
    if (Array.isArray(tier.capabilities)) {
      for (const cap of tier.capabilities) {
        if (typeof cap !== "string") throw new Error(`non-string capability in tier ${tier.tier_id}`);
        capabilities.set(cap, tier.tier_id);
      }
    }
  }
  return { tiers, capabilities };
}

/**
 * Extracts the `{ ... }` body of the first `match` inside `fnName` within `implRe`.
 * @param {string} code
 * @param {RegExp} implRe
 * @param {string} fnName
 * @returns {string | null}
 */
function extractMatchBody(code, implRe, fnName) {
  const implIdx = code.search(implRe);
  if (implIdx === -1) return null;
  const fnIdx = code.indexOf(`fn ${fnName}`, implIdx);
  if (fnIdx === -1) return null;
  const matchIdx = code.indexOf("match", fnIdx);
  if (matchIdx === -1) return null;
  const openBrace = code.indexOf("{", matchIdx);
  if (openBrace === -1) return null;
  let depth = 0;
  let end = openBrace;
  for (let i = openBrace; i < code.length; i++) {
    if (code[i] === "{") depth++;
    else if (code[i] === "}") {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  return code.slice(openBrace + 1, end);
}

/**
 * Extracts `Tier::<Variant> => "<wire>"` mappings from `impl Tier { fn as_str(...) }`.
 * @param {string} rustSource
 * @returns {Map<string, string>}
 */
export function parseRustTierWireNames(rustSource) {
  const code = withoutComments(rustSource);
  const body = extractMatchBody(code, /\bimpl\s+Tier\b/, "as_str");
  const out = new Map();
  if (!body) return out;
  for (const m of body.matchAll(/(?:Tier|Self)::([A-Za-z0-9_]+)\s*=>\s*"([^"]+)"/g)) {
    out.set(m[1], m[2]);
  }
  return out;
}

/**
 * Extracts `RelayCapability::as_str` string values from `src-tauri/src/remote/config.rs`,
 * or returns `null` when `enum RelayCapability` is not declared in this repo (Primary core).
 * @param {string} rustSource
 * @returns {string[] | null}
 */
export function parseRustRelayCapabilities(rustSource) {
  const code = withoutComments(rustSource);
  if (!/\benum\s+RelayCapability\b/.test(code)) return null;
  const body = extractMatchBody(code, /\bimpl\s+RelayCapability\b/, "as_str");
  if (!body) return [];
  return [...body.matchAll(/=>\s*"([^"]+)"/g)].map((m) => m[1]);
}

/**
 * Extracts `capability_wire_name -> tier_wire_name` from `impl RelayCapability`
 * (`as_str` + `minimum_tier`) combined with `Tier::as_str`.
 * Returns `null` when `enum RelayCapability` is not declared (Primary core).
 * @param {string} rustSource
 * @returns {{ capToTier: Map<string, string>, unmapped: string[] } | null}
 */
export function parseRustRelayCapabilityTiers(rustSource) {
  const code = withoutComments(rustSource);
  if (!/\benum\s+RelayCapability\b/.test(code)) return null;
  const tierWire = parseRustTierWireNames(rustSource);
  const asStrBody = extractMatchBody(code, /\bimpl\s+RelayCapability\b/, "as_str") ?? "";
  const variantToCap = new Map();
  for (const m of asStrBody.matchAll(/(?:Self|RelayCapability)::([A-Za-z0-9_]+)\s*=>\s*"([^"]+)"/g)) {
    variantToCap.set(m[1], m[2]);
  }
  const minTierBody = extractMatchBody(code, /\bimpl\s+RelayCapability\b/, "minimum_tier") ?? "";
  const variantToTier = new Map();
  for (const arm of minTierBody.split(",")) {
    const arrowIdx = arm.indexOf("=>");
    if (arrowIdx === -1) continue;
    const lhs = arm.slice(0, arrowIdx);
    const rhs = arm.slice(arrowIdx + 2);
    const tierMatch = /Tier::([A-Za-z0-9_]+)/.exec(rhs);
    if (!tierMatch) continue;
    const wire = tierWire.get(tierMatch[1]);
    if (!wire) continue;
    for (const v of lhs.matchAll(/(?:Self|RelayCapability)::([A-Za-z0-9_]+)/g)) {
      variantToTier.set(v[1], wire);
    }
  }
  /** @type {Map<string, string>} */
  const capToTier = new Map();
  /** @type {string[]} */
  const unmapped = [];
  for (const [variant, cap] of variantToCap.entries()) {
    const tier = variantToTier.get(variant);
    if (tier) capToTier.set(cap, tier);
    else unmapped.push(cap);
  }
  return { capToTier, unmapped };
}

/**
 * Extracts `FeatureDef { id, settings: &[...] }` from `src-tauri/src/features/registry.rs`.
 * @param {string} rustSource
 * @returns {Map<string, string[]>}
 */
export function parseRustFeatureSettings(rustSource) {
  const code = withoutComments(rustSource);
  const out = new Map();
  const blockRe = /FeatureDef\s*\{([^}]*)\}/g;
  for (const match of code.matchAll(blockRe)) {
    const body = match[1];
    const idMatch = /\bid:\s*"([^"]+)"/.exec(body);
    if (!idMatch) continue;
    const settingsMatch = /\bsettings:\s*&\[([^\]]*)\]/.exec(body);
    const settings = settingsMatch
      ? [...settingsMatch[1].matchAll(/"([^"]+)"/g)].map((m) => m[1])
      : [];
    out.set(idMatch[1], settings);
  }
  return out;
}

/**
 * Extracts `{ id: "...", ..., surfaces: { ... } }` from `src/lib/features/client.ts`.
 * @param {string} tsSource
 * @returns {Map<string, string[]>}
 */
export function parseTsFeatureSettings(tsSource) {
  const out = new Map();
  const blockRe = /\bid:\s*"([^"]+)"[^{}]*\bsurfaces:\s*\{([^}]*)\}/g;
  for (const match of tsSource.matchAll(blockRe)) {
    const id = match[1];
    const surfacesBody = match[2];
    const settingsMatch = /\bsettings:\s*\[([^\]]*)\]/.exec(surfacesBody);
    const settings = settingsMatch
      ? [...settingsMatch[1].matchAll(/"([^"]+)"/g)].map((m) => m[1])
      : [];
    out.set(id, settings);
  }
  return out;
}

/**
 * Walks `dir` and returns POSIX-normalized relative paths of all `.svelte` files.
 * @param {string} root
 * @param {string} [sub]
 * @returns {string[]}
 */
function listSvelteFiles(root, sub = "src") {
  const start = path.join(root, sub);
  if (!existsSync(start)) return [];
  /** @type {string[]} */
  const out = [];
  /** @param {string} dir */
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile() && entry.name.endsWith(".svelte")) {
        out.push(path.relative(root, full).split(path.sep).join("/"));
      }
    }
  };
  walk(start);
  return out.sort();
}

/**
 * Checks local `contracts/edition-boundary.schema.json` against `contracts/CHECKSUMS`
 * and against the spec copy. Also validates `contracts/public-boundary-denylist.json`
 * checksum when that file is present.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkLocalContractChecksum(repoRoot) {
  const reader = "contracts/edition-boundary.schema.json (local checksum)";
  const contractPath = path.join(repoRoot, EDITION_CONTRACT_REL);
  const checksumsPath = path.join(repoRoot, CHECKSUMS_REL);
  if (!existsSync(contractPath)) {
    return { reader, verdict: "unverifiable", detail: `${EDITION_CONTRACT_REL} is missing` };
  }
  if (!existsSync(checksumsPath)) {
    return { reader, verdict: "unverifiable", detail: `${CHECKSUMS_REL} is missing` };
  }
  const contractBytes = readFileSync(contractPath);
  const actualHash = sha256Hex(contractBytes);
  const checksums = parseChecksums(readFileSync(checksumsPath, "utf8"));
  const recordedHash = checksums.get("edition-boundary.schema.json");
  if (!recordedHash) {
    return { reader, verdict: "stale", detail: "edition-boundary.schema.json missing from contracts/CHECKSUMS" };
  }
  if (actualHash !== recordedHash) {
    return {
      reader,
      verdict: "stale",
      detail: `SHA-256 ${actualHash.slice(0, 12)} differs from CHECKSUMS ${recordedHash.slice(0, 12)}`,
    };
  }
  const specPath = path.join(repoRoot, SPEC_CONTRACT_REL);
  if (!existsSync(specPath)) {
    return {
      reader,
      verdict: "unverifiable",
      detail: `${SPEC_CONTRACT_REL} is missing`,
    };
  }
  if (!contractBytes.equals(readFileSync(specPath))) {
    return {
      reader,
      verdict: "stale",
      detail: `${EDITION_CONTRACT_REL} differs from ${SPEC_CONTRACT_REL}`,
    };
  }
  const denylistPath = path.join(repoRoot, DENYLIST_REL);
  if (existsSync(denylistPath)) {
    const denyHash = sha256Hex(readFileSync(denylistPath));
    const recordedDenyHash = checksums.get("public-boundary-denylist.json");
    if (!recordedDenyHash) {
      return { reader, verdict: "stale", detail: "public-boundary-denylist.json missing from contracts/CHECKSUMS" };
    }
    if (denyHash !== recordedDenyHash) {
      return {
        reader,
        verdict: "stale",
        detail: `public-boundary-denylist.json SHA-256 ${denyHash.slice(0, 12)} differs from CHECKSUMS ${recordedDenyHash.slice(0, 12)}`,
      };
    }
  }
  return { reader, verdict: "match", detail: `sha256 ${actualHash.slice(0, 12)}` };
}

const DENYLIST_IGNORED_DIRS = new Set([
  ".git",
  "node_modules",
  "target",
  "dist",
  "build",
  ".svelte-kit",
  ".cache",
  "coverage",
  ".turbo",
  ".next",
  ".expo",
  ".vite",
  "test-results",
  "playwright-report",
  "__pycache__",
  ".venv",
]);

const DENYLIST_IGNORED_FILES = new Set([".DS_Store", "Thumbs.db"]);

const SYMBOL_SCAN_SOURCE_DIRS = [
  "src",
  path.join("src-tauri", "src"),
  path.join("src-tauri", "tests"),
  "crates",
  path.join("src-tauri", "crates"),
  "apps",
  "go",
  "harness",
  "packages",
  "plugins",
];
const SYMBOL_SCAN_MANIFESTS = ["Cargo.toml", path.join("src-tauri", "Cargo.toml")];
const SYMBOL_SCAN_EXTENSIONS = new Set([
  ".rs", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".svelte", ".toml", ".go", ".py", ".sh", ".html",
]);
const SYMBOL_SCAN_SKIP_DIRS = new Set([...DENYLIST_IGNORED_DIRS, "fixtures", "testdata"]);

/** @type {Array<{ category: string, pattern: RegExp }>} */
export const LABS_SYMBOL_PATTERNS = [
  // Proprietary Labs crate names (hyphenated Cargo names and Rust module paths)
  { category: "labs-crate", pattern: /\bwaylode-mobile-ssh\b/ },
  { category: "labs-crate", pattern: /\bwaylode_mobile_ssh\b/ },
  { category: "labs-crate", pattern: /\bwaylode-ptyd-client\b/ },
  { category: "labs-crate", pattern: /\bwaylode_ptyd_client\b/ },
  { category: "labs-crate", pattern: /\bwaylode-ptyd-proto\b/ },
  { category: "labs-crate", pattern: /\bwaylode_ptyd_proto\b/ },
  { category: "labs-crate", pattern: /\bwaylode-grant-panel\b/ },
  { category: "labs-crate", pattern: /\bwaylode_grant_panel\b/ },
  { category: "labs-crate", pattern: /\bwaylode-session\b/ },
  { category: "labs-crate", pattern: /\bwaylode_session::/ },
  { category: "labs-crate", pattern: /\bwaylode-term-render\b/ },
  { category: "labs-crate", pattern: /\bwaylode_term_render\b/ },
  // Proprietary Labs Tauri command identifiers
  { category: "labs-tauri-cmd", pattern: /\bcmd_account_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_team_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_vault_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_email_(?:sync|source)[a-z0-9_]*\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_mobile_pair_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_connector_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_settings_sync_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_task_share_[a-z0-9_]+\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_features_list\b/ },
  { category: "labs-tauri-cmd", pattern: /\bcmd_feature_set_[a-z0-9_]+\b/ },
  {
    category: "labs-tauri-cmd",
    pattern: /\bcmd_sync_(?:status|setup_first_device|request_pairing|pairing_status|approve_pairing|reject_pairing|revoke_device|list_devices|rotate_key)\b/,
  },
  // Internal Labs domains
  { category: "labs-domain", pattern: /\brelay\.waylode\.dev\b/ },
  { category: "labs-domain", pattern: /\blabs\.waylode\.dev\b/ },
  { category: "labs-domain", pattern: /\bcredits\.waylode\.dev\b/ },
  { category: "labs-domain", pattern: /\bapi\.waylode\.dev\b/ },
  { category: "labs-domain", pattern: /\bcloud\.waylode\.dev\b/ },
  { category: "labs-domain", pattern: /\brelay\.lapi\.day\b/ },
];

/**
 * Walks a repository root and collects POSIX-normalized relative file paths
 * and ancestor directory paths, skipping build/VCS artifacts.
 * @param {string} root
 * @returns {{ files: Set<string>, dirs: Set<string> }}
 */
function walkRepoTree(root) {
  /** @type {Set<string>} */
  const files = new Set();
  /** @type {Set<string>} */
  const dirs = new Set();
  /** @param {string} dir @param {string} relPrefix */
  const walk = (dir, relPrefix) => {
    for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
      if (entry.isDirectory()) {
        if (DENYLIST_IGNORED_DIRS.has(entry.name)) continue;
        const rel = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
        walk(path.join(dir, entry.name), rel);
      } else if (entry.isFile() || entry.isSymbolicLink()) {
        if (DENYLIST_IGNORED_FILES.has(entry.name)) continue;
        const rel = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
        files.add(rel);
        const parts = rel.split("/");
        for (let i = 1; i < parts.length; i++) {
          dirs.add(parts.slice(0, i).join("/"));
        }
      }
    }
  };
  if (existsSync(root)) walk(root, "");
  return { files, dirs };
}

/**
 * Every file and symlink under `root` except Git's own. Build output counts: a
 * tree without Git has no ignore rules to keep it from being published.
 * @param {string} root
 * @param {string} [prefix]
 * @returns {string[]}
 */
function listAllFiles(root, prefix = "") {
  return readdirSync(path.join(root, prefix), { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1)).flatMap((entry) => {
    if (entry.name === ".git") return [];
    const rel = `${prefix}${entry.name}`;
    return entry.isDirectory() ? listAllFiles(root, `${rel}/`) : [rel];
  });
}

/**
 * Files that would be published: tracked plus untracked-but-not-ignored in a Git
 * checkout, else every file on disk. Ignored local state never trips the check.
 * @param {string} root
 * @returns {string[]}
 */
function publishableFiles(root) {
  if (!existsSync(path.join(root, ".git"))) return [...walkRepoTree(root).files];
  return execFileSync("git", ["-C", root, "ls-files", "-z", "--cached", "--others", "--exclude-standard"], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
    .split("\0")
    .filter(Boolean);
}

/** Top-level directories of the public repository. Adding one is a reviewed edit here. */
export const PRIMARY_TOP_LEVEL_DIRS = new Set([
  ".agents", ".cargo", ".claude", ".claude-plugin", ".devcontainer", ".devcouncil", ".githooks", ".github", ".gitpulse",
  "Casks", "LICENSES", "apps", "brand", "contracts", "crates", "distribution", "docs", "go", "harness", "packages", "plugins",
  "protocols", "public", "scripts", "specs", "src", "src-tauri", "tests", "wiki",
]);

/** Labs directory names, refused at any depth so that moving a tree does not hide it. */
const LABS_DIR_NAMES = new Set(["labs", "cloud", "portal", "companion"]);
const LABS_DIR_NAME_EXCEPTIONS = ["scripts/cloud/"];

/**
 * The path denylist only knows exact old paths. This refuses a Labs directory
 * that arrives under a new parent, or any top-level directory nobody reviewed.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkPrimaryTreeLayout(repoRoot) {
  const reader = "Primary directory layout";
  /** @type {Set<string>} */
  const problems = new Set();
  for (const rel of publishableFiles(repoRoot)) {
    const dirs = rel.split("/").slice(0, -1);
    if (dirs.length === 0) continue;
    if (!PRIMARY_TOP_LEVEL_DIRS.has(dirs[0])) problems.add(`${dirs[0]} (unreviewed top-level directory)`);
    if (LABS_DIR_NAME_EXCEPTIONS.some((prefix) => rel.startsWith(prefix))) continue;
    const at = dirs.findIndex((name) => LABS_DIR_NAMES.has(name.toLowerCase()));
    if (at !== -1) problems.add(`${dirs.slice(0, at + 1).join("/")} (Labs directory name)`);
  }
  if (problems.size > 0) {
    const list = [...problems].sort();
    return { reader, verdict: "stale", detail: `unexpected path(s) in Primary (${list.length}): ${list.slice(0, 5).join(", ")}` };
  }
  return { reader, verdict: "match", detail: "no Labs or unreviewed top-level directories" };
}

/**
 * Compares `labsRoot` against `primaryRoot` and returns the deterministic,
 * sorted list of collapsed Labs-only paths (collapsing any directory that does
 * not exist in `primaryRoot` to its shallowest Labs-only prefix).
 * @param {string} labsRoot
 * @param {string} primaryRoot
 * @returns {string[]}
 */
export function computeLabsOnlyPaths(labsRoot, primaryRoot) {
  const labs = walkRepoTree(labsRoot);
  const primary = walkRepoTree(primaryRoot);
  /** @type {Set<string>} */
  const collapsed = new Set();
  for (const rel of labs.files) {
    if (primary.files.has(rel)) continue;
    const parts = rel.split("/");
    let chosen = rel;
    for (let i = 1; i < parts.length; i++) {
      const dir = parts.slice(0, i).join("/");
      if (!primary.dirs.has(dir)) {
        chosen = dir;
        break;
      }
    }
    collapsed.add(chosen);
  }
  return [...collapsed].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

export const DENYLIST_SCHEMA_VERSION = 2;

/**
 * The form a Labs-only path takes in the published denylist: the SHA-256 of its
 * POSIX path relative to the repository root, in lower case: on macOS and Windows
 * another spelling is the same file. It keeps the names out of the file;
 * it does not stop someone who already suspects a name from testing it.
 * @param {string} rel
 * @returns {string}
 */
export function hashBoundaryPath(rel) {
  return sha256Hex(Buffer.from(rel.toLowerCase(), "utf8"));
}

/**
 * The published denylist for `paths`. Sorted by hash: the order of the names
 * would say which entries are neighbours.
 * @param {string[]} paths
 * @returns {string}
 */
export function buildDenylistJson(paths) {
  const doc = {
    $schema: "https://json-schema.org/draft/2020-12/schema",
    schema_version: DENYLIST_SCHEMA_VERSION,
    description:
      "SHA-256 of each lower-cased path, relative to the repository root, that must never exist in public Waylode Primary (GitPulse). An entry covers everything below it. Generated; do not edit by hand.",
    denied_path_sha256: [...new Set(paths.map(hashBoundaryPath))].sort(),
  };
  return `${JSON.stringify(doc, null, 2)}\n`;
}

/**
 * Reads the denylist, refusing any other shape: a reader that skipped an entry it
 * did not understand would report a path it never looked for as absent.
 * @param {string} repoRoot
 * @returns {{ denied: Set<string> } | { verdict: "stale" | "unverifiable", detail: string }}
 */
export function readDenylist(repoRoot) {
  const denylistPath = path.join(repoRoot, DENYLIST_REL);
  if (!existsSync(denylistPath)) {
    return { verdict: "unverifiable", detail: `${DENYLIST_REL} is missing` };
  }
  let doc;
  try {
    doc = JSON.parse(readFileSync(denylistPath, "utf8"));
  } catch (err) {
    return {
      verdict: "unverifiable",
      detail: `invalid denylist JSON: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
  if (doc?.denied_paths !== undefined) {
    return { verdict: "stale", detail: `${DENYLIST_REL} lists path names in 'denied_paths'; it is published, so it must hold only their hashes` };
  }
  const hashes = doc?.denied_path_sha256;
  if (
    doc?.schema_version !== DENYLIST_SCHEMA_VERSION ||
    !Array.isArray(hashes) ||
    hashes.length === 0 ||
    hashes.some((h) => typeof h !== "string" || !/^[0-9a-f]{64}$/.test(h))
  ) {
    return { verdict: "unverifiable", detail: `denylist is not schema ${DENYLIST_SCHEMA_VERSION} with a non-empty 'denied_path_sha256' array of SHA-256 hashes` };
  }
  const denied = new Set(hashes);
  if (denied.size !== hashes.length) {
    return { verdict: "stale", detail: `${DENYLIST_REL} repeats ${hashes.length - denied.size} hash(es)` };
  }
  return { denied };
}

/**
 * The denied paths among `files` and the directories above them, each at its
 * shallowest denied level.
 * @param {Iterable<string>} files POSIX paths relative to the repository root
 * @param {Set<string>} denied
 * @returns {string[]}
 */
export function deniedPathsIn(files, denied) {
  /** @type {Map<string, boolean>} */
  const known = new Map();
  const isDenied = (/** @type {string} */ rel) => {
    let answer = known.get(rel);
    if (answer === undefined) known.set(rel, (answer = denied.has(hashBoundaryPath(rel))));
    return answer;
  };
  /** @type {Set<string>} */
  const found = new Set();
  for (const file of files) {
    for (let end = file.indexOf("/"); ; end = file.indexOf("/", end + 1)) {
      const rel = end === -1 ? file : file.slice(0, end);
      if (isDenied(rel)) {
        found.add(rel);
        break;
      }
      if (end === -1) break;
    }
  }
  return [...found].sort();
}

/**
 * Checks that no path whose hash is in `contracts/public-boundary-denylist.json`
 * would be published from `repoRoot`. Used in `--mode primary`.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkPublicBoundaryDenylist(repoRoot) {
  const reader = "Public boundary Labs path denylist";
  const list = readDenylist(repoRoot);
  if (!("denied" in list)) return { reader, ...list };
  const files = existsSync(path.join(repoRoot, ".git")) ? publishableFiles(repoRoot) : listAllFiles(repoRoot);
  if (files.length === 0) return { reader, verdict: "unverifiable", detail: "no files found to check" };
  const present = deniedPathsIn(files, list.denied);
  if (present.length > 0) {
    return {
      reader,
      verdict: "stale",
      detail: `forbidden Labs path(s) present in Primary repo (${present.length}): ${present.slice(0, 5).join(", ")}`,
    };
  }
  return { reader, verdict: "match", detail: `${list.denied.size} denylisted Labs paths absent` };
}

/**
 * Extracts the `[package]` section body from a `Cargo.toml` string with `#` comments stripped.
 * @param {string} tomlText
 * @returns {string | null}
 */
function extractCargoPackageSection(tomlText) {
  const pkgIdx = tomlText.search(/^\[package\]\s*$/m);
  if (pkgIdx === -1) return null;
  const afterPkg = tomlText.slice(pkgIdx + "[package]".length);
  const nextSectionIdx = afterPkg.search(/^\s*\[/m);
  const rawBody = nextSectionIdx === -1 ? afterPkg : afterPkg.slice(0, nextSectionIdx);
  return rawBody
    .split(/\r?\n/)
    .map((line) => line.replace(/#.*$/, ""))
    .join("\n");
}

/**
 * Verifies the licensing boundary between public Waylode Primary (`GitPulse`)
 * and private Waylode Labs (`GitPulse-labs`).
 *
 * - `--mode labs`: fails if root `LICENSE-MIT` or `LICENSE-APACHE` exists, if root `LICENSE`
 *   declares dual MIT/Apache-2.0 licensing, if `package.json` does not declare `"UNLICENSED"`,
 *   or if `src-tauri/Cargo.toml` declares `MIT OR Apache-2.0` or omits `publish = false` /
 *   `license-file = "../LICENSE"`.
 * - `--mode primary`: fails if proprietary Labs directories (`cloud/`, `src-tauri/src/account/`,
 *   `src-tauri/src/team/`) exist or if canonical root OSS license files are missing.
 *
 * @param {string} repoRoot
 * @param {Mode} mode
 * @returns {Row}
 */
export function checkLicenseBoundary(repoRoot, mode) {
  if (mode === "primary") {
    const reader = "License boundary (Primary OSS)";
    /** @type {string[]} */
    const violations = [];
    for (const rel of PRIMARY_FORBIDDEN_LABS_DIRS) {
      if (existsSync(path.join(repoRoot, rel))) {
        violations.push(`proprietary Labs directory present in Primary: ${rel}`);
      }
    }
    for (const rel of PRIMARY_REQUIRED_OSS_LICENSE_FILES) {
      if (!existsSync(path.join(repoRoot, rel))) {
        violations.push(`missing canonical OSS license file: ${rel}`);
      }
    }
    if (violations.length > 0) {
      return { reader, verdict: "stale", detail: violations.join("; ") };
    }
    return {
      reader,
      verdict: "match",
      detail: "canonical OSS license files present; proprietary Labs directories absent",
    };
  }

  const reader = "License boundary (Labs proprietary)";
  /** @type {string[]} */
  const violations = [];
  for (const rel of LABS_FORBIDDEN_OSS_LICENSE_FILES) {
    if (existsSync(path.join(repoRoot, rel))) {
      violations.push(`root OSS license file must be removed: ${rel}`);
    }
  }

  const licensePath = path.join(repoRoot, "LICENSE");
  if (!existsSync(licensePath)) {
    violations.push("root LICENSE is missing");
  } else {
    const licenseText = readFileSync(licensePath, "utf8");
    if (
      /\bMIT\s+OR\s+Apache-2\.0\b/i.test(licenseText) ||
      /dual-licensed under both the MIT License and the Apache License/i.test(licenseText)
    ) {
      violations.push("LICENSE declares dual MIT/Apache-2.0 open-source licensing");
    }
  }

  const pkgPath = path.join(repoRoot, "package.json");
  if (!existsSync(pkgPath)) {
    violations.push("package.json is missing");
  } else {
    try {
      const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
      if (typeof pkg?.license !== "string" || /\bMIT\b|\bApache-2\.0\b/i.test(pkg.license) || pkg.license !== "UNLICENSED") {
        violations.push(`package.json must declare "license": "UNLICENSED" (found ${JSON.stringify(pkg?.license)})`);
      }
    } catch (err) {
      violations.push(`package.json invalid JSON: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  const cargoPath = path.join(repoRoot, "src-tauri", "Cargo.toml");
  if (!existsSync(cargoPath)) {
    violations.push("src-tauri/Cargo.toml is missing");
  } else {
    const pkgBody = extractCargoPackageSection(readFileSync(cargoPath, "utf8"));
    if (pkgBody === null) {
      violations.push("src-tauri/Cargo.toml missing [package] section");
    } else {
      if (/^\s*license\s*=\s*"[^"]*(?:MIT|Apache-2\.0)[^"]*"/im.test(pkgBody)) {
        violations.push('src-tauri/Cargo.toml declares MIT/Apache-2.0 license instead of license-file = "../LICENSE"');
      } else if (/^\s*license\s*=/m.test(pkgBody)) {
        violations.push('src-tauri/Cargo.toml must use license-file = "../LICENSE" instead of license');
      }
      if (!/^\s*license-file\s*=\s*"\.\.\/LICENSE"/m.test(pkgBody)) {
        violations.push('src-tauri/Cargo.toml missing license-file = "../LICENSE"');
      }
      if (!/^\s*publish\s*=\s*false\b/m.test(pkgBody)) {
        violations.push("src-tauri/Cargo.toml missing publish = false");
      }
    }
  }

  if (violations.length > 0) {
    return { reader, verdict: "stale", detail: violations.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: 'root OSS license files absent; package.json UNLICENSED; Cargo.toml publish=false + license-file="../LICENSE"',
  };
}

/**
 * Source namespaces where Labs-only consolidation under `labs/` is complete.
 * Any Labs-only source file or directory left in these paths fails closed even
 * if listed in `contracts/public-boundary-denylist.json`, preventing unbounded
 * per-file denylist growth.
 */
export const LABS_ISOLATED_SOURCE_PREFIXES = Object.freeze([
  "src-tauri/src/remote/",
  "src-tauri/src/commands/",
]);

const LABS_SOURCE_EXTENSIONS = new Set([".rs", ".ts", ".tsx", ".mts", ".js", ".mjs", ".svelte"]);
const ALLOWED_TOP_LEVEL_SRC_TAURI_DIRS = new Set(["primary_stubs"]);

/**
 * Returns true if a Labs-only path (from `computeLabsOnlyPaths`) violates the
 * `labs/` namespace boundary by introducing proprietary source code or crates
 * outside `labs/`.
 * @param {string} rel
 * @returns {boolean}
 */
export function isForbiddenLabsPathOutsideNamespace(rel) {
  if (rel === "labs" || rel.startsWith("labs/")) return false;
  if (LABS_ISOLATED_SOURCE_PREFIXES.some((prefix) => rel.startsWith(prefix))) {
    const ext = path.extname(rel);
    return ext === "" || LABS_SOURCE_EXTENSIONS.has(ext);
  }
  // Any Labs-only top-level crate under `crates/<name>` must live under `labs/crates/`.
  if (/^crates\/[^/]+$/.test(rel)) return true;
  // Any Labs-only top-level module directory under `src-tauri/src/<name>` (other than
  // `primary_stubs`) or `src/lib/<name>` must live under `labs/`.
  const rustDirMatch = /^src-tauri\/src\/([^/]+)$/.exec(rel);
  if (rustDirMatch && path.extname(rustDirMatch[1]) === "" && !ALLOWED_TOP_LEVEL_SRC_TAURI_DIRS.has(rustDirMatch[1])) {
    return true;
  }
  const tsDirMatch = /^src\/lib\/([^/]+)$/.exec(rel);
  if (tsDirMatch && path.extname(tsDirMatch[1]) === "") {
    return true;
  }
  return false;
}

/**
 * Verifies in `--mode labs` that every Labs-only path in `repoRoot` (relative to
 * `siblingRoot`) is covered by `contracts/public-boundary-denylist.json`, that
 * no Labs-only source files or crates escape outside `labs/` in consolidated
 * namespaces, and that the denylist contains no stale entries.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {Row}
 */
export function checkLabsDenylistCoverage(repoRoot, siblingRoot, opts = {}) {
  const reader = "Labs-only paths vs public-boundary-denylist.json";
  if (siblingRoot === null) {
    if (opts.requireSibling) {
      return {
        reader,
        verdict: "unverifiable",
        detail: "sibling repository checkout required (--require-sibling) but not found",
      };
    }
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const list = readDenylist(repoRoot);
  if (!("denied" in list)) return { reader, ...list };
  const { denied } = list;

  const expected = computeLabsOnlyPaths(repoRoot, siblingRoot);
  const outsideLabs = expected.filter((rel) => isForbiddenLabsPathOutsideNamespace(rel));
  const outsideLabsSet = new Set(outsideLabs);
  const uncovered = expected.filter((rel) => !outsideLabsSet.has(rel) && deniedPathsIn([rel], denied).length === 0);
  /** @type {string[]} */
  const stale = [];
  const labsTree = walkRepoTree(repoRoot);
  const nameOf = new Map([...labsTree.files, ...labsTree.dirs].map((rel) => [hashBoundaryPath(rel), rel]));
  for (const hash of denied) {
    const entry = nameOf.get(hash);
    if (entry === undefined) {
      stale.push(`${hash.slice(0, 12)} (missing in Labs)`);
    } else if (existsSync(path.join(siblingRoot, entry))) {
      stale.push(`${entry} (exists in Primary)`);
    }
  }

  if (outsideLabs.length > 0 || uncovered.length > 0 || stale.length > 0) {
    /** @type {string[]} */
    const parts = [];
    if (outsideLabs.length > 0) {
      parts.push(
        `Labs-only source files outside labs/ (${outsideLabs.length}; move under labs/ instead of growing denylist): ${outsideLabs.slice(0, 5).join(", ")}`,
      );
    }
    if (uncovered.length > 0) {
      parts.push(`unlisted Labs-only paths (${uncovered.length}): ${uncovered.slice(0, 5).join(", ")}`);
    }
    if (stale.length > 0) {
      parts.push(`stale denylist entries (${stale.length}): ${stale.slice(0, 5).join(", ")}`);
    }
    return { reader, verdict: "stale", detail: parts.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: `${denied.size} denylisted paths cover all ${expected.length} Labs-only paths (0 outside labs/, 0 stale)`,
  };
}

/**
 * Narrow allowlist for Primary files that reference the retired
 * `relay.waylode.dev` hostname solely to document or assert its absence.
 * @param {string} rel
 * @param {string} line
 * @param {string} category
 * @param {string} matched
 * @returns {boolean}
 */
function isAllowlistedSymbolMatch(rel, line, category, matched) {
  if (category === "labs-domain" && matched === "relay.waylode.dev") {
    if (rel === "src-tauri/src/remote/config.rs" && /^\s*\/\//.test(line)) return true;
    if (rel === "src-tauri/src/remote/tests.rs") return true;
  }
  return false;
}

/**
 * Runs a static scan across Primary source directories (excluding contract schemas,
 * specs, and test fixtures) for proprietary Labs crate names, Tauri command
 * identifiers, and internal Labs domains. Used in `--mode primary`.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkPrimaryLabsSymbolScan(repoRoot) {
  const reader = "Primary source scan for Labs symbols";
  /** @type {string[]} */
  const filesToScan = [];
  /** @param {string} dir */
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (SYMBOL_SCAN_SKIP_DIRS.has(entry.name)) continue;
        walk(full);
      } else if (entry.isFile()) {
        if (SYMBOL_SCAN_EXTENSIONS.has(path.extname(entry.name))) {
          filesToScan.push(full);
        }
      }
    }
  };
  for (const sub of SYMBOL_SCAN_SOURCE_DIRS) {
    const start = path.join(repoRoot, sub);
    if (existsSync(start)) walk(start);
  }
  for (const manifest of SYMBOL_SCAN_MANIFESTS) {
    const full = path.join(repoRoot, manifest);
    if (existsSync(full)) filesToScan.push(full);
  }

  /** @type {string[]} */
  const findings = [];
  for (const full of filesToScan.sort()) {
    const rel = path.relative(repoRoot, full).split(path.sep).join("/");
    const lines = readFileSync(full, "utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      for (const { category, pattern } of LABS_SYMBOL_PATTERNS) {
        const match = pattern.exec(line);
        if (match && !isAllowlistedSymbolMatch(rel, line, category, match[0])) {
          findings.push(`${rel}:${i + 1} (${category}: ${match[0]})`);
          break;
        }
      }
    }
  }

  if (findings.length > 0) {
    return {
      reader,
      verdict: "stale",
      detail: `proprietary Labs symbol(s) found in Primary source (${findings.length}): ${findings.slice(0, 5).join(", ")}`,
    };
  }
  return {
    reader,
    verdict: "match",
    detail: `scanned ${filesToScan.length} source files (0 proprietary Labs symbols)`,
  };
}

/**
 * Checks Rust `Tier::as_str` and `RelayCapability` (when present) against
 * `contracts/edition-boundary.schema.json`, including capability-to-tier mappings.
 * In `primary` mode, verifies that `src-tauri/src/remote/config.rs` exposes ONLY
 * the local `"free"` tier (zero paid tiers in public open-source `GitPulse`).
 * @param {string} repoRoot
 * @param {Mode} [mode]
 * @returns {Row}
 */
export function checkRelayCapabilityParity(repoRoot, mode = detectMode(repoRoot)) {
  const reader = "Rust RelayCapability vs edition-boundary.schema.json";
  const contractPath = path.join(repoRoot, EDITION_CONTRACT_REL);
  const configPath = path.join(repoRoot, "src-tauri", "src", "remote", "config.rs");
  if (!existsSync(contractPath) || !existsSync(configPath)) {
    return { reader, verdict: "unverifiable", detail: "contract or remote/config.rs missing" };
  }
  let schema;
  try {
    schema = parseEditionSchemaCapabilities(readFileSync(contractPath, "utf8"));
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: err instanceof Error ? err.message : String(err) };
  }
  const rustConfigSource = readFileSync(configPath, "utf8");
  const labsCapabilitiesGenPath = path.join(repoRoot, "labs", "src-tauri", "src", "remote", "capabilities_gen.rs");
  const legacyCapabilitiesGenPath = path.join(repoRoot, "src-tauri", "src", "remote", "capabilities_gen.rs");
  const capabilitiesGenPath = existsSync(labsCapabilitiesGenPath) ? labsCapabilitiesGenPath : legacyCapabilitiesGenPath;
  const rustSource = existsSync(capabilitiesGenPath)
    ? `${readFileSync(capabilitiesGenPath, "utf8")}\n${rustConfigSource}`
    : rustConfigSource;
  const tierWireNames = new Set(parseRustTierWireNames(rustSource).values());
  if (mode === "primary") {
    const disallowedPaid = [...tierWireNames].filter((t) => t !== "free");
    if (!tierWireNames.has("free") || disallowedPaid.length > 0) {
      /** @type {string[]} */
      const parts = [];
      if (!tierWireNames.has("free")) parts.push("Tier::Free ('free') missing in remote/config.rs");
      if (disallowedPaid.length > 0) parts.push(`paid wire tiers must not appear in Primary remote/config.rs: ${disallowedPaid.join(", ")}`);
      return { reader, verdict: "stale", detail: parts.join("; ") };
    }
    return { reader, verdict: "match", detail: "Primary core Tier::as_str is strictly local-only ('free')" };
  }
  const schemaTierSet = new Set(schema.tiers);
  const missingTiers = [...schemaTierSet].filter((t) => !tierWireNames.has(t));
  const extraTiers = [...tierWireNames].filter((t) => !schemaTierSet.has(t));
  if (tierWireNames.size === 0 || missingTiers.length > 0 || extraTiers.length > 0) {
    /** @type {string[]} */
    const parts = [];
    if (tierWireNames.size === 0) parts.push("Tier::as_str mapping not found in remote/config.rs");
    if (missingTiers.length > 0) parts.push(`missing wire tiers in Tier::as_str: ${missingTiers.join(", ")}`);
    if (extraTiers.length > 0) parts.push(`extra wire tiers in Tier::as_str: ${extraTiers.join(", ")}`);
    return { reader, verdict: "stale", detail: parts.join("; ") };
  }

  const rustCapTiers = parseRustRelayCapabilityTiers(rustSource);
  if (rustCapTiers === null) {
    return { reader, verdict: "match", detail: `Primary core Tier::as_str matches all ${schema.tiers.length} wire tiers` };
  }
  const schemaSet = new Set(schema.capabilities.keys());
  const rustCaps = parseRustRelayCapabilities(rustSource) ?? [];
  const rustSet = new Set(rustCaps);
  const missingInRust = [...schemaSet].filter((c) => !rustSet.has(c));
  const extraInRust = [...rustSet].filter((c) => !schemaSet.has(c));
  /** @type {string[]} */
  const tierMismatches = [];
  for (const [cap, expectedTier] of schema.capabilities.entries()) {
    const actualTier = rustCapTiers.capToTier.get(cap);
    if (actualTier && actualTier !== expectedTier) {
      tierMismatches.push(`${cap}: Rust=${actualTier} vs schema=${expectedTier}`);
    }
  }
  if (
    missingInRust.length > 0 ||
    extraInRust.length > 0 ||
    rustCapTiers.unmapped.length > 0 ||
    tierMismatches.length > 0
  ) {
    /** @type {string[]} */
    const parts = [];
    if (missingInRust.length > 0) parts.push(`missing in Rust: ${missingInRust.join(", ")}`);
    if (extraInRust.length > 0) parts.push(`missing in schema: ${extraInRust.join(", ")}`);
    if (rustCapTiers.unmapped.length > 0) parts.push(`missing minimum_tier: ${rustCapTiers.unmapped.join(", ")}`);
    if (tierMismatches.length > 0) parts.push(`tier mismatch: ${tierMismatches.join(", ")}`);
    return { reader, verdict: "stale", detail: parts.join("; ") };
  }
  return { reader, verdict: "match", detail: `${rustSet.size} capabilities and ${tierWireNames.size} tiers match 1-to-1` };
}

/**
 * Checks Rust `features/registry.rs` settings surface IDs against TypeScript `features/client.ts`.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkFeatureSurfaceParity(repoRoot) {
  const reader = "Rust features/registry.rs vs TS features/client.ts";
  const labsRustPath = path.join(repoRoot, "labs", "src-tauri", "src", "features", "registry.rs");
  const legacyRustPath = path.join(repoRoot, "src-tauri", "src", "features", "registry.rs");
  const rustPath = existsSync(labsRustPath) ? labsRustPath : legacyRustPath;
  const labsTsPath = path.join(repoRoot, "labs", "src", "lib", "features", "client.ts");
  const legacyTsPath = path.join(repoRoot, "src", "lib", "features", "client.ts");
  const tsPath = existsSync(labsTsPath) ? labsTsPath : legacyTsPath;
  if (!existsSync(rustPath) || !existsSync(tsPath)) {
    return { reader, verdict: "absent", detail: "features registry or client not present" };
  }
  const rustMap = parseRustFeatureSettings(readFileSync(rustPath, "utf8"));
  const tsMap = parseTsFeatureSettings(readFileSync(tsPath, "utf8"));
  if (tsMap.size === 0) {
    return { reader, verdict: "unverifiable", detail: "no feature settings entries parsed from client.ts" };
  }
  /** @type {string[]} */
  const mismatches = [];
  for (const [id, tsSettings] of tsMap.entries()) {
    const rustSettings = rustMap.get(id);
    if (!rustSettings) {
      mismatches.push(`${id}: missing in registry.rs`);
      continue;
    }
    if (JSON.stringify(tsSettings) !== JSON.stringify(rustSettings)) {
      mismatches.push(`${id}: TS=${JSON.stringify(tsSettings)} vs Rust=${JSON.stringify(rustSettings)}`);
    }
  }
  if (mismatches.length > 0) {
    return { reader, verdict: "stale", detail: mismatches.join("; ") };
  }
  return { reader, verdict: "match", detail: `${tsMap.size} feature settings surfaces match` };
}

/**
 * Checks sibling repo `contracts/edition-boundary.schema.json` parity.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {Row}
 */
export function checkSiblingContractParity(repoRoot, siblingRoot, opts = {}) {
  const reader = "Sibling edition-boundary.schema.json";
  if (siblingRoot === null) {
    if (opts.requireSibling) {
      return {
        reader,
        verdict: "unverifiable",
        detail: "sibling repository checkout required (--require-sibling) but not found",
      };
    }
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const ours = path.join(repoRoot, EDITION_CONTRACT_REL);
  const theirs = path.join(siblingRoot, EDITION_CONTRACT_REL);
  if (!existsSync(ours) || !existsSync(theirs)) {
    return { reader, verdict: "unverifiable", detail: "edition-boundary.schema.json missing in one checkout" };
  }
  const ourBytes = readFileSync(ours);
  const theirBytes = readFileSync(theirs);
  if (!ourBytes.equals(theirBytes)) {
    return {
      reader,
      verdict: "stale",
      detail: `differs from ${theirs} (${sha256Hex(ourBytes).slice(0, 12)} vs ${sha256Hex(theirBytes).slice(0, 12)})`,
    };
  }
  return { reader, verdict: "match", detail: `identical to ${theirs}` };
}

/**
 * Checks sibling repo `distribution/install.sh` and `distribution/install.ps1`
 * byte-for-byte parity so channel-resolution or security updates cannot drift
 * between `GitPulse` and `GitPulse-labs`.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {Row}
 */
export function checkSiblingInstallerParity(repoRoot, siblingRoot, opts = {}) {
  const reader = "Sibling distribution/install.{sh,ps1}";
  if (siblingRoot === null) {
    if (opts.requireSibling) {
      return {
        reader,
        verdict: "unverifiable",
        detail: "sibling repository checkout required (--require-sibling) but not found",
      };
    }
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  /** @type {string[]} */
  const missing = [];
  /** @type {string[]} */
  const diffs = [];
  for (const rel of INSTALLER_PARITY_RELS) {
    const posixRel = rel.replace(/\\/g, "/");
    const ours = path.join(repoRoot, rel);
    const theirs = path.join(siblingRoot, rel);
    if (!existsSync(ours)) {
      missing.push(`${posixRel} (local)`);
      continue;
    }
    if (!existsSync(theirs)) {
      missing.push(`${posixRel} (sibling)`);
      continue;
    }
    const ourBytes = readFileSync(ours);
    const theirBytes = readFileSync(theirs);
    if (!ourBytes.equals(theirBytes)) {
      diffs.push(`${posixRel} (${sha256Hex(ourBytes).slice(0, 12)} vs ${sha256Hex(theirBytes).slice(0, 12)})`);
    }
  }
  if (missing.length > 0) {
    return {
      reader,
      verdict: "unverifiable",
      detail: `missing installer file(s): ${missing.join(", ")}`,
    };
  }
  if (diffs.length > 0) {
    return {
      reader,
      verdict: "stale",
      detail: `differs from ${siblingRoot}: ${diffs.join("; ")}`,
    };
  }
  return {
    reader,
    verdict: "match",
    detail: `${INSTALLER_PARITY_RELS.length} installer scripts identical to ${siblingRoot}`,
  };
}

/**
 * Checks shared Svelte components between `repoRoot` and `siblingRoot` against
 * `contracts/svelte-parity-allowlist.json`.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {Row}
 */
export function checkSharedSvelteParity(repoRoot, siblingRoot, opts = {}) {
  const reader = "Shared Svelte components vs allowlist";
  if (siblingRoot === null) {
    if (opts.requireSibling) {
      return {
        reader,
        verdict: "unverifiable",
        detail: "sibling repository checkout required (--require-sibling) but not found",
      };
    }
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const allowlistPath = path.join(repoRoot, ALLOWLIST_REL);
  if (!existsSync(allowlistPath)) {
    return { reader, verdict: "unverifiable", detail: `${ALLOWLIST_REL} is missing` };
  }
  let allowlistObj;
  try {
    allowlistObj = JSON.parse(readFileSync(allowlistPath, "utf8"))?.allowlist;
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: `invalid allowlist JSON: ${err instanceof Error ? err.message : String(err)}` };
  }
  if (!allowlistObj || typeof allowlistObj !== "object") {
    return { reader, verdict: "unverifiable", detail: "allowlist manifest missing 'allowlist' object" };
  }
  const allowed = new Set(Object.keys(allowlistObj));
  // Shared Svelte parity inspects only non-labs/ components under src/.
  // Labs-only Svelte components live under the top-level labs/ namespace and
  // are excluded here; any Labs-only .svelte file left under src/ fails.
  const ourFiles = new Set(listSvelteFiles(repoRoot).filter((f) => !f.startsWith("labs/")));
  const theirFiles = new Set(listSvelteFiles(siblingRoot).filter((f) => !f.startsWith("labs/")));
  const shared = [...ourFiles].filter((f) => theirFiles.has(f)).sort();
  const labsOnlyOutside = [...ourFiles].filter((f) => !theirFiles.has(f)).sort();

  /** @type {string[]} */
  const differing = [];
  for (const rel of shared) {
    const a = readFileSync(path.join(repoRoot, rel));
    const b = readFileSync(path.join(siblingRoot, rel));
    if (!a.equals(b)) differing.push(rel);
  }
  const unallowlisted = differing.filter((f) => !allowed.has(f));
  const staleAllowlist = [...allowed].filter((f) => !differing.includes(f));
  if (labsOnlyOutside.length > 0 || unallowlisted.length > 0 || staleAllowlist.length > 0) {
    /** @type {string[]} */
    const parts = [];
    if (labsOnlyOutside.length > 0) {
      parts.push(`Labs-only Svelte files outside labs/ (${labsOnlyOutside.length}): ${labsOnlyOutside.slice(0, 5).join(", ")}`);
    }
    if (unallowlisted.length > 0) {
      parts.push(`unallowlisted diffs (${unallowlisted.length}): ${unallowlisted.slice(0, 5).join(", ")}`);
    }
    if (staleAllowlist.length > 0) {
      parts.push(`stale allowlist entries (${staleAllowlist.length}): ${staleAllowlist.slice(0, 5).join(", ")}`);
    }
    return { reader, verdict: "stale", detail: parts.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: `${shared.length} shared Svelte components (${differing.length} approved divergences, 0 unallowlisted)`,
  };
}

/**
 * Reads vendored `dc-store` Cargo.toml `version` and `WORKBENCH_SCHEMA`.
 * @param {string} repoRoot
 * @returns {{ present: false } | { present: true, version: string | null, workbenchSchema: number | null }}
 */
export function readDcStoreInfo(repoRoot) {
  const cargoPath = path.join(repoRoot, DC_STORE_CARGO_REL);
  const workbenchPath = path.join(repoRoot, DC_STORE_WORKBENCH_REL);
  if (!existsSync(cargoPath) && !existsSync(workbenchPath)) {
    return { present: false };
  }
  let version = null;
  if (existsSync(cargoPath)) {
    const cargoText = readFileSync(cargoPath, "utf8");
    const pkgSection = cargoText.match(/\[package\][\s\S]*?(?=\n\[|$)/)?.[0] ?? cargoText;
    const versionMatch = pkgSection.match(/^\s*version\s*=\s*"(\d+\.\d+\.\d+)"/m);
    if (versionMatch) version = versionMatch[1];
  }
  let workbenchSchema = null;
  if (existsSync(workbenchPath)) {
    const wbText = withoutComments(readFileSync(workbenchPath, "utf8"));
    const schemaMatch = wbText.match(/\bpub\s+const\s+WORKBENCH_SCHEMA\s*:\s*i64\s*=\s*(\d+)\s*;/);
    if (schemaMatch) workbenchSchema = Number.parseInt(schemaMatch[1], 10);
  }
  return { present: true, version, workbenchSchema };
}

/**
 * The vendored `dc-store` constants, and the key in DevCouncil's
 * `schema-versions/v1.json` `dc_store` group that declares each.
 */
const DC_STORE_DECLARED_CONSTANTS = Object.freeze([
  { rel: DC_STORE_LIB_REL, constant: "SCHEMA_VERSION", key: "schema_version" },
  { rel: DC_STORE_WORKBENCH_REL, constant: "WORKBENCH_SCHEMA", key: "workbench_schema" },
]);

/**
 * Verifies the vendored `dc-store` schema constants equal the numbers DevCouncil
 * declares for them in `protocols/schema-versions/v1.json`.
 *
 * DevCouncil versions the dc-store schema by these constants and records them in
 * that file; every crate in its workspace keeps the workspace version (0.2.5 at
 * schema 12 / workbench 20), so the crate version says nothing about the schema
 * and plays no part here. A declaration or constant that cannot be read is
 * `unverifiable`, never a match; `absent` only when this edition carries neither
 * the vendored crate nor the declaration.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkLocalDcStoreSchemaVersion(repoRoot) {
  const reader = "Vendored dc-store constants vs schema-versions/v1.json";
  const crateDir = path.join(repoRoot, path.dirname(DC_STORE_CARGO_REL));
  const manifestPath = path.join(repoRoot, SCHEMA_VERSIONS_REL);
  if (!existsSync(crateDir) && !existsSync(manifestPath)) {
    return { reader, verdict: "absent", detail: `neither vendored dc-store nor ${SCHEMA_VERSIONS_REL} present` };
  }

  /** @type {Record<string, unknown>} */
  let declared;
  try {
    declared = JSON.parse(readFileSync(manifestPath, "utf8"))?.dc_store ?? {};
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { reader, verdict: "unverifiable", detail: `cannot read ${SCHEMA_VERSIONS_REL}: ${reason}` };
  }

  const mismatches = [];
  const readings = [];
  for (const { rel, constant, key } of DC_STORE_DECLARED_CONSTANTS) {
    const expected = declared[key];
    if (!Number.isSafeInteger(expected)) {
      return {
        reader,
        verdict: "unverifiable",
        detail: `${SCHEMA_VERSIONS_REL} declares no integer dc_store.${key} (found ${JSON.stringify(expected)})`,
      };
    }
    const file = path.join(repoRoot, rel);
    const actual = existsSync(file) ? rustConstant(readFileSync(file, "utf8"), constant) : null;
    if (actual === null) {
      return {
        reader,
        verdict: "unverifiable",
        detail: `could not read pub const ${constant} from ${rel.split(path.sep).join("/")}`,
      };
    }
    readings.push(`${constant}=${actual}`);
    if (actual !== expected) mismatches.push(`${constant}=${actual}, but ${SCHEMA_VERSIONS_REL} declares ${expected}`);
  }

  if (mismatches.length > 0) {
    return {
      reader,
      verdict: "stale",
      detail: `${mismatches.join("; ")}; re-vendor dc-store and take DevCouncil's schema-versions/v1.json from the same commit`,
    };
  }
  return { reader, verdict: "match", detail: `${readings.join(", ")}, as DevCouncil declares` };
}

/**
 * Verifies OSS and Labs agree on vendored `dc-store` `WORKBENCH_SCHEMA` and crate version,
 * preventing unversioned schema drift across editions.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {Row}
 */
export function checkSiblingDcStoreParity(repoRoot, siblingRoot, opts = {}) {
  const reader = "Sibling dc-store WORKBENCH_SCHEMA & version";
  if (siblingRoot === null) {
    if (opts.requireSibling) {
      return {
        reader,
        verdict: "unverifiable",
        detail: "sibling repository checkout required (--require-sibling) but not found",
      };
    }
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const ours = readDcStoreInfo(repoRoot);
  const theirs = readDcStoreInfo(siblingRoot);
  if (!ours.present || !theirs.present) {
    return {
      reader,
      verdict: "unverifiable",
      detail: "vendored dc-store missing in one checkout",
    };
  }
  if (!ours.version || ours.workbenchSchema === null || !theirs.version || theirs.workbenchSchema === null) {
    return {
      reader,
      verdict: "unverifiable",
      detail: "could not parse dc-store version or WORKBENCH_SCHEMA in one checkout",
    };
  }
  if (ours.workbenchSchema !== theirs.workbenchSchema) {
    if (ours.version === theirs.version) {
      return {
        reader,
        verdict: "stale",
        detail: `unversioned dc-store schema drift: WORKBENCH_SCHEMA ${ours.workbenchSchema} vs ${theirs.workbenchSchema} while both declare version ${ours.version}`,
      };
    }
    return {
      reader,
      verdict: "stale",
      detail: `WORKBENCH_SCHEMA mismatch: ${ours.workbenchSchema} (v${ours.version}) vs ${theirs.workbenchSchema} (v${theirs.version})`,
    };
  }
  if (ours.version !== theirs.version) {
    return {
      reader,
      verdict: "stale",
      detail: `dc-store Cargo.toml version mismatch for WORKBENCH_SCHEMA=${ours.workbenchSchema}: ${ours.version} vs ${theirs.version}`,
    };
  }
  return {
    reader,
    verdict: "match",
    detail: `WORKBENCH_SCHEMA=${ours.workbenchSchema}, dc-store v${ours.version} matches sibling`,
  };
}

/**
 * Resolves the sibling checkout (`GitPulse-labs` <-> `GitPulse`), or `null` if absent.
 * @param {string} repoRoot
 * @param {string | undefined} explicitSibling
 * @returns {string | null}
 */
export function resolveSiblingRepo(repoRoot, explicitSibling) {
  if (explicitSibling) {
    return existsSync(explicitSibling) ? path.resolve(explicitSibling) : null;
  }
  const base = path.basename(repoRoot);
  const parent = path.dirname(repoRoot);
  const siblingName = base === "GitPulse-labs" ? "GitPulse" : "GitPulse-labs";
  const candidate = path.join(parent, siblingName);
  return existsSync(candidate) ? candidate : null;
}

/**
 * Infers default mode (`primary` or `labs`) from repository manifests when `--mode` is omitted.
 * @param {string} repoRoot
 * @returns {Mode}
 */
export function detectMode(repoRoot) {
  if (existsSync(path.join(repoRoot, ALLOWLIST_REL))) return "labs";
  if (existsSync(path.join(repoRoot, DENYLIST_REL))) return "primary";
  return "labs";
}

/**
 * @param {Row[]} rows
 * @param {{ requireSibling?: boolean }} [opts]
 * @returns {{ ok: boolean, summary: string }}
 */
export function summarize(rows, opts = {}) {
  const requireSibling = Boolean(opts.requireSibling);
  /** @type {Record<Verdict, number>} */
  const counts = { match: 0, stale: 0, unverifiable: 0, absent: 0 };
  for (const row of rows) counts[row.verdict] += 1;
  const ok =
    counts.stale === 0 &&
    counts.unverifiable === 0 &&
    (!requireSibling || counts.absent === 0) &&
    counts.match > 0;
  const parts = /** @type {Verdict[]} */ (["match", "stale", "unverifiable", "absent"])
    .filter((v) => counts[v] > 0)
    .map((v) => `${counts[v]} ${v === "absent" ? "absent (not checked)" : v}`);
  return { ok, summary: `${ok ? "OK" : "FAIL"}: ${parts.join(" · ") || "nothing checked"}` };
}

/**
 * @param {{ repoRoot?: string, sibling?: string, mode?: Mode, requireSibling?: boolean, env?: NodeJS.ProcessEnv }} [opts]
 */
export function collect(opts = {}) {
  const repoRoot = opts.repoRoot ?? REPO_ROOT;
  const env = opts.env ?? process.env;
  const mode = opts.mode ?? detectMode(repoRoot);
  const requireSibling = Boolean(opts.requireSibling);
  const explicitSibling = opts.sibling ?? env.WAYLODE_SIBLING_REPO ?? env.GITPULSE_SIBLING_REPO;
  const siblingRoot = resolveSiblingRepo(repoRoot, explicitSibling);

  if (mode === "primary") {
    const rows = [
      checkLocalContractChecksum(repoRoot),
      checkPublicBoundaryDenylist(repoRoot),
      checkLicenseBoundary(repoRoot, "primary"),
      checkPrimaryTreeLayout(repoRoot),
      checkPrimaryLabsSymbolScan(repoRoot),
      checkRelayCapabilityParity(repoRoot, "primary"),
      checkLocalDcStoreSchemaVersion(repoRoot),
    ];
    if (explicitSibling || requireSibling) {
      rows.push(checkSiblingContractParity(repoRoot, siblingRoot, { requireSibling }));
      rows.push(checkSiblingDcStoreParity(repoRoot, siblingRoot, { requireSibling }));
      rows.push(checkSiblingInstallerParity(repoRoot, siblingRoot, { requireSibling }));
    }
    return { mode, requireSibling, repoRoot, siblingRoot, rows };
  }

  const rows = [
    checkLocalContractChecksum(repoRoot),
    checkLicenseBoundary(repoRoot, "labs"),
    checkRelayCapabilityParity(repoRoot, "labs"),
    checkFeatureSurfaceParity(repoRoot),
    checkLocalDcStoreSchemaVersion(repoRoot),
    checkSiblingContractParity(repoRoot, siblingRoot, { requireSibling }),
    checkLabsDenylistCoverage(repoRoot, siblingRoot, { requireSibling }),
    checkSiblingDcStoreParity(repoRoot, siblingRoot, { requireSibling }),
    checkSiblingInstallerParity(repoRoot, siblingRoot, { requireSibling }),
    checkSharedSvelteParity(repoRoot, siblingRoot, { requireSibling }),
  ];
  return { mode, requireSibling, repoRoot, siblingRoot, rows };
}

export function usage() {
  return formatUsage({
    name: "check-edition-parity",
    summary:
      "Verify edition-boundary contract checksums, Primary Labs path denylist, Rust/TS capability and surface parity, and shared Svelte component allowlist parity.",
    flags: [
      { flag: "--mode <primary|labs>", description: "Enforcement mode: primary (public GitPulse) or labs (GitPulse-labs)" },
      { flag: "--sibling <path>", description: "Path to sibling repo checkout (GitPulse or GitPulse-labs)" },
      { flag: "--require-sibling", description: "Fail closed if the sibling checkout is missing or any check is absent" },
      { flag: "--json", description: "Machine-readable JSON output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 every required check matches · 1 stale, unverifiable, or required-absent · 2 usage",
  });
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {string | undefined} */
  let sibling;
  /** @type {Mode | undefined} */
  let mode;
  let requireSibling = false;
  let json = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") json = true;
    else if (arg === "--require-sibling") requireSibling = true;
    else if (arg === "--sibling" && argv[i + 1]) sibling = argv[++i];
    else if (arg.startsWith("--sibling=")) sibling = arg.slice("--sibling=".length);
    else if (arg === "--mode" && argv[i + 1]) {
      const value = argv[++i];
      if (value !== "primary" && value !== "labs") {
        return { error: `invalid --mode ${JSON.stringify(value)} (expected "primary" or "labs")` };
      }
      mode = value;
    } else if (arg.startsWith("--mode=")) {
      const value = arg.slice("--mode=".length);
      if (value !== "primary" && value !== "labs") {
        return { error: `invalid --mode ${JSON.stringify(value)} (expected "primary" or "labs")` };
      }
      mode = value;
    } else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { sibling, mode, requireSibling, json };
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
  const result = collect({
    sibling: args.sibling,
    mode: args.mode,
    requireSibling: args.requireSibling,
  });
  const { ok, summary } = summarize(result.rows, { requireSibling: args.requireSibling });
  if (args.json) {
    console.log(JSON.stringify({ ok, ...result, summary }));
    return ok ? 0 : 1;
  }
  const width = Math.max(...result.rows.map((r) => r.reader.length));
  for (const row of result.rows) {
    console.log(`  ${row.reader.padEnd(width)}  ${row.verdict.padEnd(12)}  ${row.detail}`);
  }
  console.log(`\n${summary}`);
  return ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
