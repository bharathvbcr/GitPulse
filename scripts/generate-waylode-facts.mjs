#!/usr/bin/env node
/**
 * Generate the canonical Waylode facts manifest from GitPulse release metadata,
 * MCP tool/resource/prompt catalogs, shipped module presence, and live
 * IPC/wire-type contract checks.
 *
 * Runs completely offline with Node and fails non-zero if either contract check
 * fails or any required source is missing.
 *
 * Usage:
 *   node scripts/generate-waylode-facts.mjs
 *   node scripts/generate-waylode-facts.mjs --out /path/to/waylodeFacts.json
 */

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(HERE, "..");
const REPO_URL = "https://github.com/bharathvbcr/GitPulse";

/**
 * @typedef {{
 *   aimdLandQueue: boolean,
 *   pureOdbMergeTrain: boolean,
 *   gitReplayStackRestacking: boolean,
 *   privacyAndPermissions: boolean,
 * }} ShippedFeatures
 */

/**
 * @typedef {{
 *   schemaVersion: number,
 *   version: string,
 *   releaseTag: string,
 *   releaseDate: string,
 *   releaseUrl: string,
 *   repoUrl: string,
 *   mcp: {
 *     tools: {
 *       total: number,
 *       waylode: number,
 *       codeintel: number,
 *       devmap: number,
 *     },
 *     resources: {
 *       total: number,
 *       facets: number,
 *       serverDocs: number,
 *     },
 *     prompts: number,
 *   },
 *   ipc: {
 *     handlers: number,
 *     invoked: number,
 *     annotated: number,
 *     orphans: number,
 *     missing: number,
 *   },
 *   wireTypes: {
 *     contracts: number,
 *     structs: number,
 *     fields: number,
 *   },
 *   shippedFeatures: ShippedFeatures,
 * }} WaylodeFacts
 */

/**
 * @typedef {{
 *   repoRoot?: string,
 *   ipcScript?: string,
 *   typesScript?: string,
 *   runNodeJson?: (scriptPath: string, args: string[], cwd: string) => unknown,
 * }} GenerateOptions
 */

/**
 * Escape a literal string for use inside a RegExp.
 * @param {string} value
 * @returns {string}
 */
