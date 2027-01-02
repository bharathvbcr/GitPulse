#!/usr/bin/env bun
/**
 * Self-contained shared contracts conformance check for Waylode (GitPulse).
 *
 * Verifies without requiring sibling checkouts:
 * 1. `packages/shared-contracts/manifest.json` SHA-256 integrity for all files and bundle digest.
 * 2. No duplicated `contracts/serve.ops.schema.json` remains in the repo.
 * 3. Vendored DevCouncil crates match `packages/shared-contracts/schema-versions/v1.json`
 *    (all wire/store compatibility constants strictly enforced; `csr_graph_version` and
 *    `resolution_reuse_epoch` vendored-pin lag reported explicitly and enforced under `--strict-vendored`).
 * 4. `src-tauri/src/mcp/devmap_parity.rs` `TOOL_NAMES` is a subset of `packages/shared-contracts/devmap-tools.json`.
 * 5. `src-tauri/src/harness/protocol.rs` `PROTOCOL_VERSION` matches `packages/shared-contracts/serve.ops.schema.json`.
 * 6. `src-tauri/tauri.conf.json` bundles `../packages/shared-contracts/manifest.json` as `contracts/manifest.json`.
 * 7. `protocols/release-train/v1.json` `repositories.GitPulse.repo` matches `src-tauri/Cargo.toml`
 *    `package.repository` and every expanded `required_assets` entry exists in `expectedAssetNames()`.
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  readDevmapTools,
  readSchemaVersions,
  readServeOpsSchema,
  verifyContractGovernance,
  verifyManifest,
  verifyReleaseTrainManifest,
} from "../packages/shared-contracts/index.mjs";
import { expectedAssetNames } from "./check-release-assets.mjs";
import { gitpulseToolNames } from "./check-schema-parity.mjs";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Extracts one `pub const NAME: <int | &str> = <val>;` from Rust source text.
 * @param {string} src
 * @param {string} name
 * @returns {number | string | null}
 */
function rustConst(src, name) {
  const re = new RegExp(
    `pub(?:\\([^)]*\\))?\\s+const\\s+${name}:\\s*(?:[iu](?:8|16|32|64|size)\\s*=\\s*(\\d+)|&(?:'static\\s+)?str\\s*=\\s*"([^"]+)")\\s*;`,
  );
  const m = re.exec(src);
  if (!m) return null;
  return m[1] !== undefined ? Number(m[1]) : m[2];
}

/**
 * Extracts the GitHub `owner/repo` slug from `[package] repository = "..."` in Cargo.toml.
 * @param {string} cargoToml
 * @returns {string | null}
 */
function cargoRepositorySlug(cargoToml) {
  const lines = cargoToml.replace(/\r\n/g, "\n").split("\n");
  let inPackage = false;
  let repoUrl = null;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      if (inPackage) break;
      inPackage = trimmed === "[package]";
      continue;
    }
    if (!inPackage) continue;
    const repoMatch = /^repository\s*=\s*"([^"]+)"\s*$/.exec(trimmed);
    if (repoMatch) {
      repoUrl = repoMatch[1].trim();
      break;
    }
  }
  if (!repoUrl) return null;
  const slugMatch = /^https?:\/\/github\.com\/([A-Za-z0-9._-]+\/[A-Za-z0-9._-]+?)(?:\.git)?\/?$/i.exec(repoUrl);
  return slugMatch ? slugMatch[1] : null;
}

/**
 * @param {string} pattern
 * @param {string} tag
 * @returns {string}
 */
function expandReleaseAssetPattern(pattern, tag) {
  const version = tag.startsWith("v") ? tag.slice(1) : tag;
  return pattern.replaceAll("{tag}", tag).replaceAll("{version}", version);
}

/**
 * @param {string} [root]
 * @param {{ strictVendored?: boolean }} [options]
 * @returns {{ ok: boolean, version: string, digest: string, errors: string[], warnings: string[] }}
 */
