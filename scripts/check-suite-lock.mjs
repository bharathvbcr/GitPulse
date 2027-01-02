#!/usr/bin/env node
/**
 * Builds and validates `suite-lock.json` for unified 14-binary `waylode-suite-*`
 * release archives: structural integrity, HTTPS-only GitHub Release URLs,
 * high-entropy 64-hex SHA-256 checksums (rejecting synthetic/placeholder
 * digests), complete 14-binary coverage across all 6 required targets, and
 * strict cross-repo schema compatibility (`devmap_store_schema`,
 * `dc_store_schema`, `workbench_schema`).
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { SUITE_BINARIES } from "./check-release-assets.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const SCHEMA_KEYS = ["devmap_store_schema", "dc_store_schema", "workbench_schema"];

export const REQUIRED_COMPONENTS = ["waylode", "devcouncil", "manvi"];

export const REQUIRED_TARGETS = [
  "x86_64-unknown-linux-musl",
  "aarch64-unknown-linux-musl",
  "aarch64-apple-darwin",
  "x86_64-pc-windows-msvc",
  "aarch64-pc-windows-msvc",
];

export { SUITE_BINARIES };

/** Unix-only binaries bundled in Linux and macOS suite archives (omitted on Windows). */
export const UNIX_SUITE_BINARIES = ["waylode-cred-broker"];

/** Linux-only companion binaries bundled beside `manvi` in Linux suite archives. */
export const LINUX_SUITE_BINARIES = ["manvi-proxy-bridge"];

/**
 * Returns the exact required binary list for `target`:
 * on Unix targets (Linux and macOS) includes `waylode-cred-broker`;
 * on Linux targets also includes `manvi-proxy-bridge`;
 * on Windows targets returns the cross-platform list alone.
 *
 * @param {string} target
 * @returns {string[]}
 */
export function expectedSuiteBinaries(target) {
  if (target.includes("windows")) {
    return [...SUITE_BINARIES];
  }
  return target.includes("linux")
    ? [...SUITE_BINARIES, ...UNIX_SUITE_BINARIES, ...LINUX_SUITE_BINARIES]
    : [...SUITE_BINARIES, ...UNIX_SUITE_BINARIES];
}

