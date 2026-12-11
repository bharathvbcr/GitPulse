#!/usr/bin/env node
/**
 * Release-gate verification and CI drift check for prebuilt tool pins.
 *
 * Modes:
 *   --check (default): Offline CI check. Verifies that
 *     `src-tauri/src/tool_install/release_pins.json` matches the vendored
 *     `devmap-store` and `dc-store` schema versions in `src-tauri/vendored/`
 *     and that every shipped pin has a valid SHA-256, unique `(tool, target)`,
 *     supported format, and compatible schema metadata.
 *   --verify [--write]: Fetches candidate GitHub release assets for `devmap`
 *     (`bharathvbcr/DevCouncil`) and `manvi` (`bharathvbcr/Manvi`), downloads
 *     them, computes SHA-256 digests, checks against vendored schemas and
 *     `VENDOR.json`, and writes verified entries into `release_pins.json` when
 *     `--write` is specified.
 *
 * Exit: 0 pass · 1 contract / schema mismatch · 2 usage or read error.
 */
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_MANIFEST_PATH = path.join(
  REPO,
  "src-tauri",
  "src",
  "tool_install",
  "release_pins.json",
);

const DEVMAP_REPO = "bharathvbcr/DevCouncil";
const MANVI_REPO = "bharathvbcr/Manvi";
const VALID_TOOLS = new Set(["devmap", "manvi"]);
const VALID_FORMATS = new Set(["tar_gz", "tar_xz", "raw"]);
const SHA256_RE = /^[0-9a-f]{64}$/i;
const VERSION_TAG_RE = /^v\d+\.\d+\.\d+/;

function usage() {
  return formatUsage({
    name: "verify-release-pins",
    summary:
      "Validate release_pins.json against vendored store schemas, or verify/write candidate GitHub release assets.",
    flags: [
      {
        flag: "--check",
        description: "Offline CI check against vendored schemas (default)",
      },
      {
        flag: "--verify",
        description: "Download candidate GitHub release assets and verify SHA-256 + schema",
      },
      {
        flag: "--write",
        description: "Write verified compatible pins into release_pins.json (implies --verify)",
      },
      {
        flag: "--devmap-tag <tag>",
        description: "Candidate DevCouncil release tag (default: latest published)",
      },
      {
        flag: "--manvi-tag <tag>",
        description: "Candidate Manvi release tag (default: latest published)",
      },
      {
        flag: "--devmap-schema <n>",
        description: "Declared devmap-store schema written by the candidate devmap release",
      },
      {
        flag: "--manvi-dc-store-schema <n>",
        description: "Declared dc-store schema linked by the candidate manvi release",
      },
      { flag: "--json", description: "Machine-readable JSON output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 pass · 1 mismatch / incompatible · 2 usage or read error",
  });
}

/**
 * Read vendored schema constants and VENDOR.json commits.
 * @param {string} [repoRoot]
 */
export function readVendoredSchemas(repoRoot = REPO) {
  const devmapSchemaRs = path.join(
    repoRoot,
    "src-tauri",
    "vendored",
    "devmap-store",
    "src",
    "schema.rs",
  );
  const dcStoreLibRs = path.join(
    repoRoot,
    "src-tauri",
    "vendored",
    "dc-store",
    "src",
    "lib.rs",
  );
  const vendorJsonPath = path.join(
    repoRoot,
    "src-tauri",
    "vendored",
    "VENDOR.json",
  );

  for (const file of [devmapSchemaRs, dcStoreLibRs, vendorJsonPath]) {
    if (!existsSync(file)) {
      throw new Error(`missing vendored file: ${file}`);
    }
  }

  const devmapText = readFileSync(devmapSchemaRs, "utf8");
  const minReaderMatch = /pub const MIN_READER_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)/.exec(devmapText);
  const currentMatch = /pub const CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)/.exec(devmapText);
  if (!minReaderMatch || !currentMatch) {
    throw new Error(`could not read schema constants from ${devmapSchemaRs}`);
  }

  const dcStoreText = readFileSync(dcStoreLibRs, "utf8");
  const dcStoreMatch = /pub const SCHEMA_VERSION:\s*u32\s*=\s*(\d+)/.exec(dcStoreText);
  if (!dcStoreMatch) {
    throw new Error(`could not read SCHEMA_VERSION from ${dcStoreLibRs}`);
  }

  const vendor = JSON.parse(readFileSync(vendorJsonPath, "utf8"));
  const crates = Array.isArray(vendor.crates) ? vendor.crates : [];
  const devmapCrate = crates.find((c) => c.name === "devmap-store");
  const dcStoreCrate = crates.find((c) => c.name === "dc-store");
  if (!devmapCrate?.origin?.commit || !dcStoreCrate?.origin?.commit) {
    throw new Error(`VENDOR.json is missing devmap-store or dc-store origin commit`);
  }

  return {
    devmapMinReaderSchema: Number(minReaderMatch[1]),
    devmapCurrentSchema: Number(currentMatch[1]),
    dcStoreSchema: Number(dcStoreMatch[1]),
    devmapVendorCommit: String(devmapCrate.origin.commit),
    dcStoreVendorCommit: String(dcStoreCrate.origin.commit),
  };
}

