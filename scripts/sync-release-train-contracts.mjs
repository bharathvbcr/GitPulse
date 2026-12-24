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
 * - `protocols/schema-versions/compat-golden-vectors.json` (required: the
 *   in-process companion verifier's parity tests read it)
 *
 * Every source is read and checked before any file is written, so a missing or
 * inconsistent upstream file leaves the checkout untouched.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { readManifest, verifyManifest, verifyReleaseTrainManifest } from "../packages/shared-contracts/index.mjs";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * @param {{
 *   root?: string,
 *   upstreamDir?: string,
 *   expectedVersion?: string,
 *   expectedManifestDigest?: string,
 *   expectedSchemaVersionsDigest?: string,
 *   expectedReleaseTrainDigest?: string,
 * }} options
 */
export function syncSharedContracts({
  root = DEFAULT_ROOT,
  upstreamDir,
  expectedVersion = "",
  expectedManifestDigest = "",
  expectedSchemaVersionsDigest = "",
  expectedReleaseTrainDigest = "",
}) {
  if (!upstreamDir) {
    throw new Error("missing required --from <upstreamDir>");
  }
  const srcPkgDir = path.join(upstreamDir, "packages", "shared-contracts");
  const check = verifyManifest(srcPkgDir);
  if (!check.ok) {
    throw new Error(`fail-closed: upstream @bharathvbcr/shared-contracts invalid: ${check.errors.join("; ")}`);
  }
  const rtCheck = verifyReleaseTrainManifest(srcPkgDir);
  if (!rtCheck.ok) {
    throw new Error(`fail-closed: upstream release-train/v1.json invalid: ${rtCheck.errors.join("; ")}`);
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
  const pkgJson = JSON.parse(fs.readFileSync(path.join(srcPkgDir, "package.json"), "utf8"));
  if (pkgJson.version !== manifest.version) {
    throw new Error(
      `fail-closed: upstream package.json version ${pkgJson.version} differs from manifest.json version ${manifest.version}`,
    );
  }
  const v1Digest = manifest.files?.["schema-versions/v1.json"] ?? "";
  if (expectedSchemaVersionsDigest && v1Digest !== expectedSchemaVersionsDigest) {
    throw new Error(
      `fail-closed: expected schema_versions_digest=${expectedSchemaVersionsDigest}, upstream has ${v1Digest}`,
    );
  }
  const rtDigest = manifest.files?.["release-train/v1.json"] ?? "";
  if (!rtDigest) {
    throw new Error("fail-closed: upstream manifest.json missing release-train/v1.json digest");
  }
  if (expectedReleaseTrainDigest && rtDigest !== expectedReleaseTrainDigest) {
    throw new Error(
      `fail-closed: expected release_train_digest=${expectedReleaseTrainDigest}, upstream has ${rtDigest}`,
    );
  }

  const copies = [
    ["packages/shared-contracts/manifest.json", "packages/shared-contracts/manifest.json"],
    ["packages/shared-contracts/package.json", "packages/shared-contracts/package.json"],
    ["packages/shared-contracts/schema-versions/v1.json", "packages/shared-contracts/schema-versions/v1.json"],
    ["packages/shared-contracts/release-train/v1.json", "packages/shared-contracts/release-train/v1.json"],
    ["packages/shared-contracts/devmap-tools.json", "packages/shared-contracts/devmap-tools.json"],
    ["packages/shared-contracts/serve.ops.schema.json", "packages/shared-contracts/serve.ops.schema.json"],
    ["packages/shared-contracts/schema-versions/v1.json", "protocols/schema-versions/v1.json"],
    ["packages/shared-contracts/release-train/v1.json", "protocols/release-train/v1.json"],
  ];

  const goldenRel = "protocols/schema-versions/compat-golden-vectors.json";
  if (!fs.existsSync(path.join(upstreamDir, goldenRel))) {
    throw new Error(`fail-closed: upstream is missing ${goldenRel}`);
  }
  copies.push([goldenRel, goldenRel]);

  /** @type {Array<[string, Buffer]>} */
  const staged = copies.map(([srcRel, dstRel]) => [dstRel, fs.readFileSync(path.join(upstreamDir, srcRel))]);

  const updated = [];
  for (const [dstRel, bytes] of staged) {
    const dst = path.join(root, dstRel);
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
    release_train_digest: rtDigest,
    updated,
  };
}

/** @param {string[]} argv */
function main(argv) {
  let root = DEFAULT_ROOT;
  let upstreamDir = "";
  let expectedVersion = "";
  let expectedManifestDigest = "";
  let expectedSchemaVersionsDigest = "";
  let expectedReleaseTrainDigest = "";
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--root") root = path.resolve(argv[++i] ?? "");
    else if (arg === "--from") upstreamDir = path.resolve(argv[++i] ?? "");
    else if (arg === "--expected-version") expectedVersion = argv[++i] ?? "";
    else if (arg === "--expected-manifest-digest") expectedManifestDigest = argv[++i] ?? "";
    else if (arg === "--expected-schema-versions-digest") expectedSchemaVersionsDigest = argv[++i] ?? "";
    else if (arg === "--expected-release-train-digest") expectedReleaseTrainDigest = argv[++i] ?? "";
    else throw new Error(`unknown argument: ${arg}`);
  }
  const result = syncSharedContracts({
    root,
    upstreamDir,
    expectedVersion,
    expectedManifestDigest,
    expectedSchemaVersionsDigest,
    expectedReleaseTrainDigest,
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
