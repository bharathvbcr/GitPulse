#!/usr/bin/env node
/**
 * Cross-repo pricing catalog contract verifier.
 *
 * 1. Validates the embedded `src-tauri/src/insights/pricing-catalog.v1.json`
 *    (schema_version === 1, non-empty catalog_version, integer nano-USD rates,
 *    and SHA-256 checksum matching Manvi's `budget.ComputeModelsChecksum`).
 * 2. Validates `src-tauri/src/insights/pricing-golden-vectors.v1.json`
 *    (schema_version === 1, catalog_version matches catalog, non-empty vectors).
 * 3. When `--manvi-dir <path>` or `MANVI_DIR` is provided (or a sibling
 *    `../Manvi/contracts/pricing-catalog.v1.json` exists), verifies byte-for-byte
 *    equality against Manvi's exported catalog and golden vectors.
 *
 * Exit codes:
 *   0 - catalog and golden vectors are valid (and in parity with Manvi if checked)
 *   1 - validation failure or cross-repo drift detected
 */

import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CATALOG_PATH = path.join(REPO_ROOT, "src-tauri", "src", "insights", "pricing-catalog.v1.json");
const VECTORS_PATH = path.join(REPO_ROOT, "src-tauri", "src", "insights", "pricing-golden-vectors.v1.json");

function parseArgs(argv) {
  let manviDir = process.env.MANVI_DIR || null;
  let requireManvi = false;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--manvi-dir" && argv[i + 1]) {
      manviDir = argv[i + 1];
      requireManvi = true;
      i += 1;
    } else if (argv[i] === "--require-manvi") {
      requireManvi = true;
    }
  }
  return { manviDir, requireManvi };
}

function canonicalModel(m) {
  const out = {
    model_id: m.model_id,
    provider: m.provider,
    input: m.input,
    output: m.output,
    cache_write: m.cache_write,
    cache_read: m.cache_read,
    long_prompt_above: m.long_prompt_above,
  };
  if (m.long_rates !== undefined && m.long_rates !== null) {
    out.long_rates = {
      input: m.long_rates.input,
      output: m.long_rates.output,
      cache_write: m.long_rates.cache_write,
      cache_read: m.long_rates.cache_read,
    };
  }
  out.reasoning_in_output = m.reasoning_in_output;
  out.search_request = m.search_request;
  out.input_includes_cached = m.input_includes_cached;
  if (Array.isArray(m.aliases) && m.aliases.length > 0) {
    out.aliases = m.aliases;
  }
  return out;
}

function computeModelsChecksum(models) {
  const canonical = JSON.stringify(models.map(canonicalModel));
  return createHash("sha256").update(canonical, "utf8").digest("hex");
}

function assert(cond, msg) {
  if (!cond) {
    console.error(`pricing-catalog check FAILED: ${msg}`);
    process.exit(1);
  }
}

function main() {
  const { manviDir, requireManvi } = parseArgs(process.argv.slice(2));

  assert(existsSync(CATALOG_PATH), `missing embedded catalog at ${CATALOG_PATH}`);
  assert(existsSync(VECTORS_PATH), `missing embedded golden vectors at ${VECTORS_PATH}`);

  const catalogRaw = readFileSync(CATALOG_PATH, "utf8");
  const vectorsRaw = readFileSync(VECTORS_PATH, "utf8");

  const catalog = JSON.parse(catalogRaw);
  const vectors = JSON.parse(vectorsRaw);

  assert(catalog.schema_version === 1, `expected catalog schema_version 1, got ${catalog.schema_version}`);
  assert(
    typeof catalog.catalog_version === "string" && catalog.catalog_version.trim().length > 0,
    "catalog_version must be a non-empty string",
  );
  assert(Array.isArray(catalog.models) && catalog.models.length > 0, "catalog.models must be a non-empty array");

  const seenIds = new Set();
  for (const m of catalog.models) {
    assert(typeof m.model_id === "string" && m.model_id.length > 0, "model_id must be a non-empty string");
    assert(!seenIds.has(m.model_id), `duplicate model_id: ${m.model_id}`);
    seenIds.add(m.model_id);
    for (const field of ["input", "output", "cache_write", "cache_read", "long_prompt_above", "search_request"]) {
      assert(
        Number.isInteger(m[field]) && m[field] >= 0,
        `${m.model_id}.${field} must be a non-negative integer, got ${m[field]}`,
      );
    }
    if (m.long_prompt_above > 0) {
      assert(m.long_rates && typeof m.long_rates === "object", `${m.model_id} missing long_rates`);
      for (const field of ["input", "output", "cache_write", "cache_read"]) {
        assert(
          Number.isInteger(m.long_rates[field]) && m.long_rates[field] >= 0,
          `${m.model_id}.long_rates.${field} must be a non-negative integer`,
        );
      }
    }
  }

  const computedChecksum = computeModelsChecksum(catalog.models);
  assert(
    computedChecksum === catalog.checksum_sha256,
    `catalog checksum mismatch: embedded=${catalog.checksum_sha256}, computed=${computedChecksum}`,
  );

  assert(vectors.schema_version === 1, `expected vectors schema_version 1, got ${vectors.schema_version}`);
  assert(
    vectors.catalog_version === catalog.catalog_version,
    `golden vectors catalog_version (${vectors.catalog_version}) != catalog (${catalog.catalog_version})`,
  );
  assert(Array.isArray(vectors.vectors) && vectors.vectors.length > 0, "golden vectors must be non-empty");

  const candidateManviDir = manviDir || path.resolve(REPO_ROOT, "..", "Manvi");
  const manviCatalogPath = path.join(candidateManviDir, "contracts", "pricing-catalog.v1.json");
  const manviVectorsPath = path.join(candidateManviDir, "contracts", "pricing-golden-vectors.v1.json");

  if (existsSync(manviCatalogPath)) {
    const manviCatalogRaw = readFileSync(manviCatalogPath, "utf8");
    assert(
      catalogRaw === manviCatalogRaw,
      `embedded pricing-catalog.v1.json drifted from Manvi (${manviCatalogPath})`,
    );
    assert(existsSync(manviVectorsPath), `missing Manvi golden vectors at ${manviVectorsPath}`);
    const manviVectorsRaw = readFileSync(manviVectorsPath, "utf8");
    assert(
      vectorsRaw === manviVectorsRaw,
      `embedded pricing-golden-vectors.v1.json drifted from Manvi (${manviVectorsPath})`,
    );
    console.log(
      `pricing-catalog: ${catalog.catalog_version} (${catalog.models.length} models, ${vectors.vectors.length} vectors, sha256=${computedChecksum.slice(0, 12)}…, Manvi parity ok)`,
    );
  } else {
    if (requireManvi) {
      assert(false, `Manvi catalog not found at ${manviCatalogPath}`);
    }
    console.log(
      `pricing-catalog: ${catalog.catalog_version} (${catalog.models.length} models, ${vectors.vectors.length} vectors, sha256=${computedChecksum.slice(0, 12)}…, ok)`,
    );
  }
}

main();
