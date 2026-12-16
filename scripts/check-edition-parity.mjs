#!/usr/bin/env node
/**
 * Automated cross-repo edition & UI parity check between GitPulse (Primary OSS)
 * and GitPulse-labs (Labs), modeled on `scripts/check-schema-parity.mjs`.
 *
 * Checks:
 * 1. `contracts/edition-boundary.schema.json` matches its recorded SHA-256 in
 *    `contracts/CHECKSUMS` (and matches the spec copy).
 * 2. Rust `RelayCapability` (when present in `src-tauri/src/remote/config.rs`)
 *    has exact 1-to-1 parity with `contracts/edition-boundary.schema.json`
 *    `examples[0].wire_tiers[*].capabilities` (or `Tier` IDs in Primary core).
 * 3. Rust `src-tauri/src/features/registry.rs` settings surface IDs match
 *    `src/lib/features/client.ts` for every shared feature.
 * 4. When the sibling repository checkout (`GitPulse` <-> `GitPulse-labs`) is
 *    present:
 *    - `contracts/edition-boundary.schema.json` is byte-for-byte identical.
 *    - Every shared `src/**\/*.svelte` component that differs between the two
 *      repositories is listed in `contracts/svelte-parity-allowlist.json`, and
 *      no allowlist entry is stale (identical on both sides).
 *    When the sibling checkout is not present (e.g., single-repo PR CI), the
 *    sibling rows report `absent` and do not fail the run.
 *
 * Exit: 0 every present check matches · 1 a check is stale or unverifiable · 2 usage.
 */
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { withoutComments } from "./check-schema-parity.mjs";
import {
  IDENTITY_MANIFEST_REL,
  loadIdentityManifest,
  syncIdentityManifest,
} from "./sync-identity-manifest.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const EDITION_CONTRACT_REL = path.join("contracts", "edition-boundary.schema.json");
export const SPEC_CONTRACT_REL = path.join(
  "specs",
  "003-primary-and-labs-editions",
  "contracts",
  "edition-boundary.schema.json",
);
export const CHECKSUMS_REL = path.join("contracts", "EDITION_CHECKSUMS");
const LEGACY_CHECKSUMS_REL = path.join("contracts", "CHECKSUMS");

/**
 * Resolves the checksums file path, preferring `contracts/EDITION_CHECKSUMS`
 * and falling back to `contracts/CHECKSUMS` for older checkouts/fixtures.
 * @param {string} repoRoot
 */
function resolveChecksumsPath(repoRoot) {
  const editionPath = path.join(repoRoot, CHECKSUMS_REL);
  if (existsSync(editionPath)) return editionPath;
  const legacyPath = path.join(repoRoot, LEGACY_CHECKSUMS_REL);
  if (existsSync(legacyPath)) return legacyPath;
  return editionPath;
}

/** @param {string} rel */
function toPosix(rel) {
  return rel.split(path.sep).join("/");
}
export const ALLOWLIST_REL = path.join("contracts", "svelte-parity-allowlist.json");

/** @typedef {"match" | "stale" | "unverifiable" | "absent"} Verdict */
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
 * and against the spec copy.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkLocalContractChecksum(repoRoot) {
  const reader = "contracts/edition-boundary.schema.json (local checksum)";
  const contractPath = path.join(repoRoot, EDITION_CONTRACT_REL);
  const checksumsPath = resolveChecksumsPath(repoRoot);
  if (!existsSync(contractPath)) {
    return { reader, verdict: "unverifiable", detail: `${toPosix(EDITION_CONTRACT_REL)} is missing` };
  }
  if (!existsSync(checksumsPath)) {
    return { reader, verdict: "unverifiable", detail: `${toPosix(CHECKSUMS_REL)} is missing` };
  }
  const contractBytes = readFileSync(contractPath);
  const actualHash = sha256Hex(contractBytes);
  const checksums = parseChecksums(readFileSync(checksumsPath, "utf8"));
  const recordedHash = checksums.get("edition-boundary.schema.json");
  if (!recordedHash) {
    return { reader, verdict: "stale", detail: "edition-boundary.schema.json missing from contracts/EDITION_CHECKSUMS" };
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
      detail: `${toPosix(SPEC_CONTRACT_REL)} is missing`,
    };
  }
  if (!contractBytes.equals(readFileSync(specPath))) {
    return {
      reader,
      verdict: "stale",
      detail: `${toPosix(EDITION_CONTRACT_REL)} differs from ${toPosix(SPEC_CONTRACT_REL)}`,
    };
  }
  return { reader, verdict: "match", detail: `sha256 ${actualHash.slice(0, 12)}` };
}