export function checkContracts(root = DEFAULT_ROOT, options = {}) {
  const { strictVendored = false } = options;
  const pkgDir = path.join(root, "packages", "shared-contracts");
  /** @type {string[]} */
  const errors = [];
  /** @type {string[]} */
  const warnings = [];

  if (!existsSync(path.join(pkgDir, "manifest.json"))) {
    return {
      ok: false,
      version: "",
      digest: "",
      errors: [`missing ${path.join(pkgDir, "manifest.json")}`],
      warnings,
    };
  }

  const manifestResult = verifyManifest(pkgDir);
  errors.push(...manifestResult.errors);

  const governanceResult = verifyContractGovernance(pkgDir, { repoName: "GitPulse" });
  errors.push(...governanceResult.errors);

  const legacyServeCopy = path.join(root, "contracts", "serve.ops.schema.json");
  if (existsSync(legacyServeCopy)) {
    errors.push(
      "contracts/serve.ops.schema.json still exists; remove duplicated copy and consume packages/shared-contracts/serve.ops.schema.json",
    );
  }

  const pkgV1Path = path.join(pkgDir, "schema-versions", "v1.json");
  const repoV1Path = path.join(root, "protocols", "schema-versions", "v1.json");
  if (!existsSync(repoV1Path)) {
    errors.push(`missing ${repoV1Path}`);
  } else if (readFileSync(repoV1Path, "utf8") !== readFileSync(pkgV1Path, "utf8")) {
    errors.push("protocols/schema-versions/v1.json differs from packages/shared-contracts/schema-versions/v1.json");
  }

  // Verify vendored crate schema constants against pinned schema-versions/v1.json
  const v1 = readSchemaVersions(pkgDir);
  /** @type {Array<{ file: string, constant: string, expected: number | string, pinLagAllowed?: boolean, minReaderFloor?: number }>} */
  const checks = [
    {
      file: "src-tauri/vendored/devmap-store/src/schema.rs",
      constant: "CURRENT_SCHEMA_VERSION",
      expected: v1.devmap_store.current_schema_version,
      minReaderFloor: v1.devmap_store.min_reader_schema_version,
    },
    { file: "src-tauri/vendored/devmap-store/src/schema.rs", constant: "MIN_READER_SCHEMA_VERSION", expected: v1.devmap_store.min_reader_schema_version },
    {
      file: "src-tauri/vendored/devmap-extract/src/cache.rs",
      constant: "EXTRACTION_SCHEMA_VERSION",
      expected: String(v1.devmap_formats.extraction_schema_version),
      pinLagAllowed: true,
    },
    { file: "src-tauri/vendored/devmap-query/src/code_graph.rs", constant: "CODE_GRAPH_SCHEMA_VERSION", expected: v1.devmap_formats.code_graph_schema_version },
    { file: "src-tauri/vendored/devmap-query/src/contract.rs", constant: "HOST_CONTRACT_VERSION", expected: v1.devmap_formats.host_contract_version },
    { file: "src-tauri/vendored/dc-store/src/lib.rs", constant: "SCHEMA_VERSION", expected: v1.dc_store.schema_version },
    { file: "src-tauri/vendored/dc-store/src/workbench/mod.rs", constant: "WORKBENCH_SCHEMA", expected: v1.dc_store.workbench_schema },
    { file: "src-tauri/vendored/dc-evidence/src/lib.rs", constant: "SCHEMA_VERSION", expected: v1.dc_evidence.schema_version },
    { file: "src-tauri/vendored/dc-grep/src/lib.rs", constant: "SCHEMA_VERSION", expected: v1.dc_grep.schema_version },
    { file: "src-tauri/vendored/dc-grep/src/index.rs", constant: "CACHE_SCHEMA", expected: v1.dc_grep.cache_schema },
    { file: "src-tauri/vendored/dc-grep/src/lexical/store.rs", constant: "SCHEMA", expected: v1.dc_grep.lexical_schema },
    { file: "src-tauri/vendored/dc-grep/src/lexical/ingest.rs", constant: "ENCODED_SCHEMA", expected: v1.dc_grep.lexical_encoded_schema },
    // Vendored snapshot may lag DevCouncil HEAD on internal cache/CSR/backward-compatible lease formats until next re-vendor.
    { file: "src-tauri/vendored/devmap-query/src/stacked.rs", constant: "STACK_FORMAT_VERSION", expected: v1.devmap_formats.stack_lease_format, pinLagAllowed: true },
    { file: "src-tauri/vendored/devmap-store/src/csr/graph.rs", constant: "DC_GRAPH_VERSION", expected: v1.devmap_formats.csr_graph_version, pinLagAllowed: true },
    { file: "src-tauri/vendored/devmap-resolve/src/resolver/resolve_all.rs", constant: "RESOLUTION_REUSE_EPOCH", expected: String(v1.devmap_formats.resolution_reuse_epoch), pinLagAllowed: true },
  ];

  for (const { file, constant, expected, pinLagAllowed, minReaderFloor } of checks) {
    const full = path.join(root, file);
    if (!existsSync(full)) {
      errors.push(`missing ${file}`);
      continue;
    }
    const actual = rustConst(readFileSync(full, "utf8"), constant);
    if (actual === null) {
      errors.push(`${file}: constant ${constant} not found`);
    } else if (actual !== expected) {
      const msg = `${file}: ${constant} is ${JSON.stringify(actual)}, shared contracts v1.json pins ${JSON.stringify(expected)}`;
      const withinReaderFloor =
        typeof minReaderFloor === "number" &&
        typeof actual === "number" &&
        typeof expected === "number" &&
        actual >= minReaderFloor &&
        actual < expected;
      if ((pinLagAllowed || withinReaderFloor) && !strictVendored) {
        warnings.push(`${msg} (vendored pin lag; re-vendor DevCouncil to align)`);
      } else {
        errors.push(msg);
      }
    }
  }

  // Verify protocol manifests agree with shared contracts schema-versions/v1.json
  // (and therefore vendored Rust constants checked above) on host_contract_version.
  const expectedHostContract = v1.devmap_formats.host_contract_version;
  const protoSchemaPath = path.join(root, "protocols", "schema-versions", "v1.json");
  if (!existsSync(protoSchemaPath)) {
    errors.push("missing protocols/schema-versions/v1.json");
  } else {
    const protoSchema = JSON.parse(readFileSync(protoSchemaPath, "utf8"));
    const actualProtoHostContract = protoSchema?.devmap_formats?.host_contract_version;
    if (actualProtoHostContract !== expectedHostContract) {
      errors.push(
        `protocols/schema-versions/v1.json: devmap_formats.host_contract_version is ${JSON.stringify(actualProtoHostContract)}, shared contracts v1.json pins ${JSON.stringify(expectedHostContract)}`,
      );
    }
  }

  const repoReleaseTrainPath = path.join(root, "protocols", "release-train", "v1.json");
  const releaseTrainResult = verifyReleaseTrainManifest(pkgDir, {
    repoReleaseTrainPath,
  });
  errors.push(...releaseTrainResult.errors);

  // Verify release-train/v1.json parity against WayLode's Cargo.toml repo identity
  // and check-release-assets.mjs expectedAssetNames().
  if (existsSync(repoReleaseTrainPath)) {
    const train = JSON.parse(readFileSync(repoReleaseTrainPath, "utf8"));
    const gpEntry = train?.repositories?.GitPulse;
    if (!gpEntry || typeof gpEntry !== "object") {
      errors.push("protocols/release-train/v1.json: missing repositories.GitPulse entry");
    } else {
      const cargoTomlPath = path.join(root, "src-tauri", "Cargo.toml");
      if (!existsSync(cargoTomlPath)) {
        errors.push("missing src-tauri/Cargo.toml");
      } else {
        const cargoSlug = cargoRepositorySlug(readFileSync(cargoTomlPath, "utf8"));
        if (!cargoSlug) {
          errors.push("src-tauri/Cargo.toml: could not parse GitHub owner/repo from [package].repository");
        } else if (gpEntry.repo !== cargoSlug) {
          errors.push(
            `protocols/release-train/v1.json: repositories.GitPulse.repo is ${JSON.stringify(gpEntry.repo)}, but src-tauri/Cargo.toml declares ${JSON.stringify(cargoSlug)}`,
          );
        }
      }

      const targetTag = typeof gpEntry.target_tag === "string" ? gpEntry.target_tag.trim() : "";
      if (!targetTag) {
        errors.push("protocols/release-train/v1.json: repositories.GitPulse.target_tag is missing");
      } else {
        const version = targetTag.startsWith("v") ? targetTag.slice(1) : targetTag;
        const expectedSet = new Set(expectedAssetNames(version));
        const requiredPatterns = Array.isArray(gpEntry.required_assets) ? gpEntry.required_assets : [];
        const expanded = requiredPatterns.map((pat) => expandReleaseAssetPattern(String(pat), targetTag));
        const missing = expanded.filter((name) => !expectedSet.has(name));
        if (missing.length > 0) {
          errors.push(
            `protocols/release-train/v1.json: repositories.GitPulse.required_assets contains asset(s) absent from scripts/check-release-assets.mjs expectedAssetNames(${JSON.stringify(version)}): ${missing.join(", ")}`,
          );
        }
      }
    }
  }

  // Verify compat.rs derives COMPAT_MANIFEST_DIGEST from build.rs rather than hardcoding a hex digest
  const compatPath = path.join(root, "src-tauri", "src", "tool_install", "compat.rs");
  if (!existsSync(compatPath)) {
    errors.push(`missing ${compatPath}`);
  } else {
    const compatSrc = readFileSync(compatPath, "utf8");
    const derivedPattern =
      /pub\s+const\s+COMPAT_MANIFEST_DIGEST:\s*&str\s*=\s*env!\(\s*"WAYLODE_COMPAT_MANIFEST_DIGEST"\s*\)\s*;/;
    if (!derivedPattern.test(compatSrc)) {
      errors.push(
        'src-tauri/src/tool_install/compat.rs must derive COMPAT_MANIFEST_DIGEST from env!("WAYLODE_COMPAT_MANIFEST_DIGEST") instead of hardcoding a hex digest',
      );
    }
  }

  // Verify Waylode MCP TOOL_NAMES is a subset of devmap-tools.json upstream_tools
  const parityPath = path.join(root, "src-tauri", "src", "mcp", "devmap_parity.rs");
  if (!existsSync(parityPath)) {
    errors.push(`missing ${parityPath}`);
  } else {
    const ours = gitpulseToolNames(readFileSync(parityPath, "utf8"));
    const toolsDoc = readDevmapTools(pkgDir);
    const upstream = Array.isArray(toolsDoc.upstream_tools) ? toolsDoc.upstream_tools : [];
    if (!ours || ours.length === 0) {
      errors.push("src-tauri/src/mcp/devmap_parity.rs: TOOL_NAMES not found");
    } else {
      const published = new Set(upstream);
      const unknown = ours.filter((name) => !published.has(name));
      if (unknown.length > 0) {
        errors.push(`src-tauri/src/mcp/devmap_parity.rs names tools absent from devmap-tools.json: ${unknown.join(", ")}`);
      }
    }
  }

  // Verify serve.ops.schema.json protocol version matches harness/protocol.rs
  const protocolPath = path.join(root, "src-tauri", "src", "harness", "protocol.rs");
  if (!existsSync(protocolPath)) {
    errors.push(`missing ${protocolPath}`);
  } else {
    const protocolSrc = readFileSync(protocolPath, "utf8");
    const actualProtocol = rustConst(protocolSrc, "PROTOCOL_VERSION");
    const serveSchema = readServeOpsSchema(pkgDir);
    if (actualProtocol !== serveSchema.protocol) {
      errors.push(
        `src-tauri/src/harness/protocol.rs PROTOCOL_VERSION is ${JSON.stringify(actualProtocol)}, shared contracts serve.ops.schema.json pins ${JSON.stringify(serveSchema.protocol)}`,
      );
    }
  }

  // Verify Tauri bundle includes manifest.json for offline desktop verification
  const tauriConfPath = path.join(root, "src-tauri", "tauri.conf.json");
  if (!existsSync(tauriConfPath)) {
    errors.push(`missing ${tauriConfPath}`);
  } else {
    const tauriConf = JSON.parse(readFileSync(tauriConfPath, "utf8"));
    const resources = tauriConf?.bundle?.resources;
    const bundledTarget = resources && typeof resources === "object" ? resources["../packages/shared-contracts/manifest.json"] : undefined;
    if (bundledTarget !== "contracts/manifest.json") {
      errors.push(
        'src-tauri/tauri.conf.json bundle.resources must map "../packages/shared-contracts/manifest.json" to "contracts/manifest.json"',
      );
    }
  }

  return {
    ok: errors.length === 0,
    version: manifestResult.version,
    digest: manifestResult.digest,
    errors,
    warnings,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const json = process.argv.includes("--json");
  const strictVendored = process.argv.includes("--strict-vendored");
  const res = checkContracts(DEFAULT_ROOT, { strictVendored });
  if (json) {
    process.stdout.write(`${JSON.stringify(res, null, 2)}\n`);
  } else if (res.ok) {
    console.log(`OK: @bharathvbcr/shared-contracts@${res.version} (${res.digest.slice(0, 12)}) verified`);
    for (const warn of res.warnings) console.warn(`WARN: ${warn}`);
  } else {
    console.error(`FAIL: shared contracts check failed (${res.errors.length} error(s)):`);
    for (const err of res.errors) console.error(`  - ${err}`);
  }
  process.exit(res.ok ? 0 : 1);
}