const VALID_FORMATS = new Set(["tar.gz", "zip"]);
const SHA256_RE = /^[0-9a-f]{64}$/;
const COMMIT_SHA_RE = /^[0-9a-f]{40}$/;
const TAG_RE = /^v[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$/;
const REPO_RE = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const HEX_DIGITS = "0123456789abcdef";

/** @param {unknown} value */
function isPositiveInt(value) {
  return typeof value === "number" && Number.isInteger(value) && value > 0;
}

/**
 * Returns true if `hex` is not a valid 64-char lowercase hex SHA-256 digest
 * or exhibits obvious synthetic/placeholder structure (all-zero, repeated
 * characters, short periodic patterns, long identical runs, sequential runs,
 * or abnormally low distinct-character diversity).
 *
 * @param {unknown} hex
 * @returns {boolean}
 */
export function isSyntheticSha256(hex) {
  if (typeof hex !== "string" || !SHA256_RE.test(hex)) return true;
  if (/^0+$/.test(hex)) return true;
  // Reject any run of 12+ identical hex characters (e.g. "1111...01", "aaaa...").
  if (/([0-9a-f])\1{11,}/.test(hex)) return true;
  // Reject short periodic repeats (periods 1, 2, 4, 8, 16, 32).
  for (const period of [1, 2, 4, 8, 16, 32]) {
    /** @type {string} */
    const unit = hex.slice(0, period);
    if (unit.repeat(64 / period) === hex) return true;
  }
  // Reject low character diversity (real SHA-256 averages ~15.7 distinct hex digits).
  if (new Set(hex).size < 8) return true;
  // Reject ascending or descending sequential cyclic hex runs of length >= 12.
  let asc = 1;
  let desc = 1;
  for (let i = 1; i < hex.length; i += 1) {
    const prev = HEX_DIGITS.indexOf(hex[i - 1]);
    const curr = HEX_DIGITS.indexOf(hex[i]);
    asc = (prev + 1) % 16 === curr ? asc + 1 : 1;
    desc = (prev + 15) % 16 === curr ? desc + 1 : 1;
    if (asc >= 12 || desc >= 12) return true;
  }
  return false;
}

/**
 * @param {string} target
 * @returns {"tar.gz" | "zip"}
 */
export function suiteArchiveFormat(target) {
  return target.includes("windows") ? "zip" : "tar.gz";
}

/**
 * @param {string} version
 * @param {string} target
 * @returns {string}
 */
export function suiteArchiveName(version, target) {
  return `waylode-suite-${version}-${target}.${suiteArchiveFormat(target)}`;
}

/**
 * Reads the live cross-repo schema numbers directly from the vendored Rust
 * sources so `suite-lock.json` never drifts from the compiled binaries.
 *
 * @param {string} [repoRoot]
 * @returns {{ devmap_store_schema: number, dc_store_schema: number, workbench_schema: number }}
 */
export function readSuiteSchemas(repoRoot = REPO_ROOT) {
  const devmapSrc = readFileSync(path.join(repoRoot, "src-tauri", "vendored", "devmap-store", "src", "schema.rs"), "utf8");
  const dcStoreSrc = readFileSync(path.join(repoRoot, "src-tauri", "vendored", "dc-store", "src", "lib.rs"), "utf8");
  const workbenchSrc = readFileSync(path.join(repoRoot, "src-tauri", "vendored", "dc-store", "src", "workbench", "mod.rs"), "utf8");

  const devmapMatch = /pub const CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)\s*;/.exec(devmapSrc);
  const dcStoreMatch = /pub const SCHEMA_VERSION:\s*u32\s*=\s*(\d+)\s*;/.exec(dcStoreSrc);
  const workbenchMatch = /pub const WORKBENCH_SCHEMA:\s*i64\s*=\s*(\d+)\s*;/.exec(workbenchSrc);

  if (!devmapMatch) throw new Error("Cannot read CURRENT_SCHEMA_VERSION from vendored devmap-store/src/schema.rs");
  if (!dcStoreMatch) throw new Error("Cannot read SCHEMA_VERSION from vendored dc-store/src/lib.rs");
  if (!workbenchMatch) throw new Error("Cannot read WORKBENCH_SCHEMA from vendored dc-store/src/workbench/mod.rs");

  return {
    devmap_store_schema: Number(devmapMatch[1]),
    dc_store_schema: Number(dcStoreMatch[1]),
    workbench_schema: Number(workbenchMatch[1]),
  };
}

/**
 * Reads the shared companion pin manifest (`sidecar-pins.json`).
 *
 * @param {string} [repoRoot]
 * @returns {{ devmap_rev: string, dc_compat_rev: string, manvi_rev: string }}
 */
export function readSidecarPins(repoRoot = REPO_ROOT) {
  const raw = readFileSync(path.join(repoRoot, "sidecar-pins.json"), "utf8");
  const doc = JSON.parse(raw);
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) {
    throw new Error("sidecar-pins.json must be a JSON object");
  }
  if (typeof doc.devmap_rev !== "string" || !COMMIT_SHA_RE.test(doc.devmap_rev)) {
    throw new Error(`sidecar-pins.json missing valid 40-char devmap_rev (got ${JSON.stringify(doc.devmap_rev)})`);
  }
  if (typeof doc.dc_compat_rev !== "string" || !COMMIT_SHA_RE.test(doc.dc_compat_rev)) {
    throw new Error(`sidecar-pins.json missing valid 40-char dc_compat_rev (got ${JSON.stringify(doc.dc_compat_rev)})`);
  }
  if (doc.dc_compat_rev !== doc.devmap_rev) {
    throw new Error(`sidecar-pins.json dc_compat_rev (${doc.dc_compat_rev}) must match devmap_rev (${doc.devmap_rev})`);
  }
  if (typeof doc.manvi_rev !== "string" || !COMMIT_SHA_RE.test(doc.manvi_rev)) {
    throw new Error(`sidecar-pins.json missing valid 40-char manvi_rev (got ${JSON.stringify(doc.manvi_rev)})`);
  }
  return { devmap_rev: doc.devmap_rev, dc_compat_rev: doc.dc_compat_rev, manvi_rev: doc.manvi_rev };
}

