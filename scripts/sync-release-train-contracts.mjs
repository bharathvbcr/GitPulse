#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Syncs the vendored `@bharathvbcr/shared-contracts` bundle in GitPulse
 * (Waylode) from an upstream DevCouncil directory (or downloaded staging
 * directory), verifying canonical version and SHA-256 digests fail-closed.
 *
 * Updates:
 * - `packages/shared-contracts/manifest.json`
 * - `packages/shared-contracts/package.json`
 * - `packages/shared-contracts/schema-versions/v1.json`
 * - `packages/shared-contracts/devmap-tools.json`
 * - `packages/shared-contracts/serve.ops.schema.json`
 * - `protocols/schema-versions/v1.json`
 * - `protocols/schema-versions/compat-golden-vectors.json` (when present upstream)
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { readManifest, verifyManifest } from "../packages/shared-contracts/index.mjs";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export function syncSharedContracts({
  root = DEFAULT_ROOT,
  upstreamDir,
  expectedVersion = "",
  expectedManifestDigest = "",
  expectedSchemaVersionsDigest = "",
}) {
  if (!upstreamDir) {
    throw new Error("missing required --from <upstreamDir>");
  }
  const srcPkgDir = path.join(upstreamDir, "packages", "shared-contracts");
  const check = verifyManifest(srcPkgDir);
  if (!check.ok) {
    throw new Error(`fail-closed: upstream @bharathvbcr/shared-contracts invalid: ${check.errors.join("; ")}`);
  }
  const manifest = readManifest(srcPkgDir);
  if (expectedVersion && manifest.version !== expectedVersion) {
    throw new Error(
      `fail-closed: expected contracts_version=${expectedVersion}, upstream has ${manifest.version}`,
    );
  }
  if (expectedManifestDigest && manifest.digest !== expectedManifestDigest) {
    throw new Error(
      `fail-closed: expected contracts_manifest_digest=${expectedManifestDigest}, upstream has ${manifest.digest}`,
    );
  }
  const v1Digest = manifest.files?.["schema-versions/v1.json"] ?? "";
  if (expectedSchemaVersionsDigest && v1Digest !== expectedSchemaVersionsDigest) {
    throw new Error(
      `fail-closed: expected schema_versions_digest=${expectedSchemaVersionsDigest}, upstream has ${v1Digest}`,
    );
  }

  const copies = [
    ["packages/shared-contracts/manifest.json", "packages/shared-contracts/manifest.json"],
    ["packages/shared-contracts/package.json", "packages/shared-contracts/package.json"],
    ["packages/shared-contracts/schema-versions/v1.json", "packages/shared-contracts/schema-versions/v1.json"],
    ["packages/shared-contracts/devmap-tools.json", "packages/shared-contracts/devmap-tools.json"],
    ["packages/shared-contracts/serve.ops.schema.json", "packages/shared-contracts/serve.ops.schema.json"],
    ["packages/shared-contracts/schema-versions/v1.json", "protocols/schema-versions/v1.json"],
  ];

  const goldenSrc = path.join(upstreamDir, "protocols", "schema-versions", "compat-golden-vectors.json");
  if (fs.existsSync(goldenSrc)) {
    copies.push([
      "protocols/schema-versions/compat-golden-vectors.json",
      "protocols/schema-versions/compat-golden-vectors.json",
    ]);
  }

  const updated = [];
  for (const [srcRel, dstRel] of copies) {
    const src = path.join(upstreamDir, srcRel);
    const dst = path.join(root, dstRel);
    const bytes = fs.readFileSync(src);
    const prev = fs.existsSync(dst) ? fs.readFileSync(dst) : null;
    if (prev && prev.equals(bytes)) {
      continue;
    }
    fs.mkdirSync(path.dirname(dst), { recursive: true });
    fs.writeFileSync(dst, bytes);
    updated.push(dstRel);
  }

  return {
    ok: true,
    version: manifest.version,
    digest: manifest.digest,
    schema_versions_digest: v1Digest,
    updated,
  };
}

function main(argv) {
  let root = DEFAULT_ROOT;
  let upstreamDir = "";
  let expectedVersion = "";
  let expectedManifestDigest = "";
  let expectedSchemaVersionsDigest = "";
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--root") root = path.resolve(argv[++i] ?? "");
    else if (arg === "--from") upstreamDir = path.resolve(argv[++i] ?? "");
    else if (arg === "--expected-version") expectedVersion = argv[++i] ?? "";
    else if (arg === "--expected-manifest-digest") expectedManifestDigest = argv[++i] ?? "";
    else if (arg === "--expected-schema-versions-digest") expectedSchemaVersionsDigest = argv[++i] ?? "";
    else throw new Error(`unknown argument: ${arg}`);
  }
  const result = syncSharedContracts({
    root,
    upstreamDir,
    expectedVersion,
    expectedManifestDigest,
    expectedSchemaVersionsDigest,
  });
  console.log(JSON.stringify(result, null, 2));
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main(process.argv.slice(2));
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
