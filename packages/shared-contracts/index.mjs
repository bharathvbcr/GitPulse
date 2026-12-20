import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const PACKAGE_DIR = path.dirname(fileURLToPath(import.meta.url));
export const MANIFEST_PATH = path.join(PACKAGE_DIR, "manifest.json");
export const SERVE_OPS_SCHEMA_PATH = path.join(PACKAGE_DIR, "serve.ops.schema.json");
export const SCHEMA_VERSIONS_PATH = path.join(PACKAGE_DIR, "schema-versions", "v1.json");
export const DEVMAP_TOOLS_PATH = path.join(PACKAGE_DIR, "devmap-tools.json");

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