/**
 * Checks Rust `Tier::as_str` and `RelayCapability` (when present) against
 * `contracts/edition-boundary.schema.json`, including capability-to-tier mappings.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkRelayCapabilityParity(repoRoot) {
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
  const capabilitiesGenPath = path.join(repoRoot, "src-tauri", "src", "remote", "capabilities_gen.rs");
  const rustSource = existsSync(capabilitiesGenPath)
    ? `${readFileSync(capabilitiesGenPath, "utf8")}\n${rustConfigSource}`
    : rustConfigSource;
  const tierWireNames = new Set(parseRustTierWireNames(rustSource).values());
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
  const rustPath = path.join(repoRoot, "src-tauri", "src", "features", "registry.rs");
  const tsPath = path.join(repoRoot, "src", "lib", "features", "client.ts");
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
 * @returns {Row}
 */
export function checkSiblingContractParity(repoRoot, siblingRoot) {
  const reader = "Sibling edition-boundary.schema.json";
  if (siblingRoot === null) {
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
 * Checks shared Svelte components between `repoRoot` and `siblingRoot` against
 * `contracts/svelte-parity-allowlist.json`.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @returns {Row}
 */
export function checkSharedSvelteParity(repoRoot, siblingRoot) {
  const reader = "Shared Svelte components vs allowlist";
  if (siblingRoot === null) {
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const allowlistPath = existsSync(path.join(repoRoot, ALLOWLIST_REL))
    ? path.join(repoRoot, ALLOWLIST_REL)
    : path.join(siblingRoot, ALLOWLIST_REL);
  if (!existsSync(allowlistPath)) {
    return { reader, verdict: "absent", detail: `${ALLOWLIST_REL} is not present in either checkout` };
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
  const ourFiles = new Set(listSvelteFiles(repoRoot));
  const theirFiles = new Set(listSvelteFiles(siblingRoot));
  const shared = [...ourFiles].filter((f) => theirFiles.has(f)).sort();

  /** @type {string[]} */
  const differing = [];
  for (const rel of shared) {
    const a = readFileSync(path.join(repoRoot, rel));
    const b = readFileSync(path.join(siblingRoot, rel));
    if (!a.equals(b)) differing.push(rel);
  }
  const unallowlisted = differing.filter((f) => !allowed.has(f));
  const staleAllowlist = [...allowed].filter((f) => !differing.includes(f));
  if (unallowlisted.length > 0 || staleAllowlist.length > 0) {
    /** @type {string[]} */
    const parts = [];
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
 * Checks `contracts/identity-migration.json` schema validity and SHA-256 against `contracts/CHECKSUMS`.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkIdentityManifestChecksum(repoRoot) {
  const reader = "contracts/identity-migration.json (local checksum)";
  const manifestPath = path.join(repoRoot, IDENTITY_MANIFEST_REL);
  const checksumsPath = resolveChecksumsPath(repoRoot);
  if (!existsSync(manifestPath)) {
    return { reader, verdict: "unverifiable", detail: `${toPosix(IDENTITY_MANIFEST_REL)} is missing` };
  }
  if (!existsSync(checksumsPath)) {
    return { reader, verdict: "unverifiable", detail: `${toPosix(CHECKSUMS_REL)} is missing` };
  }
  try {
    loadIdentityManifest(repoRoot);
  } catch (err) {
    return {
      reader,
      verdict: "stale",
      detail: err instanceof Error ? err.message : String(err),
    };
  }
  const bytes = readFileSync(manifestPath);
  const actualHash = sha256Hex(bytes);
  const checksums = parseChecksums(readFileSync(checksumsPath, "utf8"));
  const recordedHash = checksums.get("identity-migration.json");
  if (!recordedHash) {
    return { reader, verdict: "stale", detail: "identity-migration.json missing from contracts/CHECKSUMS" };
  }
  if (actualHash !== recordedHash) {
    return {
      reader,
      verdict: "stale",
      detail: `SHA-256 ${actualHash.slice(0, 12)} differs from CHECKSUMS ${recordedHash.slice(0, 12)}`,
    };
  }
  return { reader, verdict: "match", detail: `sha256 ${actualHash.slice(0, 12)}` };
}

/**
 * Checks that `tauri.conf.json`, `Info.plist`, and `windows/nsis-hooks.nsh` match
 * `contracts/identity-migration.json`.
 * @param {string} repoRoot
 * @returns {Row}
 */
export function checkIdentityManifestPackaging(repoRoot) {
  const reader = "Packaging (tauri.conf.json, Info.plist, NSIS) vs identity-migration.json";
  const manifestPath = path.join(repoRoot, IDENTITY_MANIFEST_REL);
  if (!existsSync(manifestPath)) {
    return { reader, verdict: "unverifiable", detail: `${IDENTITY_MANIFEST_REL} is missing` };
  }
  try {
    const res = syncIdentityManifest(repoRoot, { write: false });
    if (!res.ok) {
      return {
        reader,
        verdict: "stale",
        detail: `drift in: ${res.drifted.join(", ")}`,
      };
    }
    return { reader, verdict: "match", detail: "tauri.conf.json, Info.plist, and nsis-hooks.nsh aligned" };
  } catch (err) {
    return {
      reader,
      verdict: "unverifiable",
      detail: err instanceof Error ? err.message : String(err),
    };
  }
}

/**
 * Checks sibling repo `contracts/identity-migration.json` byte-for-byte parity.
 * @param {string} repoRoot
 * @param {string | null} siblingRoot
 * @returns {Row}
 */
export function checkSiblingIdentityManifestParity(repoRoot, siblingRoot) {
  const reader = "Sibling identity-migration.json";
  if (siblingRoot === null) {
    return { reader, verdict: "absent", detail: "sibling repository checkout not present" };
  }
  const ours = path.join(repoRoot, IDENTITY_MANIFEST_REL);
  const theirs = path.join(siblingRoot, IDENTITY_MANIFEST_REL);
  if (!existsSync(ours) || !existsSync(theirs)) {
    return { reader, verdict: "unverifiable", detail: "identity-migration.json missing in one checkout" };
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
 * @param {Row[]} rows
 * @returns {{ ok: boolean, summary: string }}
 */
export function summarize(rows) {
  /** @type {Record<Verdict, number>} */
  const counts = { match: 0, stale: 0, unverifiable: 0, absent: 0 };
  for (const row of rows) counts[row.verdict] += 1;
  const ok = counts.stale === 0 && counts.unverifiable === 0 && counts.match > 0;
  const parts = /** @type {Verdict[]} */ (["match", "stale", "unverifiable", "absent"])
    .filter((v) => counts[v] > 0)
    .map((v) => `${counts[v]} ${v === "absent" ? "absent (not checked)" : v}`);
  return { ok, summary: `${ok ? "OK" : "FAIL"}: ${parts.join(" · ") || "nothing checked"}` };
}

/**
 * @param {{ repoRoot?: string, sibling?: string, env?: NodeJS.ProcessEnv }} [opts]
 */
export function collect(opts = {}) {
  const repoRoot = opts.repoRoot ?? REPO_ROOT;
  const env = opts.env ?? process.env;
  const siblingRoot = resolveSiblingRepo(
    repoRoot,
    opts.sibling ?? env.WAYLODE_SIBLING_REPO ?? env.GITPULSE_SIBLING_REPO,
  );
  const rows = [
    checkLocalContractChecksum(repoRoot),
    checkIdentityManifestChecksum(repoRoot),
    checkIdentityManifestPackaging(repoRoot),
    checkRelayCapabilityParity(repoRoot),
    checkFeatureSurfaceParity(repoRoot),
    checkSiblingContractParity(repoRoot, siblingRoot),
    checkSiblingIdentityManifestParity(repoRoot, siblingRoot),
    checkSharedSvelteParity(repoRoot, siblingRoot),
  ];
  return { repoRoot, siblingRoot, rows };
}

export function usage() {
  return formatUsage({
    name: "check-edition-parity",
    summary:
      "Verify edition-boundary contract checksums, Rust/TS capability and surface parity, and shared Svelte component allowlist parity.",
    flags: [
      { flag: "--sibling <path>", description: "Path to sibling repo checkout (GitPulse or GitPulse-labs)" },
      { flag: "--json", description: "Machine-readable JSON output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 every present check matches · 1 stale or unverifiable · 2 usage",
  });
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  let sibling;
  let json = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") json = true;
    else if (arg === "--sibling" && argv[i + 1]) sibling = argv[++i];
    else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { sibling, json };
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
  const result = collect({ sibling: args.sibling });
  const { ok, summary } = summarize(result.rows);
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
