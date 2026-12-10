#!/usr/bin/env node
/**
 * Generates and validates Tauri v2 static updater manifests (`latest.json` for
 * stable releases, `beta.json` for `-beta.N` prereleases) from signed release
 * artifacts.
 *
 * Usage:
 *   node scripts/generate-updater-manifest.mjs \
 *     --version 0.2.0-beta.2 \
 *     --tag v0.2.0-beta.2 \
 *     --repo bharathvbcr/GitPulse \
 *     --signatures-dir /path/to/sigs \
 *     --out-dir /path/to/out \
 *     [--notes-file /path/to/notes.md] \
 *     [--pub-date 2026-12-09T00:00:00Z] \
 *     [--validate]
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const BETA_VERSION_RE = /^\d+\.\d+\.\d+-beta\.[1-9]\d*$/;
const STABLE_VERSION_RE = /^\d+\.\d+\.\d+$/;

/**
 * @typedef {{ signature: string; url: string }} UpdaterPlatformEntry
 * @typedef {{
 *   version: string;
 *   notes: string;
 *   pub_date: string;
 *   platforms: Record<string, UpdaterPlatformEntry>;
 * }} UpdaterManifest
 */

/**
 * Returns the channel-specific updater manifest filename for a Waylode version.
 * Stable releases emit `latest.json`; `-beta.N` prereleases emit `beta.json`.
 * @param {string} version
 * @returns {"latest.json" | "beta.json"}
 */
export function manifestFilenameForVersion(version) {
  const trimmed = String(version ?? "").trim();
  if (BETA_VERSION_RE.test(trimmed)) return "beta.json";
  if (STABLE_VERSION_RE.test(trimmed)) return "latest.json";
  throw new Error(`Unsupported release version for updater manifest: "${version}"`);
}

/**
 * Maps each Tauri updater target key to the candidate release asset filename(s)
 * produced by Waylode's release workflow for `version`.
 * @param {string} version
 * @returns {Array<{ target: string; candidates: string[] }>}
 */
export function updaterPlatformSpecs(version) {
  return [
    {
      target: "darwin-aarch64",
      candidates: [`Waylode_${version}_universal.app.tar.gz`],
    },
    {
      target: "darwin-x86_64",
      candidates: [`Waylode_${version}_universal.app.tar.gz`],
    },
    {
      target: "linux-x86_64",
      candidates: [`Waylode_${version}_amd64.AppImage`],
    },
    {
      target: "linux-aarch64",
      candidates: [`Waylode_${version}_aarch64.AppImage`],
    },
    {
      target: "windows-x86_64",
      candidates: [
        `Waylode_${version}_x64-setup.exe`,
        `Waylode_${version}_x64_en-US.msi`,
      ],
    },
    {
      target: "windows-aarch64",
      candidates: [
        `Waylode_${version}_arm64-setup.exe`,
        `Waylode_${version}_arm64_en-US.msi`,
      ],
    },
  ];
}

/**
 * Builds a Tauri v2 static updater JSON manifest from a map of
 * `{ [assetFileName]: signatureText }`.
 * @param {{
 *   version: string;
 *   tag: string;
 *   repo: string;
 *   signatures: Record<string, string | undefined>;
 *   notes?: string;
 *   pubDate?: string;
 * }} options
 * @returns {{ filename: "latest.json" | "beta.json"; manifest: UpdaterManifest }}
 */
export function buildUpdaterManifest({
  version,
  tag,
  repo,
  signatures,
  notes = "",
  pubDate = new Date().toISOString(),
}) {
  const filename = manifestFilenameForVersion(version);
  if (!tag || !String(tag).startsWith("v")) {
    throw new Error(`Expected release tag starting with "v", got "${tag}"`);
  }
  if (!repo || !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo)) {
    throw new Error(`Invalid GitHub repository slug: "${repo}"`);
  }

  const baseDownloadUrl = `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}`;
  /** @type {Record<string, UpdaterPlatformEntry>} */
  const platforms = {};

  for (const spec of updaterPlatformSpecs(version)) {
    for (const asset of spec.candidates) {
      const sig = signatures[asset] ?? signatures[`${asset}.sig`];
      if (typeof sig === "string" && sig.trim().length > 0) {
        platforms[spec.target] = {
          signature: sig.trim(),
          url: `${baseDownloadUrl}/${encodeURIComponent(asset)}`,
        };
        break;
      }
    }
  }

  /** @type {UpdaterManifest} */
  const manifest = {
    version,
    notes: String(notes ?? ""),
    pub_date: pubDate,
    platforms,
  };

  return { filename, manifest };
}

/**
 * Validates that a generated updater manifest conforms to Tauri v2's static
 * JSON schema and Waylode's HTTPS-only security policy.
 * @param {unknown} manifest
 * @param {string} [expectedFilename]
 * @returns {{ ok: boolean; errors: string[] }}
 */
