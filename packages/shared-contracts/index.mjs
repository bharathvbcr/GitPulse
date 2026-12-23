import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const PACKAGE_DIR = path.dirname(fileURLToPath(import.meta.url));
export const MANIFEST_PATH = path.join(PACKAGE_DIR, "manifest.json");
export const SERVE_OPS_SCHEMA_PATH = path.join(PACKAGE_DIR, "serve.ops.schema.json");
export const SCHEMA_VERSIONS_PATH = path.join(PACKAGE_DIR, "schema-versions", "v1.json");
export const RELEASE_TRAIN_PATH = path.join(PACKAGE_DIR, "release-train", "v1.json");
export const DEVMAP_TOOLS_PATH = path.join(PACKAGE_DIR, "devmap-tools.json");

const CANONICAL_RELEASE_ORDER = ["DevCouncil", "Manvi", "GitPulse", "Jarvis"];

/** @param {Buffer | string} content */
export function sha256Hex(content) {
  return createHash("sha256").update(content).digest("hex");
}

/**
 * Computes the deterministic bundle digest for a manifest object.
 * @param {{ package: string, version: string, files: Record<string, string> }} manifest
 */
export function computeManifestDigest(manifest) {
  const lines = [
    `package=${manifest.package}`,
    `version=${manifest.version}`,
    ...Object.keys(manifest.files)
      .sort()
      .map((rel) => `${manifest.files[rel]}  ${rel}`),
    "",
  ];
  return sha256Hex(Buffer.from(lines.join("\n"), "utf8"));
}

export function readManifest(pkgDir = PACKAGE_DIR) {
  return JSON.parse(readFileSync(path.join(pkgDir, "manifest.json"), "utf8"));
}

export function readServeOpsSchemaText(pkgDir = PACKAGE_DIR) {
  return readFileSync(path.join(pkgDir, "serve.ops.schema.json"), "utf8");
}

export function readServeOpsSchema(pkgDir = PACKAGE_DIR) {
  return JSON.parse(readServeOpsSchemaText(pkgDir));
}

export function readSchemaVersions(pkgDir = PACKAGE_DIR) {
  return JSON.parse(readFileSync(path.join(pkgDir, "schema-versions", "v1.json"), "utf8"));
}

export function readReleaseTrain(pkgDir = PACKAGE_DIR) {
  return JSON.parse(readFileSync(path.join(pkgDir, "release-train", "v1.json"), "utf8"));
}

export function readDevmapTools(pkgDir = PACKAGE_DIR) {
  return JSON.parse(readFileSync(path.join(pkgDir, "devmap-tools.json"), "utf8"));
}

/**
 * Verifies every file listed in manifest.json and the canonical bundle digest.
 * @param {string} [pkgDir]
 * @returns {{ ok: boolean, version: string, digest: string, errors: string[] }}
 */
export function verifyManifest(pkgDir = PACKAGE_DIR) {
  const errors = [];
  const manifest = readManifest(pkgDir);
  if (typeof manifest.package !== "string" || !manifest.package) {
    errors.push("manifest.json missing package name");
  }
  if (typeof manifest.version !== "string" || !manifest.version) {
    errors.push("manifest.json missing version");
  }
  if (!manifest.files || typeof manifest.files !== "object") {
    errors.push("manifest.json missing files map");
    return { ok: false, version: manifest.version ?? "", digest: manifest.digest ?? "", errors };
  }
  for (const [rel, expectedSha] of Object.entries(manifest.files).sort(([a], [b]) => a.localeCompare(b))) {
    const full = path.join(pkgDir, rel);
    try {
      const actualSha = sha256Hex(readFileSync(full));
      if (actualSha !== expectedSha) {
        errors.push(`${rel}: sha256 mismatch (expected ${expectedSha}, got ${actualSha})`);
      }
    } catch (err) {
      errors.push(`${rel}: unreadable (${err instanceof Error ? err.message : String(err)})`);
    }
  }
  const expectedDigest = computeManifestDigest(manifest);
  if (manifest.digest !== expectedDigest) {
    errors.push(`manifest digest mismatch (expected ${expectedDigest}, got ${manifest.digest})`);
  }
  return {
    ok: errors.length === 0,
    version: manifest.version,
    digest: manifest.digest,
    errors,
  };
}