/**
 * Dynamically builds a unified `suite-lock.json` document from GitHub's
 * computed SHA-256 digests for the uploaded `waylode-suite-*` archives.
 *
 * @param {{
 *   repo: string,
 *   tag: string,
 *   version?: string,
 *   assets: Array<{ name: string, digest: string }>,
 *   schemas: { devmap_store_schema: number, dc_store_schema: number, workbench_schema: number },
 *   pins: { devmap_rev: string, manvi_rev: string },
 * }} input
 */
export function buildSuiteLock({ repo, tag, version, assets, schemas, pins }) {
  const cleanVersion = version ?? String(tag ?? "").replace(/^v/, "");
  const digestByName = new Map();
  for (const asset of assets) {
    const raw = typeof asset.digest === "string" ? asset.digest : "";
    const hex = (raw.startsWith("sha256:") ? raw.slice("sha256:".length) : raw).toLowerCase();
    digestByName.set(asset.name, hex);
  }

  /** @type {Record<string, { assets: Array<{ name: string, url: string, sha256: string, format: string, binaries: string[] }> }>} */
  const targets = {};
  for (const target of REQUIRED_TARGETS) {
    const name = suiteArchiveName(cleanVersion, target);
    const sha256 = digestByName.get(name);
    if (!sha256) {
      throw new Error(`Cannot generate suite-lock.json: missing uploaded suite archive ${name}`);
    }
    targets[target] = {
      assets: [
        {
          name,
          url: `https://github.com/${repo}/releases/download/${tag}/${name}`,
          sha256,
          format: suiteArchiveFormat(target),
          binaries: expectedSuiteBinaries(target),
        },
      ],
    };
  }

  const normalizedSchemas = {
    devmap_store_schema: schemas.devmap_store_schema,
    dc_store_schema: schemas.dc_store_schema,
    workbench_schema: schemas.workbench_schema,
  };

  return {
    schema_version: 1,
    suite_version: tag,
    repo,
    schemas: { ...normalizedSchemas },
    components: {
      waylode: {
        repo,
        tag,
        schemas: { ...normalizedSchemas },
      },
      devcouncil: {
        repo: "bharathvbcr/DevCouncil",
        rev: pins.devmap_rev,
        schemas: { ...normalizedSchemas },
      },
      manvi: {
        repo: "bharathvbcr/Manvi",
        rev: pins.manvi_rev,
        schemas: { ...normalizedSchemas },
      },
    },
    targets,
  };
}

/**
 * Validates a unified `suite-lock.json` document.
 *
 * @param {any} lock
 * @returns {string[]}
 */