function escapeRegex(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Extract the release date (YYYY-MM-DD) for a given version from CHANGELOG.md.
 * @param {string} changelogText
 * @param {string} version
 * @returns {string}
 */
export function parseReleaseDate(changelogText, version) {
  const pattern = new RegExp(
    `^##\\s+\\[${escapeRegex(version)}\\]\\s+-\\s+(\\d{4}-\\d{2}-\\d{2})\\b`,
    "m",
  );
  const match = pattern.exec(changelogText);
  if (!match) {
    throw new Error(`CHANGELOG.md does not contain a dated heading for version ${version}`);
  }
  return match[1];
}

/**
 * Count struct literals inside a Rust `const <NAME>: &[...] = &[ ... ];` slice.
 * @param {string} rustSource
 * @param {string} constName
 * @param {string} structName
 * @returns {number}
 */
export function countRustConstEntries(rustSource, constName, structName) {
  const blockPattern = new RegExp(
    `const\\s+${escapeRegex(constName)}\\s*:\\s*&\\[${escapeRegex(structName)}\\]\\s*=\\s*&\\[([\\s\\S]*?)\\n\\];`,
  );
  const blockMatch = blockPattern.exec(rustSource);
  if (!blockMatch) {
    throw new Error(`Could not locate const ${constName}: &[${structName}] block`);
  }
  const entryPattern = new RegExp(`\\b${escapeRegex(structName)}\\s*\\{`, "g");
  const matches = blockMatch[1].match(entryPattern);
  if (!matches || matches.length === 0) {
    throw new Error(`const ${constName}: &[${structName}] contains zero entries`);
  }
  return matches.length;
}

/**
 * Count MCP tools from tool_input_schemas.snapshot.json.
 * @param {unknown} snapshot
 * @returns {{ total: number, waylode: number, codeintel: number, devmap: number }}
 */
export function countMcpTools(snapshot) {
  if (!snapshot || typeof snapshot !== "object" || Array.isArray(snapshot)) {
    throw new Error("tool_input_schemas.snapshot.json must be a JSON object keyed by tool name");
  }
  const names = Object.keys(snapshot);
  if (names.length === 0) {
    throw new Error("tool_input_schemas.snapshot.json contains zero tools");
  }
  const waylode = names.filter((n) => n.startsWith("waylode_")).length;
  const codeintel = names.filter((n) => n.startsWith("waylode_codeintel_")).length;
  const devmap = names.filter((n) => n.startsWith("devmap_")).length;
  return {
    total: names.length,
    waylode,
    codeintel,
    devmap,
  };
}

/**
 * Execute a Node script with `--json` and parse its JSON stdout.
 * Fails with a descriptive error if the process exits non-zero or emits invalid JSON.
 * @param {string} scriptPath
 * @param {string[]} args
 * @param {string} cwd
 * @returns {unknown}
 */
export function runNodeScriptJson(scriptPath, args, cwd) {
  const result = spawnSync(process.execPath, [scriptPath, ...args], {
    cwd,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  if (result.error) {
    throw new Error(`Failed to execute ${path.basename(scriptPath)}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = (result.stderr || result.stdout || "").trim().slice(0, 500);
    throw new Error(
      `${path.basename(scriptPath)} failed with exit code ${result.status}${detail ? `: ${detail}` : ""}`,
    );
  }
  try {
    return JSON.parse(result.stdout);
  } catch (err) {
    throw new Error(
      `${path.basename(scriptPath)} emitted invalid JSON: ${/** @type {Error} */ (err).message}`,
    );
  }
}

/**
 * Check whether every listed repository-relative path exists as a file.
 * @param {string} repoRoot
 * @param {string[]} relPaths
 * @returns {boolean}
 */
function allModulesPresent(repoRoot, relPaths) {
  return relPaths.every((rel) => {
    const abs = path.join(repoRoot, rel);
    try {
      return fs.statSync(abs).isFile();
    } catch {
      return false;
    }
  });
}

/**
 * Build the canonical Waylode facts manifest from GitPulse sources and contract checks.
 * @param {GenerateOptions} [options]
 * @returns {WaylodeFacts}
 */
export function generateWaylodeFacts(options = {}) {
  const repoRoot = options.repoRoot ?? REPO_ROOT;
  const ipcScript = options.ipcScript ?? path.join(repoRoot, "scripts", "check-ipc-contract.mjs");
  const typesScript = options.typesScript ?? path.join(repoRoot, "scripts", "check-coverage-types.mjs");
  const runJson = options.runNodeJson ?? runNodeScriptJson;

  const pkg = JSON.parse(fs.readFileSync(path.join(repoRoot, "package.json"), "utf8"));
  if (typeof pkg.version !== "string" || pkg.version.trim() === "") {
    throw new Error("package.json is missing a valid version string");
  }
  const version = pkg.version.trim();
  const releaseTag = `v${version}`;
  const releaseUrl = `${REPO_URL}/releases/tag/${releaseTag}`;

  const changelogText = fs.readFileSync(path.join(repoRoot, "CHANGELOG.md"), "utf8");
  const releaseDate = parseReleaseDate(changelogText, version);

  const mcpSnapshot = JSON.parse(
    fs.readFileSync(
      path.join(repoRoot, "src-tauri", "src", "mcp", "tool_input_schemas.snapshot.json"),
      "utf8",
    ),
  );
  const tools = countMcpTools(mcpSnapshot);

  const resourcesRs = fs.readFileSync(
    path.join(repoRoot, "src-tauri", "src", "mcp", "resources.rs"),
    "utf8",
  );
  const facets = countRustConstEntries(resourcesRs, "FACETS", "Facet");
  const serverDocs = countRustConstEntries(resourcesRs, "SERVER_DOCS", "Facet");

  const promptsRs = fs.readFileSync(
    path.join(repoRoot, "src-tauri", "src", "mcp", "prompts.rs"),
    "utf8",
  );
  const prompts = countRustConstEntries(promptsRs, "CATALOG", "Prompt");

  const ipcRaw = /** @type {Record<string, unknown>} */ (runJson(ipcScript, ["--json"], repoRoot));
  if (!ipcRaw || typeof ipcRaw !== "object" || ipcRaw.ok !== true) {
    throw new Error("check-ipc-contract.mjs reported ok !== true");
  }
  const registeredCount = Number(ipcRaw.registeredCount);
  const invokedCount = Number(ipcRaw.invokedCount);
  const annotatedCount = Number(ipcRaw.annotatedCount);
  const orphans = Array.isArray(ipcRaw.orphans) ? ipcRaw.orphans.length : 0;
  const missing = Array.isArray(ipcRaw.missing) ? ipcRaw.missing.length : 0;
  if (!Number.isInteger(registeredCount) || registeredCount <= 0) {
    throw new Error(`Invalid IPC registeredCount: ${String(ipcRaw.registeredCount)}`);
  }

  const typesRaw = runJson(typesScript, ["--json"], repoRoot);
  if (!Array.isArray(typesRaw) || typesRaw.length === 0) {
    throw new Error("check-coverage-types.mjs did not return a non-empty contract array");
  }
  let structs = 0;
  let fields = 0;
  for (const entry of typesRaw) {
    const item = /** @type {Record<string, unknown>} */ (entry);
    if (!item || item.ok !== true) {
      throw new Error(`Wire-type contract failed: ${String(item?.label ?? "unknown")}`);
    }
    structs += Number(item.rustCount);
    fields += Number(item.fieldCount);
  }

  /** @type {ShippedFeatures} */
  const shippedFeatures = {
    aimdLandQueue: allModulesPresent(repoRoot, ["src-tauri/src/engine/land_queue.rs"]),
    pureOdbMergeTrain: allModulesPresent(repoRoot, ["src-tauri/src/engine/land_proposals.rs"]),
    gitReplayStackRestacking: allModulesPresent(repoRoot, ["src-tauri/src/stack/mod.rs"]),
    privacyAndPermissions: allModulesPresent(repoRoot, [
      "src-tauri/src/desktop/permissions.rs",
      "src/lib/components/PermissionsSettings.svelte",
    ]),
  };

  return {
    schemaVersion: 1,
    version,
    releaseTag,
    releaseDate,
    releaseUrl,
    repoUrl: REPO_URL,
    mcp: {
      tools,
      resources: {
        total: facets + serverDocs,
        facets,
        serverDocs,
      },
      prompts,
    },
    ipc: {
      handlers: registeredCount,
      invoked: invokedCount,
      annotated: annotatedCount,
      orphans,
      missing,
    },
    wireTypes: {
      contracts: typesRaw.length,
      structs,
      fields,
    },
    shippedFeatures,
  };
}

/**
 * Parse CLI arguments.
 * @param {string[]} argv
 * @returns {{ outPath: string | null, help: boolean }}
 */
export function parseArgs(argv) {
  /** @type {string | null} */
  let outPath = null;
  let help = false;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      help = true;
    } else if (arg === "--out") {
      const next = argv[++i];
      if (!next) throw new Error("--out requires a file path");
      outPath = path.resolve(next);
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return { outPath, help };
}

/**
 * CLI entrypoint.
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  /** @type {{ outPath: string | null, help: boolean }} */
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`generate-waylode-facts: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  if (opts.help) {
    console.log(
      [
        "generate-waylode-facts — emit canonical Waylode facts JSON from GitPulse contracts.",
        "",
        "Usage:",
        "  node scripts/generate-waylode-facts.mjs [--out <path>]",
      ].join("\n"),
    );
    return 0;
  }
  try {
    const facts = generateWaylodeFacts();
    const json = `${JSON.stringify(facts, null, 2)}\n`;
    if (opts.outPath) {
      fs.mkdirSync(path.dirname(opts.outPath), { recursive: true });
      fs.writeFileSync(opts.outPath, json, "utf8");
    } else {
      process.stdout.write(json);
    }
    return 0;
  } catch (err) {
    console.error(`generate-waylode-facts: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