/**
 * Validate a release_pins.json object against vendored schema requirements.
 * @param {any} manifest
 * @param {{ devmapMinReaderSchema: number; dcStoreSchema: number }} vendored
 * @returns {string[]}
 */
export function validateManifest(manifest, vendored) {
  const problems = [];
  if (!manifest || typeof manifest !== "object") {
    return ["manifest must be a JSON object"];
  }
  if (manifest.schema_version !== 1) {
    problems.push(`unsupported manifest schema_version: ${String(manifest.schema_version)}`);
  }

  const req = manifest.required_schemas;
  if (!req || typeof req !== "object") {
    problems.push("manifest is missing required_schemas");
  } else {
    if (req.devmap_min_reader_schema !== vendored.devmapMinReaderSchema) {
      problems.push(
        `required_schemas.devmap_min_reader_schema is ${String(req.devmap_min_reader_schema)}, expected vendored ${vendored.devmapMinReaderSchema}`,
      );
    }
    if (req.dc_store_schema !== vendored.dcStoreSchema) {
      problems.push(
        `required_schemas.dc_store_schema is ${String(req.dc_store_schema)}, expected vendored ${vendored.dcStoreSchema}`,
      );
    }
  }

  if (!Array.isArray(manifest.pins)) {
    problems.push("manifest.pins must be an array");
    return problems;
  }

  const seen = new Set();
  for (let i = 0; i < manifest.pins.length; i += 1) {
    const pin = manifest.pins[i];
    const label = `pins[${i}]`;
    if (!pin || typeof pin !== "object") {
      problems.push(`${label} must be an object`);
      continue;
    }
    if (!VALID_TOOLS.has(pin.tool)) {
      problems.push(`${label} has unknown tool ${JSON.stringify(pin.tool)}`);
      continue;
    }
    if (typeof pin.target !== "string" || pin.target.trim().length === 0) {
      problems.push(`${label} (${pin.tool}) has an empty target`);
    } else {
      const key = `${pin.tool}:${pin.target}`;
      if (seen.has(key)) {
        problems.push(`${label} duplicates (tool, target) = (${pin.tool}, ${pin.target})`);
      }
      seen.add(key);
      if (pin.tool === "manvi" && pin.target.includes("windows")) {
        problems.push(`${label} pins manvi for Windows target ${pin.target}, which is unsupported`);
      }
    }
    if (typeof pin.version !== "string" || !VERSION_TAG_RE.test(pin.version)) {
      problems.push(`${label} (${pin.tool}) version ${JSON.stringify(pin.version)} is not vMAJOR.MINOR.PATCH`);
    }
    if (typeof pin.asset_name !== "string" || pin.asset_name.trim().length === 0) {
      problems.push(`${label} (${pin.tool}) has an empty asset_name`);
    }
    if (!VALID_FORMATS.has(pin.format)) {
      problems.push(`${label} (${pin.tool}) has unsupported format ${JSON.stringify(pin.format)}`);
    }
    if (typeof pin.sha256 !== "string" || !SHA256_RE.test(pin.sha256)) {
      problems.push(`${label} (${pin.tool}) sha256 is not a 64-character hex digest`);
    }

    const schema = pin.schema;
    if (pin.tool === "devmap") {
      const val = schema?.devmap_store_schema;
      if (typeof val !== "number" || !Number.isInteger(val)) {
        problems.push(`${label} (devmap ${pin.version}) is missing integer schema.devmap_store_schema`);
      } else if (val < vendored.devmapMinReaderSchema) {
        problems.push(
          `${label} (devmap ${pin.version}) writes store schema ${val}, below vendored reader minimum ${vendored.devmapMinReaderSchema}`,
        );
      }
    } else if (pin.tool === "manvi") {
      const val = schema?.dc_store_schema;
      if (typeof val !== "number" || !Number.isInteger(val)) {
        problems.push(`${label} (manvi ${pin.version}) is missing integer schema.dc_store_schema`);
      } else if (val < vendored.dcStoreSchema) {
        problems.push(
          `${label} (manvi ${pin.version}) links dc-store schema ${val}, behind vendored dc-store schema ${vendored.dcStoreSchema}`,
        );
      }
    }
  }

  return problems;
}