export function validateSuiteLock(lock) {
  const errors = [];

  if (!lock || typeof lock !== "object" || Array.isArray(lock)) {
    return ["suite-lock.json must be a JSON object"];
  }

  if (lock.schema_version !== 1) {
    errors.push(`schema_version must be 1 (got ${JSON.stringify(lock.schema_version)})`);
  }

  if (typeof lock.suite_version !== "string" || !TAG_RE.test(lock.suite_version)) {
    errors.push(`suite_version must match vMAJOR.MINOR.PATCH (got ${JSON.stringify(lock.suite_version)})`);
  }

  const repo = typeof lock.repo === "string" ? lock.repo : lock.components?.waylode?.repo;
  if (typeof repo !== "string" || !REPO_RE.test(repo) || repo.includes("..")) {
    errors.push(`repo must be owner/repo (got ${JSON.stringify(repo)})`);
  }

  const rootSchemas = lock.schemas;
  if (!rootSchemas || typeof rootSchemas !== "object" || Array.isArray(rootSchemas)) {
    errors.push("top-level schemas object is required");
  } else {
    for (const key of SCHEMA_KEYS) {
      if (!isPositiveInt(rootSchemas[key])) {
        errors.push(`schemas.${key} must be a positive integer (got ${JSON.stringify(rootSchemas[key])})`);
      }
    }
  }

  const components = lock.components;
  if (!components || typeof components !== "object" || Array.isArray(components)) {
    errors.push("components object is required");
    return errors;
  }

  for (const name of REQUIRED_COMPONENTS) {
    const comp = components[name];
    if (!comp || typeof comp !== "object" || Array.isArray(comp)) {
      errors.push(`missing required component "${name}"`);
      continue;
    }

    if (typeof comp.repo !== "string" || !REPO_RE.test(comp.repo) || comp.repo.includes("..")) {
      errors.push(`components.${name}.repo must be owner/repo (got ${JSON.stringify(comp.repo)})`);
    }

    if (name === "waylode") {
      if (typeof comp.tag !== "string" || !TAG_RE.test(comp.tag)) {
        errors.push(`components.${name}.tag must match vMAJOR.MINOR.PATCH (got ${JSON.stringify(comp.tag)})`);
      } else if (typeof lock.suite_version === "string" && comp.tag !== lock.suite_version) {
        errors.push(`components.waylode.tag (${comp.tag}) must match suite_version (${lock.suite_version})`);
      }
    } else if (typeof comp.rev !== "string" || !COMMIT_SHA_RE.test(comp.rev)) {
      errors.push(`components.${name}.rev must be a 40-char lowercase hex commit SHA (got ${JSON.stringify(comp.rev)})`);
    }

    if (!comp.schemas || typeof comp.schemas !== "object" || Array.isArray(comp.schemas)) {
      errors.push(`components.${name}.schemas object is required`);
    } else {
      for (const key of SCHEMA_KEYS) {
        if (!isPositiveInt(comp.schemas[key])) {
          errors.push(`components.${name}.schemas.${key} must be a positive integer`);
        } else if (rootSchemas && isPositiveInt(rootSchemas[key]) && comp.schemas[key] !== rootSchemas[key]) {
          errors.push(
            `schema incompatibility: components.${name}.schemas.${key} (${comp.schemas[key]}) != suite schemas.${key} (${rootSchemas[key]})`,
          );
        }
      }
    }
  }

  const targets = lock.targets;
  if (!targets || typeof targets !== "object" || Array.isArray(targets)) {
    errors.push("top-level targets object is required");
    return errors;
  }

  const expectedPrefix =
    typeof repo === "string" && REPO_RE.test(repo) && typeof lock.suite_version === "string" && TAG_RE.test(lock.suite_version)
      ? `https://github.com/${repo}/releases/download/${lock.suite_version}/`
      : null;

  for (const target of REQUIRED_TARGETS) {
    if (!targets[target]) {
      errors.push(`targets is missing required target "${target}"`);
    }
  }

  for (const [target, targetSpec] of Object.entries(targets)) {
    if (!targetSpec || !Array.isArray(targetSpec.assets) || targetSpec.assets.length !== 1) {
      errors.push(`targets.${target}.assets must contain exactly one unified suite archive`);
      continue;
    }

    const expectedFormat = suiteArchiveFormat(target);
    const expectedVersion = typeof lock.suite_version === "string" ? lock.suite_version.replace(/^v/, "") : "";
    const expectedArchive = expectedVersion ? suiteArchiveName(expectedVersion, target) : null;

    for (const [idx, asset] of targetSpec.assets.entries()) {
      const loc = `targets.${target}.assets[${idx}]`;
      if (!asset || typeof asset !== "object") {
        errors.push(`${loc} must be an object`);
        continue;
      }
      if (typeof asset.name !== "string" || asset.name.length === 0 || asset.name.includes("/") || asset.name.includes("..")) {
        errors.push(`${loc}.name must be a safe filename`);
      } else if (expectedArchive && asset.name !== expectedArchive) {
        errors.push(`${loc}.name (${asset.name}) must be unified suite archive ${expectedArchive}`);
      }
      if (typeof asset.url !== "string" || !asset.url.startsWith("https://")) {
        errors.push(`${loc}.url must be an https:// URL`);
      } else if (expectedPrefix && !asset.url.startsWith(expectedPrefix)) {
        errors.push(`${loc}.url (${asset.url}) must start with ${expectedPrefix}`);
      } else if (typeof asset.name === "string" && !asset.url.endsWith(`/${asset.name}`)) {
        errors.push(`${loc}.url must end with /${asset.name}`);
      }
      if (typeof asset.sha256 !== "string" || !SHA256_RE.test(asset.sha256) || /^0+$/.test(asset.sha256)) {
        errors.push(`${loc}.sha256 must be a non-zero 64-char lowercase hex digest`);
      } else if (isSyntheticSha256(asset.sha256)) {
        errors.push(`${loc}.sha256 appears to be a synthetic or low-entropy placeholder digest`);
      }
      if (!VALID_FORMATS.has(asset.format) || asset.format !== expectedFormat) {
        errors.push(`${loc}.format must be "${expectedFormat}" for target "${target}" (got ${JSON.stringify(asset.format)})`);
      }
      if (!Array.isArray(asset.binaries) || asset.binaries.length === 0) {
        errors.push(`${loc}.binaries must be a non-empty array`);
      }
    }
  }

  // Verify complete, duplicate-free target-aware binary coverage per required target
  // (with manvi-proxy-bridge on Linux targets).
  for (const target of REQUIRED_TARGETS) {
    const expectedBins = expectedSuiteBinaries(target);
    const expectedSet = new Set(expectedBins);
    const seen = new Set();
    const assets = targets[target]?.assets ?? [];
    for (const asset of assets) {
      for (const bin of asset?.binaries ?? []) {
        if (seen.has(bin)) {
          errors.push(`target ${target}: duplicate binary "${bin}"`);
        } else {
          seen.add(bin);
        }
        if (!expectedSet.has(bin)) {
          errors.push(`target ${target}: unexpected binary "${bin}"`);
        }
      }
    }
    for (const expectedBin of expectedBins) {
      if (!seen.has(expectedBin)) {
        errors.push(`target ${target}: missing required suite binary "${expectedBin}"`);
      }
    }
  }

  return errors;
}