export function validateUpdaterManifest(manifest, expectedFilename) {
  /** @type {string[]} */
  const errors = [];
  if (!manifest || typeof manifest !== "object") {
    return { ok: false, errors: ["Manifest must be a JSON object"] };
  }
  const obj = /** @type {Record<string, unknown>} */ (manifest);
  if (
    typeof obj.version !== "string" ||
    (!STABLE_VERSION_RE.test(obj.version) && !BETA_VERSION_RE.test(obj.version))
  ) {
    errors.push(`Invalid manifest.version: ${String(obj.version)}`);
  } else if (expectedFilename) {
    const derived = manifestFilenameForVersion(obj.version);
    if (derived !== expectedFilename) {
      errors.push(`Channel filename mismatch: version ${obj.version} requires ${derived}, got ${expectedFilename}`);
    }
  }
  if (typeof obj.pub_date !== "string" || Number.isNaN(Date.parse(obj.pub_date))) {
    errors.push(`Invalid manifest.pub_date: ${String(obj.pub_date)}`);
  }
  if (!obj.platforms || typeof obj.platforms !== "object") {
    errors.push("Manifest must contain a platforms object");
  } else {
    const entries = Object.entries(/** @type {Record<string, unknown>} */ (obj.platforms));
    if (entries.length === 0) {
      errors.push("Manifest platforms must contain at least one signed target");
    }
    for (const [target, entry] of entries) {
      if (!entry || typeof entry !== "object") {
        errors.push(`Platform ${target} entry must be an object`);
        continue;
      }
      const platform = /** @type {Record<string, unknown>} */ (entry);
      if (typeof platform.signature !== "string" || platform.signature.trim().length === 0) {
        errors.push(`Platform ${target} has an empty signature`);
      }
      if (typeof platform.url !== "string" || !platform.url.startsWith("https://")) {
        errors.push(`Platform ${target} url must use HTTPS: ${String(platform.url)}`);
      }
    }
  }
  return { ok: errors.length === 0, errors };
}

/**
 * @param {string | undefined} dir
 * @returns {Record<string, string>}
 */
function readSignaturesFromDir(dir) {
  /** @type {Record<string, string>} */
  const map = {};
  if (!dir || !existsSync(dir)) return map;
  for (const spec of updaterPlatformSpecsFromDir(dir)) {
    map[spec.asset] = spec.signature;
  }
  return map;
}

/**
 * @param {string} dir
 * @returns {Array<{ asset: string; signature: string }>}
 */
function updaterPlatformSpecsFromDir(dir) {
  /** @type {Array<{ asset: string; signature: string }>} */
  const results = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.isFile() && entry.name.endsWith(".sig")) {
      const asset = entry.name.slice(0, -4);
      const signature = readFileSync(path.join(dir, entry.name), "utf8").trim();
      if (signature) {
        results.push({ asset, signature });
      }
    }
  }
  return results;
}

/**
 * @param {string[]} argv
 * @returns {Record<string, string | boolean | undefined>}
 */
function parseCliArgs(argv) {
  /** @type {Record<string, string | boolean | undefined>} */
  const args = {};
  for (let i = 0; i < argv.length; i++) {
    const token = argv[i];
    if (token === "--validate") {
      args.validate = true;
    } else if (token.startsWith("--")) {
      const key = token.slice(2);
      args[key] = argv[++i];
    }
  }
  return args;
}

function main() {
  const args = parseCliArgs(process.argv.slice(2));
  const version = typeof args.version === "string" ? args.version : "";
  const tag = typeof args.tag === "string" ? args.tag : (version ? `v${version}` : "");
  const repo = typeof args.repo === "string" ? args.repo : (process.env.GH_REPO ?? "bharathvbcr/GitPulse");
  const signaturesDir = typeof args["signatures-dir"] === "string" ? args["signatures-dir"] : undefined;
  const outDir = typeof args["out-dir"] === "string" ? args["out-dir"] : ".";
  const notesFile = typeof args["notes-file"] === "string" ? args["notes-file"] : undefined;
  const notes = notesFile && existsSync(notesFile)
    ? readFileSync(notesFile, "utf8")
    : (typeof args.notes === "string" ? args.notes : "");
  const pubDate = typeof args["pub-date"] === "string" ? args["pub-date"] : new Date().toISOString();

  const signatures = readSignaturesFromDir(signaturesDir);
  const { filename, manifest } = buildUpdaterManifest({
    version,
    tag,
    repo,
    signatures,
    notes,
    pubDate,
  });

  if (args.validate === true) {
    const verdict = validateUpdaterManifest(manifest, filename);
    if (!verdict.ok) {
      console.error(`Updater manifest validation failed:\n- ${verdict.errors.join("\n- ")}`);
      process.exit(1);
    }
  }

  mkdirSync(outDir, { recursive: true });
  const outPath = path.join(outDir, filename);
  writeFileSync(outPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  console.log(outPath);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === path.resolve(process.argv[1])) {
  main();
}