/**
 * Map a DevCouncil release asset name to its Rust target triple and AssetFormat.
 * @param {string} assetName
 * @returns {{ target: string; format: "tar_xz" | "tar_gz" } | null}
 */
export function inferDevmapAsset(assetName) {
  const tarXz = /^devmap-cli-([a-z0-9_-]+)\.tar\.xz$/.exec(assetName);
  if (tarXz) return { target: tarXz[1], format: "tar_xz" };
  const tarGz = /^devmap-cli-([a-z0-9_-]+)\.tar\.gz$/.exec(assetName);
  if (tarGz) return { target: tarGz[1], format: "tar_gz" };
  return null;
}

/**
 * Map a Manvi release asset name to its Rust target triple and AssetFormat.
 * @param {string} assetName
 * @returns {{ target: string; format: "raw" } | null}
 */
export function inferManviAsset(assetName) {
  const match = /^manvi-v\d+\.\d+\.\d+-(darwin|linux)-(arm64|amd64)$/.exec(assetName);
  if (!match) return null;
  const [, platform, arch] = match;
  if (platform === "darwin" && arch === "arm64") {
    return { target: "aarch64-apple-darwin", format: "raw" };
  }
  if (platform === "darwin" && arch === "amd64") {
    return { target: "x86_64-apple-darwin", format: "raw" };
  }
  if (platform === "linux" && arch === "amd64") {
    return { target: "x86_64-unknown-linux-gnu", format: "raw" };
  }
  if (platform === "linux" && arch === "arm64") {
    return { target: "aarch64-unknown-linux-gnu", format: "raw" };
  }
  return null;
}

/**
 * Parse a GNU sha256sum / shasum text file into a Map<filename, lowercaseHex>.
 * @param {string} text
 * @returns {Map<string, string>}
 */
export function parseSha256Sums(text) {
  const map = new Map();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const parts = line.split(/\s+/);
    if (parts.length >= 2 && SHA256_RE.test(parts[0])) {
      const name = parts[1].replace(/^\*/, "");
      map.set(name, parts[0].toLowerCase());
    }
  }
  return map;
}

async function fetchJson(url) {
  const res = await fetch(url, {
    headers: {
      Accept: "application/vnd.github+json",
      "User-Agent": "waylode-verify-release-pins",
    },
  });
  if (!res.ok) {
    throw new Error(`HTTP ${res.status} fetching ${url}`);
  }
  return res.json();
}

async function downloadAndHash(url, destPath) {
  const res = await fetch(url, {
    headers: { "User-Agent": "waylode-verify-release-pins" },
  });
  if (!res.ok) {
    throw new Error(`HTTP ${res.status} downloading ${url}`);
  }
  const buf = Buffer.from(await res.arrayBuffer());
  writeFileSync(destPath, buf);
  return createHash("sha256").update(buf).digest("hex");
}

function hostRustTarget() {
  if (process.platform === "darwin" && process.arch === "arm64") return "aarch64-apple-darwin";
  if (process.platform === "darwin" && process.arch === "x64") return "x86_64-apple-darwin";
  if (process.platform === "linux" && process.arch === "x64") return "x86_64-unknown-linux-gnu";
  if (process.platform === "linux" && process.arch === "arm64") return "aarch64-unknown-linux-gnu";
  return null;
}

function probeDevmapArchiveSchema(archivePath, format, workDir) {
  const extractDir = path.join(workDir, "devmap-probe");
  execFileSync("mkdir", ["-p", extractDir]);
  const flag = format === "tar_xz" ? "-xJf" : "-xzf";
  execFileSync("tar", [flag, archivePath, "-C", extractDir]);
  const found = execFileSync("find", [extractDir, "-type", "f", "-name", "devmap"], {
    encoding: "utf8",
  })
    .trim()
    .split("\n")[0];
  if (!found) return null;
  try {
    const out = execFileSync(found, ["doctor", "--json"], { encoding: "utf8", timeout: 15_000 });
    const parsed = JSON.parse(out.trim().split("\n").pop() || "{}");
    if (typeof parsed.expected_schema_version === "number") {
      return parsed.expected_schema_version;
    }
  } catch {
    // Fall back to --version output.
  }
  try {
    const out = execFileSync(found, ["--version"], { encoding: "utf8", timeout: 15_000 });
    const m = /store schema (\d+)/i.exec(out);
    if (m) return Number(m[1]);
  } catch {
    return null;
  }
  return null;
}