/**
 * Runs the repository CI gate (`bun run check:suite-lock`):
 * - Refuses any committed `distribution/suite-lock.json` that fails strict
 *   validation (including synthetic/placeholder digests).
 * - Verifies live vendored schema numbers and `sidecar-pins.json`.
 * - Dry-runs `buildSuiteLock()` -> `validateSuiteLock()` and self-tests
 *   synthetic digest rejection.
 *
 * @param {string} [repoRoot]
 * @returns {{ ok: false, errors: string[] } | {
 *   ok: true,
 *   errors?: undefined,
 *   version: string,
 *   schemas: ReturnType<typeof readSuiteSchemas>,
 *   pins: ReturnType<typeof readSidecarPins>,
 * }}
 */
export function checkRepositorySuiteLock(repoRoot = REPO_ROOT) {
  const committedLockPath = path.join(repoRoot, "distribution", "suite-lock.json");
  if (existsSync(committedLockPath)) {
    const raw = readFileSync(committedLockPath, "utf8");
    const errors = validateSuiteLock(JSON.parse(raw));
    if (errors.length > 0) {
      return { ok: false, errors: [`committed distribution/suite-lock.json is invalid:`, ...errors] };
    }
  }

  const pkg = JSON.parse(readFileSync(path.join(repoRoot, "package.json"), "utf8"));
  const version = String(pkg.version ?? "");
  const tag = `v${version}`;
  const schemas = readSuiteSchemas(repoRoot);
  const pins = readSidecarPins(repoRoot);
  const fakeAssets = REQUIRED_TARGETS.map((target) => {
    const name = suiteArchiveName(version, target);
    const digest = `sha256:${createHash("sha256").update(`suite-lock-self-test:${tag}:${name}`).digest("hex")}`;
    return { name, digest };
  });

  const generated = buildSuiteLock({
    repo: "bharathvbcr/WayLode",
    tag,
    version,
    assets: fakeAssets,
    schemas,
    pins,
  });
  const errors = validateSuiteLock(generated);
  if (errors.length > 0) {
    return { ok: false, errors };
  }

  // Self-test: synthetic placeholder digests must be rejected.
  const synthetic = JSON.parse(JSON.stringify(generated));
  synthetic.targets["x86_64-unknown-linux-musl"].assets[0].sha256 = `${"1".repeat(62)}01`;
  const syntheticErrors = validateSuiteLock(synthetic);
  if (!syntheticErrors.some((e) => e.includes("synthetic"))) {
    return { ok: false, errors: ["self-test failed: validateSuiteLock did not reject synthetic repeated-character digest"] };
  }

  // Self-test: Linux targets must require manvi-proxy-bridge and non-Linux targets must reject it.
  const missingBridge = JSON.parse(JSON.stringify(generated));
  missingBridge.targets["x86_64-unknown-linux-musl"].assets[0].binaries = [...SUITE_BINARIES, ...UNIX_SUITE_BINARIES];
  if (!validateSuiteLock(missingBridge).some((e) => e.includes('missing required suite binary "manvi-proxy-bridge"'))) {
    return { ok: false, errors: ["self-test failed: validateSuiteLock did not require manvi-proxy-bridge on Linux"] };
  }
  const extraBridge = JSON.parse(JSON.stringify(generated));
  extraBridge.targets["aarch64-apple-darwin"].assets[0].binaries = [...SUITE_BINARIES, ...UNIX_SUITE_BINARIES, "manvi-proxy-bridge"];
  if (!validateSuiteLock(extraBridge).some((e) => e.includes('unexpected binary "manvi-proxy-bridge"'))) {
    return { ok: false, errors: ["self-test failed: validateSuiteLock did not reject manvi-proxy-bridge on non-Linux target"] };
  }

  // Self-test: Linux and macOS targets must require waylode-cred-broker and Windows targets must reject it.
  for (const unixTarget of ["x86_64-unknown-linux-musl", "aarch64-apple-darwin"]) {
    const missingBroker = JSON.parse(JSON.stringify(generated));
    missingBroker.targets[unixTarget].assets[0].binaries = expectedSuiteBinaries(unixTarget).filter(
      (bin) => bin !== "waylode-cred-broker",
    );
    if (!validateSuiteLock(missingBroker).some((e) => e.includes('missing required suite binary "waylode-cred-broker"'))) {
      return {
        ok: false,
        errors: [`self-test failed: validateSuiteLock did not require waylode-cred-broker on ${unixTarget}`],
      };
    }
  }
  const extraWindowsBroker = JSON.parse(JSON.stringify(generated));
  extraWindowsBroker.targets["x86_64-pc-windows-msvc"].assets[0].binaries = [...SUITE_BINARIES, "waylode-cred-broker"];
  if (!validateSuiteLock(extraWindowsBroker).some((e) => e.includes('unexpected binary "waylode-cred-broker"'))) {
    return { ok: false, errors: ["self-test failed: validateSuiteLock did not reject waylode-cred-broker on Windows target"] };
  }

  return { ok: true, version: tag, schemas, pins };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv[2]) {
    const lockPath = path.resolve(process.argv[2]);
    const raw = readFileSync(lockPath, "utf8");
    const lock = JSON.parse(raw);
    const errors = validateSuiteLock(lock);
    if (errors.length > 0) {
      console.error(`suite-lock validation failed (${lockPath}):`);
      for (const err of errors) {
        console.error(`  - ${err}`);
      }
      process.exit(1);
    }
    console.log(
      `suite-lock OK (${lock.suite_version}): ${REQUIRED_COMPONENTS.length} components, ${REQUIRED_TARGETS.length} targets, ${SUITE_BINARIES.length} binaries, schemas=${JSON.stringify(lock.schemas)}`,
    );
  } else {
    const res = checkRepositorySuiteLock(REPO_ROOT);
    if (!res.ok) {
      console.error("suite-lock repository gate failed:");
      for (const err of res.errors ?? []) {
        console.error(`  - ${err}`);
      }
      process.exit(1);
    }
    console.log(
      `suite-lock gate OK (${res.version}): ${REQUIRED_TARGETS.length} targets, ${SUITE_BINARIES.length} binaries, schemas=${JSON.stringify(res.schemas)}`,
    );
  }
}