/**
 * Verifies release-train/v1.json structural integrity, parity with schema-versions/v1.json,
 * key-list references (`required_schema_keys`), optional justified/typed `schema_overrides`,
 * and optional byte-for-byte parity with a repository mirror copy (`protocols/release-train/v1.json`).
 *
 * Accepts either:
 *   - `verifyReleaseTrainManifest(pkgDir, { repoReleaseTrainPath })`
 *   - `verifyReleaseTrainManifest({ pkgDir, train, schemaVersions, repoReleaseTrainPath })`
 *
 * @param {string | { pkgDir?: string, train?: unknown, schemaVersions?: unknown, repoReleaseTrainPath?: string }} [pkgDirOrOpts]
 * @param {{ repoReleaseTrainPath?: string }} [extraOpts]
 * @returns {{ ok: boolean, errors: string[], expectedSchemas: Record<string, number | string>, resolvedSchemas: Record<string, Record<string, number | string>> }}
 */
export function verifyReleaseTrainManifest(pkgDirOrOpts = PACKAGE_DIR, extraOpts = {}) {
  const opts =
    typeof pkgDirOrOpts === "string" || pkgDirOrOpts === undefined
      ? { pkgDir: pkgDirOrOpts ?? PACKAGE_DIR, ...extraOpts }
      : { pkgDir: PACKAGE_DIR, ...pkgDirOrOpts, ...extraOpts };

  const pkgDir = opts.pkgDir ?? PACKAGE_DIR;
  const errors = [];
  /** @type {Record<string, Record<string, number | string>>} */
  const resolvedSchemas = {};

  let train = opts.train;
  let schemaVersions = opts.schemaVersions;
  const pkgTrainPath = path.join(pkgDir, "release-train", "v1.json");
  const pkgSchemaPath = path.join(pkgDir, "schema-versions", "v1.json");

  if (train === undefined) {
    try {
      train = JSON.parse(readFileSync(pkgTrainPath, "utf8"));
    } catch (err) {
      errors.push(`packages/shared-contracts/release-train/v1.json: unreadable (${err instanceof Error ? err.message : String(err)})`);
    }
  }

  if (schemaVersions === undefined) {
    try {
      schemaVersions = JSON.parse(readFileSync(pkgSchemaPath, "utf8"));
    } catch (err) {
      errors.push(`packages/shared-contracts/schema-versions/v1.json: unreadable (${err instanceof Error ? err.message : String(err)})`);
    }
  }

  if (opts.repoReleaseTrainPath) {
    if (!existsSync(opts.repoReleaseTrainPath)) {
      errors.push(`missing ${opts.repoReleaseTrainPath}`);
    } else if (!existsSync(pkgTrainPath)) {
      errors.push(`missing ${pkgTrainPath}`);
    } else if (readFileSync(opts.repoReleaseTrainPath, "utf8") !== readFileSync(pkgTrainPath, "utf8")) {
      errors.push("protocols/release-train/v1.json differs from packages/shared-contracts/release-train/v1.json");
    }
  }

  const sv = /** @type {any} */ (schemaVersions);
  /** @type {Record<string, number | string>} */
  const expectedSchemas = {
    devmap_store_current: sv?.devmap_store?.current_schema_version,
    min_reader_schema_version: sv?.devmap_store?.min_reader_schema_version,
    extraction_schema_version: String(sv?.devmap_formats?.extraction_schema_version ?? ""),
    dc_store_schema: sv?.dc_store?.schema_version,
    workbench_schema: sv?.dc_store?.workbench_schema,
    host_contract_version: sv?.devmap_formats?.host_contract_version,
    dc_verify_schema: sv?.dc_verify?.schema_version,
  };

  if (!train || typeof train !== "object" || Array.isArray(train)) {
    errors.push("release-train/v1.json must be a JSON object");
    return { ok: false, errors, expectedSchemas, resolvedSchemas };
  }

  const rt = /** @type {any} */ (train);

  if (rt.schema_version !== 1) {
    errors.push(`Unsupported release-train manifest schema_version: ${rt.schema_version}`);
  }
  if (!Array.isArray(rt.release_order) || rt.release_order.join(",") !== CANONICAL_RELEASE_ORDER.join(",")) {
    errors.push(
      `release-train/v1.json release_order must be ${JSON.stringify(CANONICAL_RELEASE_ORDER)}; got ${JSON.stringify(rt.release_order)}`,
    );
  }

  if (!rt.schemas || typeof rt.schemas !== "object" || Array.isArray(rt.schemas)) {
    errors.push("release-train/v1.json missing top-level schemas object");
  } else {
    for (const [key, val] of Object.entries(expectedSchemas)) {
      if (val === undefined || val === null || val === "") {
        errors.push(`schema-versions/v1.json is missing ${key}`);
      } else if (rt.schemas[key] !== val) {
        errors.push(
          `release-train/v1.json schemas.${key} (${JSON.stringify(rt.schemas[key])}) disagrees with schema-versions/v1.json (${JSON.stringify(val)})`,
        );
      }
    }
  }

  if (!rt.repositories || typeof rt.repositories !== "object" || Array.isArray(rt.repositories)) {
    errors.push("release-train/v1.json missing repositories object");
    return { ok: false, errors, expectedSchemas, resolvedSchemas };
  }

  for (const name of CANONICAL_RELEASE_ORDER) {
    if (!rt.repositories[name]) {
      errors.push(`release-train/v1.json missing repositories.${name}`);
    }
  }

  const topSchemas = rt.schemas && typeof rt.schemas === "object" && !Array.isArray(rt.schemas) ? rt.schemas : {};

  for (const [repoName, cfg] of Object.entries(rt.repositories)) {
    if (!cfg || typeof cfg !== "object" || Array.isArray(cfg)) {
      errors.push(`release-train/v1.json repositories.${repoName} must be an object`);
      continue;
    }
    const repoCfg = /** @type {any} */ (cfg);

    if (Object.hasOwn(repoCfg, "required_schemas")) {
      errors.push(
        `release-train/v1.json repositories.${repoName}.required_schemas is forbidden; use required_schema_keys (and optional schema_overrides for temporary lag)`,
      );
    }

    if (!Array.isArray(repoCfg.required_schema_keys) || repoCfg.required_schema_keys.length === 0) {
      errors.push(`release-train/v1.json repositories.${repoName}.required_schema_keys must be a non-empty array`);
      continue;
    }

    const seenKeys = new Set();
    /** @type {Record<string, number | string>} */
    const repoResolved = {};
    for (const key of repoCfg.required_schema_keys) {
      if (typeof key !== "string" || key.length === 0) {
        errors.push(`release-train/v1.json repositories.${repoName}.required_schema_keys contains invalid key ${JSON.stringify(key)}`);
        continue;
      }
      if (seenKeys.has(key)) {
        errors.push(`release-train/v1.json repositories.${repoName}.required_schema_keys duplicates key ${JSON.stringify(key)}`);
        continue;
      }
      seenKeys.add(key);
      if (!Object.hasOwn(topSchemas, key)) {
        errors.push(`release-train/v1.json repositories.${repoName}.required_schema_keys references unknown schema key ${JSON.stringify(key)}`);
        continue;
      }
      repoResolved[key] = topSchemas[key];
    }

    if (repoCfg.schema_overrides !== undefined) {
      if (!repoCfg.schema_overrides || typeof repoCfg.schema_overrides !== "object" || Array.isArray(repoCfg.schema_overrides)) {
        errors.push(`release-train/v1.json repositories.${repoName}.schema_overrides must be an object`);
      } else {
        for (const [overrideKey, spec] of Object.entries(repoCfg.schema_overrides)) {
          if (!Object.hasOwn(topSchemas, overrideKey)) {
            errors.push(`release-train/v1.json repositories.${repoName}.schema_overrides references unknown schema key ${JSON.stringify(overrideKey)}`);
            continue;
          }
          if (!seenKeys.has(overrideKey)) {
            errors.push(`release-train/v1.json repositories.${repoName}.schema_overrides.${overrideKey} must also be listed in required_schema_keys`);
            continue;
          }
          if (!spec || typeof spec !== "object" || Array.isArray(spec)) {
            errors.push(`release-train/v1.json repositories.${repoName}.schema_overrides.${overrideKey} must be an object with { value, reason }`);
            continue;
          }
          const overrideSpec = /** @type {any} */ (spec);
          if (typeof overrideSpec.reason !== "string" || overrideSpec.reason.trim().length === 0) {
            errors.push(`release-train/v1.json repositories.${repoName}.schema_overrides.${overrideKey} must provide a non-empty reason`);
          }
          const canonical = topSchemas[overrideKey];
          const canonicalType = typeof canonical;
          const validType =
            canonicalType === "number"
              ? typeof overrideSpec.value === "number" && Number.isInteger(overrideSpec.value)
              : canonicalType === "string"
                ? typeof overrideSpec.value === "string" && overrideSpec.value.trim().length > 0
                : typeof overrideSpec.value === canonicalType;
          if (!validType) {
            errors.push(
              `release-train/v1.json repositories.${repoName}.schema_overrides.${overrideKey}.value (${JSON.stringify(overrideSpec.value)}) must match canonical type ${canonicalType}`,
            );
          } else if (overrideSpec.value === canonical) {
            errors.push(
              `release-train/v1.json repositories.${repoName}.schema_overrides.${overrideKey}.value duplicates canonical value ${JSON.stringify(canonical)}; remove redundant override`,
            );
          } else {
            repoResolved[overrideKey] = overrideSpec.value;
          }
        }
      }
    }

    resolvedSchemas[repoName] = repoResolved;
  }

  return {
    ok: errors.length === 0,
    errors,
    expectedSchemas,
    resolvedSchemas,
  };
}