async function verifyCandidates(options, vendored) {
  const workDir = mkdtempSync(path.join(os.tmpdir(), "waylode-release-pins-"));
  const pins = [];
  const rejected = [];
  const hostTarget = hostRustTarget();

  try {
    // 1. DevCouncil / devmap
    const devmapUrl = options.devmapTag
      ? `https://api.github.com/repos/${DEVMAP_REPO}/releases/tags/${encodeURIComponent(options.devmapTag)}`
      : `https://api.github.com/repos/${DEVMAP_REPO}/releases/latest`;
    const devmapRelease = await fetchJson(devmapUrl);
    const devmapTag = String(devmapRelease.tag_name ?? "");
    const devmapAssets = Array.isArray(devmapRelease.assets) ? devmapRelease.assets : [];

    let devmapSums = new Map();
    const sumAsset = devmapAssets.find((a) => a.name === "sha256.sum");
    if (sumAsset?.browser_download_url) {
      const res = await fetch(sumAsset.browser_download_url);
      if (res.ok) devmapSums = parseSha256Sums(await res.text());
    }

    let devmapSchema = options.devmapSchema;
    const candidateDevmapPins = [];
    for (const asset of devmapAssets) {
      const info = inferDevmapAsset(asset.name);
      if (!info) continue;
      const dest = path.join(workDir, asset.name);
      const digest = await downloadAndHash(asset.browser_download_url, dest);
      const published = devmapSums.get(asset.name);
      if (published && published !== digest) {
        throw new Error(`checksum mismatch for ${asset.name}: published ${published}, computed ${digest}`);
      }
      if (devmapSchema == null && info.target === hostTarget) {
        devmapSchema = probeDevmapArchiveSchema(dest, info.format, workDir);
      }
      candidateDevmapPins.push({
        tool: "devmap",
        version: devmapTag,
        target: info.target,
        asset_name: asset.name,
        format: info.format,
        sha256: digest,
        schema: { devmap_store_schema: devmapSchema },
      });
    }

    if (devmapSchema == null) {
      rejected.push(
        `devmap ${devmapTag}: could not determine store schema (pass --devmap-schema <n> or run on a supported host)`,
      );
    } else if (devmapSchema < vendored.devmapMinReaderSchema) {
      rejected.push(
        `devmap ${devmapTag}: writes store schema ${devmapSchema}, below vendored reader minimum ${vendored.devmapMinReaderSchema}`,
      );
    } else {
      for (const pin of candidateDevmapPins) {
        pin.schema.devmap_store_schema = devmapSchema;
        pins.push(pin);
      }
    }

    // 2. Manvi
    const manviUrl = options.manviTag
      ? `https://api.github.com/repos/${MANVI_REPO}/releases/tags/${encodeURIComponent(options.manviTag)}`
      : `https://api.github.com/repos/${MANVI_REPO}/releases/latest`;
    const manviRelease = await fetchJson(manviUrl);
    const manviTag = String(manviRelease.tag_name ?? "");
    const manviAssets = Array.isArray(manviRelease.assets) ? manviRelease.assets : [];

    let manviSums = new Map();
    const manviSumAsset = manviAssets.find((a) => a.name === "SHA256SUMS");
    if (manviSumAsset?.browser_download_url) {
      const res = await fetch(manviSumAsset.browser_download_url);
      if (res.ok) manviSums = parseSha256Sums(await res.text());
    }

    const manviSchema = options.manviDcStoreSchema;
    const candidateManviPins = [];
    for (const asset of manviAssets) {
      const info = inferManviAsset(asset.name);
      if (!info) continue;
      const dest = path.join(workDir, asset.name);
      const digest = await downloadAndHash(asset.browser_download_url, dest);
      const published = manviSums.get(asset.name);
      if (published && published !== digest) {
        throw new Error(`checksum mismatch for ${asset.name}: published ${published}, computed ${digest}`);
      }
      candidateManviPins.push({
        tool: "manvi",
        version: manviTag,
        target: info.target,
        asset_name: asset.name,
        format: info.format,
        sha256: digest,
        schema: { dc_store_schema: manviSchema },
      });
    }

    if (manviSchema == null) {
      rejected.push(
        `manvi ${manviTag}: dc-store schema not provided (pass --manvi-dc-store-schema <n> after verifying against vendored dc-store ${vendored.dcStoreSchema})`,
      );
    } else if (manviSchema < vendored.dcStoreSchema) {
      rejected.push(
        `manvi ${manviTag}: links dc-store schema ${manviSchema}, behind vendored dc-store schema ${vendored.dcStoreSchema}`,
      );
    } else {
      pins.push(...candidateManviPins);
    }
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }

  const nextManifest = {
    schema_version: 1,
    required_schemas: {
      devmap_min_reader_schema: vendored.devmapMinReaderSchema,
      dc_store_schema: vendored.dcStoreSchema,
    },
    pins,
  };
  const problems = validateManifest(nextManifest, vendored);
  if (problems.length > 0) {
    throw new Error(`generated manifest failed validation: ${problems.join("; ")}`);
  }
  if (options.write) {
    writeFileSync(options.manifestPath, `${JSON.stringify(nextManifest, null, 2)}\n`, "utf8");
  }
  return { manifest: nextManifest, rejected };
}

function parseArgs(argv) {
  const opts = {
    mode: "check",
    write: false,
    json: false,
    devmapTag: null,
    manviTag: null,
    devmapSchema: null,
    manviDcStoreSchema: null,
    manifestPath: DEFAULT_MANIFEST_PATH,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      opts.mode = "check";
    } else if (arg === "--verify") {
      opts.mode = "verify";
    } else if (arg === "--write") {
      opts.mode = "verify";
      opts.write = true;
    } else if (arg === "--json") {
      opts.json = true;
    } else if (arg === "--devmap-tag") {
      opts.devmapTag = argv[++i] ?? null;
    } else if (arg === "--manvi-tag") {
      opts.manviTag = argv[++i] ?? null;
    } else if (arg === "--devmap-schema") {
      opts.devmapSchema = Number(argv[++i]);
    } else if (arg === "--manvi-dc-store-schema") {
      opts.manviDcStoreSchema = Number(argv[++i]);
    } else if (arg === "--manifest") {
      opts.manifestPath = path.resolve(argv[++i] ?? "");
    } else {
      throw new Error(`unknown option ${JSON.stringify(arg)}`);
    }
  }
  return opts;
}

/** @param {string[]} argv */
export async function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }

  let opts;
  try {
    opts = parseArgs(argv);
  } catch (e) {
    console.error(`FAIL: ${e instanceof Error ? e.message : String(e)}\n`);
    console.error(usage());
    return 2;
  }

  let vendored;
  try {
    vendored = readVendoredSchemas();
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (opts.json) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 2;
  }

  if (opts.mode === "check") {
    let manifest;
    try {
      manifest = JSON.parse(readFileSync(opts.manifestPath, "utf8"));
    } catch (e) {
      const msg = `could not read ${opts.manifestPath}: ${e instanceof Error ? e.message : String(e)}`;
      if (opts.json) console.log(JSON.stringify({ ok: false, error: msg }));
      else console.error(`FAIL: ${msg}`);
      return 2;
    }
    const problems = validateManifest(manifest, vendored);
    const ok = problems.length === 0;
    if (opts.json) {
      console.log(JSON.stringify({ ok, vendored, pinCount: manifest.pins?.length ?? 0, problems }));
    } else if (ok) {
      console.log(
        `OK: release_pins.json matches vendored schemas (devmap >= ${vendored.devmapMinReaderSchema}, dc-store ${vendored.dcStoreSchema}; ${manifest.pins.length} shipped pin(s))`,
      );
    } else {
      for (const p of problems) console.error(`FAIL: ${p}`);
    }
    return ok ? 0 : 1;
  }

  try {
    const { manifest, rejected } = await verifyCandidates(opts, vendored);
    if (opts.json) {
      console.log(JSON.stringify({ ok: true, vendored, written: opts.write, manifest, rejected }));
    } else {
      console.log(
        `Verified ${manifest.pins.length} compatible pin(s) for vendored schemas (devmap >= ${vendored.devmapMinReaderSchema}, dc-store ${vendored.dcStoreSchema}).`,
      );
      for (const reason of rejected) console.log(`Skipped: ${reason}`);
      if (opts.write) console.log(`Wrote ${opts.manifestPath}`);
    }
    return 0;
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (opts.json) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 1;
  }
}

if (
  import.meta.url === `file://${process.argv[1]}` ||
  process.argv[1]?.endsWith("verify-release-pins.mjs")
) {
  main().then((code) => {
    process.exitCode = code;
  });
}
