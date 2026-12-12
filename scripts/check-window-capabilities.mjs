#!/usr/bin/env node
/**
 * Declarative multi-window Tauri capability generator and drift checker.
 *
 * Reads `src-tauri/window-policies.json`, derives each window's expected
 * `allow-cmd-*` permissions from `src-tauri/src/lib.rs` (`generate_handler!`)
 * and shipped frontend sources under `src/`, and either:
 *   - `--check` (default): verifies every file in `src-tauri/capabilities/*.json`
 *     matches the derived output with zero drift and zero unmanaged files; or
 *   - `--write`: regenerates `src-tauri/capabilities/*.json` deterministically.
 *
 * Exit codes: 0 in sync (or written) · 1 capability drift detected · 2 invalid
 * arguments, missing inputs, or invalid window policy.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  allowPermissionFor,
  collectFrontendFiles,
  DEFAULT_LIB_RS,
  DEFAULT_SRC_DIR,
  parseRegisteredHandlers,
  scanInvokeCallSites,
} from "./check-ipc-contract.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const DEFAULT_POLICY_PATH = path.join(REPO_ROOT, "src-tauri", "window-policies.json");
export const DEFAULT_CAPABILITIES_DIR = path.join(REPO_ROOT, "src-tauri", "capabilities");
export { DEFAULT_LIB_RS, DEFAULT_SRC_DIR };

/**
 * @typedef {{
 *   mode: "all-invoked" | "entry-closure" | "explicit",
 *   entry?: string,
 *   exclude?: string[],
 *   allow?: string[],
 * }} AppCommandsPolicy
 * @typedef {{
 *   identifier: string,
 *   file: string,
 *   description: string,
 *   windows: string[],
 *   corePermissions: string[],
 *   plugins: Record<string, string[]>,
 *   appCommands: AppCommandsPolicy,
 * }} WindowPolicy
 * @typedef {{
 *   schema: string,
 *   windows: WindowPolicy[],
 * }} WindowPolicyManifest
 */

/**
 * Rejects unscoped window wildcards (such as `*`, `**`, `*-foo`, or empty strings).
 * A valid window scope is either an exact literal label (`main`, `status-popover`)
 * or a prefixed wildcard (`waylode-popout-*`) with a non-empty literal prefix.
 *
 * @param {string} pattern
 * @returns {string | null} error reason, or null if valid
 */
export function validateWindowPattern(pattern) {
  if (typeof pattern !== "string" || pattern.trim() === "") {
    return "window pattern must be a non-empty string";
  }
  if (pattern !== pattern.trim()) {
    return `window pattern ${JSON.stringify(pattern)} must not have leading/trailing whitespace`;
  }
  if (pattern.includes("*")) {
    const starIndex = pattern.indexOf("*");
    const prefix = pattern.slice(0, starIndex);
    if (prefix.length < 3 || !/^[a-z0-9][a-z0-9_-]*-$/i.test(prefix)) {
      return `window wildcard ${JSON.stringify(pattern)} must have a scoped hyphen-terminated prefix (e.g. "waylode-popout-*")`;
    }
    if (pattern.slice(starIndex) !== "*") {
      return `window wildcard ${JSON.stringify(pattern)} may only end with a single trailing "*"`;
    }
    return null;
  }
  if (!/^[a-z0-9][a-z0-9_-]*$/i.test(pattern)) {
    return `window label ${JSON.stringify(pattern)} contains invalid characters`;
  }
  return null;
}

/**
 * Resolves the relative value-import closure starting from `entryFile`,
 * ignoring `import type` statements (matching `status_popover_sources` in
 * `src-tauri/tests/acl_contract.rs`).
 *
 * @param {string} entryFile
 * @returns {string[]}
 */
export function resolveEntryClosure(entryFile) {
  const absEntry = path.resolve(entryFile);
  if (!existsSync(absEntry)) {
    throw new Error(`entry-closure target does not exist: ${absEntry}`);
  }
  /** @type {Set<string>} */
  const seen = new Set();
  const queue = [absEntry];
  while (queue.length > 0) {
    const file = queue.pop();
    if (!file || seen.has(file)) continue;
    seen.add(file);
    const source = readFileSync(file, "utf8");
    const statements = source.split("import ").slice(1);
    for (const statement of statements) {
      const head = statement.split(";")[0] ?? "";
      if (head.trimStart().startsWith("type ")) continue;
      const specMatch = head.match(/["'](\.[^"']+)["']/);
      if (!specMatch) continue;
      const spec = specMatch[1];
      const base = path.resolve(path.dirname(file), spec);
      const candidates = [base, `${base}.ts`, `${base}.svelte`, path.join(base, "index.ts")];
      for (const candidate of candidates) {
        if (existsSync(candidate) && !candidate.endsWith(path.sep)) {
          queue.push(candidate);
          break;
        }
      }
    }
  }
  return [...seen]
    .filter((file) => file.endsWith(".ts") || file.endsWith(".svelte"))
    .sort();
}

/**
 * Extracts quoted `cmd_*` literals from non-comment lines of the given files
 * (matching `command_literals` in `src-tauri/tests/acl_contract.rs`).
 *
 * @param {string[]} files
 * @returns {Set<string>}
 */
export function scanCommandLiterals(files) {
  /** @type {Set<string>} */
  const found = new Set();
  for (const file of files) {
    const source = readFileSync(file, "utf8");
    for (const line of source.split(/\r?\n/)) {
      const trimmed = line.trimStart();
      if (trimmed.startsWith("//") || trimmed.startsWith("*") || trimmed.startsWith("/*")) {
        continue;
      }
      for (const match of line.matchAll(/["'](cmd_[A-Za-z0-9_]+)["']/g)) {
        found.add(match[1]);
      }
    }
  }
  return found;
}

/**
 * Sorts and deduplicates an array of strings lexicographically (ASCII/code-unit order).
 *
 * @param {string[]} items
 * @returns {string[]}
 */
function sortedUnique(items) {
  return [...new Set(items)].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

/**
 * Validates the declarative policy manifest structure and window patterns.
 *
 * @param {unknown} raw
 * @returns {WindowPolicyManifest}
 */
export function validatePolicyManifest(raw) {
  if (!raw || typeof raw !== "object") {
    throw new Error("window policy manifest must be a JSON object");
  }
  const obj = /** @type {Record<string, unknown>} */ (raw);
  if (typeof obj.schema !== "string" || !obj.schema.trim()) {
    throw new Error("window policy manifest requires a non-empty `schema` string");
  }
  if (!Array.isArray(obj.windows) || obj.windows.length === 0) {
    throw new Error("window policy manifest requires a non-empty `windows` array");
  }
  /** @type {Set<string>} */
  const seenIds = new Set();
  /** @type {Set<string>} */
  const seenFiles = new Set();
  /** @type {WindowPolicy[]} */
  const windows = [];

  for (const entry of obj.windows) {
    if (!entry || typeof entry !== "object") {
      throw new Error("each window policy entry must be an object");
    }
    const w = /** @type {Record<string, unknown>} */ (entry);
    if (typeof w.identifier !== "string" || !w.identifier.trim()) {
      throw new Error("window policy entry missing `identifier`");
    }
    if (seenIds.has(w.identifier)) {
      throw new Error(`duplicate window policy identifier: ${w.identifier}`);
    }
    seenIds.add(w.identifier);

    if (typeof w.file !== "string" || !w.file.endsWith(".json") || w.file.includes("/") || w.file.includes("\\")) {
      throw new Error(`window policy ${w.identifier} has invalid file name: ${JSON.stringify(w.file)}`);
    }
    if (seenFiles.has(w.file)) {
      throw new Error(`duplicate window policy file: ${w.file}`);
    }
    seenFiles.add(w.file);

    if (typeof w.description !== "string" || !w.description.trim()) {
      throw new Error(`window policy ${w.identifier} missing \`description\``);
    }
    if (!Array.isArray(w.windows) || w.windows.length === 0) {
      throw new Error(`window policy ${w.identifier} must declare at least one window pattern`);
    }
    for (const pattern of w.windows) {
      const err = validateWindowPattern(pattern);
      if (err) {
        throw new Error(`window policy ${w.identifier}: ${err}`);
      }
    }
    if (!Array.isArray(w.corePermissions) || !w.corePermissions.every((p) => typeof p === "string")) {
      throw new Error(`window policy ${w.identifier} requires string[] \`corePermissions\``);
    }
    if (!w.plugins || typeof w.plugins !== "object" || Array.isArray(w.plugins)) {
      throw new Error(`window policy ${w.identifier} requires object \`plugins\``);
    }
    for (const [ns, perms] of Object.entries(/** @type {Record<string, unknown>} */ (w.plugins))) {
      if (!Array.isArray(perms) || !perms.every((p) => typeof p === "string")) {
        throw new Error(`window policy ${w.identifier}: plugins.${ns} must be string[]`);
      }
    }
    if (!w.appCommands || typeof w.appCommands !== "object" || Array.isArray(w.appCommands)) {
      throw new Error(`window policy ${w.identifier} requires \`appCommands\` object`);
    }
    const appCmds = /** @type {Record<string, unknown>} */ (w.appCommands);
    if (appCmds.mode !== "all-invoked" && appCmds.mode !== "entry-closure" && appCmds.mode !== "explicit") {
      throw new Error(`window policy ${w.identifier}: invalid appCommands.mode ${JSON.stringify(appCmds.mode)}`);
    }
    if (appCmds.mode === "entry-closure" && (typeof appCmds.entry !== "string" || !appCmds.entry.trim())) {
      throw new Error(`window policy ${w.identifier}: entry-closure mode requires \`entry\``);
    }
    if (appCmds.mode === "explicit" && (!Array.isArray(appCmds.allow) || !appCmds.allow.every((c) => typeof c === "string"))) {
      throw new Error(`window policy ${w.identifier}: explicit mode requires string[] \`allow\``);
    }
    windows.push(/** @type {WindowPolicy} */ (entry));
  }

  return { schema: obj.schema, windows };
}

/**
 * Derives the exact capability JSON object for one window policy.
 *
 * @param {WindowPolicy} policy
 * @param {{
 *   schema: string,
 *   registered: Set<string>,
 *   allInvoked: Set<string>,
 *   repoRoot: string,
 * }} context
 */
export function deriveCapability(policy, context) {
  const { schema, registered, allInvoked, repoRoot } = context;

  /** @type {string[]} */
  let commands = [];
  if (policy.appCommands.mode === "all-invoked") {
    const excluded = new Set(policy.appCommands.exclude ?? []);
    for (const name of excluded) {
      if (!registered.has(name)) {
        throw new Error(`window policy ${policy.identifier}: excluded command ${JSON.stringify(name)} is not registered`);
      }
    }
    commands = [...allInvoked].filter((name) => registered.has(name) && !excluded.has(name));
  } else if (policy.appCommands.mode === "entry-closure") {
    const entryPath = path.resolve(repoRoot, policy.appCommands.entry ?? "");
    const files = resolveEntryClosure(entryPath);
    const literals = scanCommandLiterals(files);
    commands = [...literals].filter((name) => registered.has(name));
  } else if (policy.appCommands.mode === "explicit") {
    for (const name of policy.appCommands.allow ?? []) {
      if (!registered.has(name)) {
        throw new Error(`window policy ${policy.identifier}: explicit command ${JSON.stringify(name)} is not registered`);
      }
    }
    commands = [...(policy.appCommands.allow ?? [])];
  }

  const corePerms = sortedUnique(policy.corePermissions);
  const pluginPerms = sortedUnique(
    Object.keys(policy.plugins)
      .sort()
      .flatMap((ns) => policy.plugins[ns]),
  );
  const appPerms = sortedUnique(commands.map((cmd) => allowPermissionFor(cmd)));

  return {
    $schema: schema,
    identifier: policy.identifier,
    description: policy.description,
    windows: [...policy.windows],
    permissions: [...corePerms, ...pluginPerms, ...appPerms],
  };
}

/**
 * Formats a derived capability object as deterministic JSON with trailing newline.
 *
 * @param {ReturnType<typeof deriveCapability>} capability
 * @returns {string}
 */
export function formatCapabilityJson(capability) {
  return `${JSON.stringify(capability, null, 2)}\n`;
}

/**
 * Computes diffs between derived capability files and on-disk files.
 *
 * @param {{
 *   policyPath?: string,
 *   libPath?: string,
 *   srcDir?: string,
 *   capabilitiesDir?: string,
 *   repoRoot?: string,
 *   write?: boolean,
 * }} [options]
 */
export function syncOrCheckCapabilities(options = {}) {
  const {
    policyPath = DEFAULT_POLICY_PATH,
    libPath = DEFAULT_LIB_RS,
    srcDir = DEFAULT_SRC_DIR,
    capabilitiesDir = DEFAULT_CAPABILITIES_DIR,
    repoRoot = REPO_ROOT,
    write = false,
  } = options;

  const manifest = validatePolicyManifest(JSON.parse(readFileSync(policyPath, "utf8")));
  const libSource = readFileSync(libPath, "utf8");
  const { handlers, errors } = parseRegisteredHandlers(libSource);
  if (errors.length > 0) {
    throw new Error(`failed to parse generate_handler! in ${libPath}: ${errors.join("; ")}`);
  }
  const registered = new Set(handlers.keys());
  const frontendFiles = collectFrontendFiles([srcDir]);
  const { invoked } = scanInvokeCallSites(frontendFiles);
  const allInvoked = new Set(invoked.keys());

  /** @type {Array<{ file: string, status: "ok" | "written" | "drifted" | "missing", added: string[], removed: string[] }>} */
  const results = [];
  /** @type {Set<string>} */
  const managedFiles = new Set();

  if (write) {
    mkdirSync(capabilitiesDir, { recursive: true });
  }

  for (const policy of manifest.windows) {
    managedFiles.add(policy.file);
    const derived = deriveCapability(policy, {
      schema: manifest.schema,
      registered,
      allInvoked,
      repoRoot,
    });
    const expectedText = formatCapabilityJson(derived);
    const targetPath = path.join(capabilitiesDir, policy.file);

    if (!existsSync(targetPath)) {
      if (write) {
        writeFileSync(targetPath, expectedText, "utf8");
        results.push({ file: policy.file, status: "written", added: derived.permissions, removed: [] });
      } else {
        results.push({ file: policy.file, status: "missing", added: derived.permissions, removed: [] });
      }
      continue;
    }

    const actualText = readFileSync(targetPath, "utf8");
    if (actualText === expectedText) {
      results.push({ file: policy.file, status: "ok", added: [], removed: [] });
      continue;
    }

    /** @type {string[]} */
    let actualPerms = [];
    try {
      const parsed = JSON.parse(actualText);
      if (Array.isArray(parsed?.permissions)) {
        actualPerms = parsed.permissions.map((/** @type {unknown} */ p) =>
          typeof p === "string"
            ? p
            : String((/** @type {{ identifier?: unknown } | null} */ (p))?.identifier ?? ""),
        );
      }
    } catch {
      actualPerms = [];
    }
    const actualSet = new Set(actualPerms);
    const expectedSet = new Set(derived.permissions);
    const added = derived.permissions.filter((p) => !actualSet.has(p));
    const removed = actualPerms.filter((p) => !expectedSet.has(p));

    if (write) {
      writeFileSync(targetPath, expectedText, "utf8");
      results.push({ file: policy.file, status: "written", added, removed });
    } else {
      results.push({ file: policy.file, status: "drifted", added, removed });
    }
  }

  /** @type {string[]} */
  const unmanagedFiles = [];
  if (existsSync(capabilitiesDir)) {
    for (const entry of readdirSync(capabilitiesDir)) {
      if (entry.endsWith(".json") && !managedFiles.has(entry)) {
        unmanagedFiles.push(entry);
      }
    }
  }
  unmanagedFiles.sort();

  const ok =
    unmanagedFiles.length === 0 &&
    results.every((r) => r.status === "ok" || r.status === "written");

  return { ok, results, unmanagedFiles };
}

export function usage() {
  return formatUsage({
    name: "check-window-capabilities",
    summary: "Generate or verify src-tauri/capabilities/*.json from src-tauri/window-policies.json.",
    flags: [
      { flag: "--check", description: "Verify generated capability files match disk (default; exit 1 on drift)" },
      { flag: "--write", description: "Regenerate src-tauri/capabilities/*.json from window-policies.json" },
      { flag: "--policy <path>", description: "Path to window-policies.json (default: src-tauri/window-policies.json)" },
      { flag: "--lib <path>", description: "Path to src-tauri/src/lib.rs" },
      { flag: "--src <dir>", description: "Path to frontend src/ directory" },
      { flag: "--capabilities-dir <dir>", description: "Directory containing generated capability JSON files" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 capabilities match policy (or written) · 1 capability drift or unmanaged file · 2 invalid option or policy",
  });
}

/**
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }

  let write = false;
  let policyPath = DEFAULT_POLICY_PATH;
  let libPath = DEFAULT_LIB_RS;
  let srcDir = DEFAULT_SRC_DIR;
  let capabilitiesDir = DEFAULT_CAPABILITIES_DIR;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      write = false;
    } else if (arg === "--write") {
      write = true;
    } else if (arg === "--policy" || arg === "--lib" || arg === "--src" || arg === "--capabilities-dir") {
      const value = argv[++i];
      if (!value || value.startsWith("--")) {
        console.error(`FAIL: ${arg} requires a value`);
        return 2;
      }
      if (arg === "--policy") policyPath = path.resolve(value);
      else if (arg === "--lib") libPath = path.resolve(value);
      else if (arg === "--src") srcDir = path.resolve(value);
      else capabilitiesDir = path.resolve(value);
    } else {
      console.error(`FAIL: unknown option ${JSON.stringify(arg)}`);
      return 2;
    }
  }

  try {
    const report = syncOrCheckCapabilities({
      policyPath,
      libPath,
      srcDir,
      capabilitiesDir,
      write,
    });

    for (const item of report.results) {
      if (item.status === "ok") {
        console.log(`  OK      ${item.file}`);
      } else if (item.status === "written") {
        console.log(`  WRITTEN ${item.file} (+${item.added.length} / -${item.removed.length})`);
      } else if (item.status === "missing") {
        console.error(`  MISSING ${item.file} (run \`node scripts/check-window-capabilities.mjs --write\`)`);
      } else {
        console.error(
          `  DRIFT   ${item.file} (+${item.added.length} missing, -${item.removed.length} surplus; run \`node scripts/check-window-capabilities.mjs --write\`)`,
        );
        if (item.added.length > 0) {
          console.error(`          missing: ${item.added.slice(0, 8).join(", ")}${item.added.length > 8 ? ` (+${item.added.length - 8} more)` : ""}`);
        }
        if (item.removed.length > 0) {
          console.error(`          surplus: ${item.removed.slice(0, 8).join(", ")}${item.removed.length > 8 ? ` (+${item.removed.length - 8} more)` : ""}`);
        }
      }
    }

    for (const file of report.unmanagedFiles) {
      console.error(`  UNMANAGED ${file} (not declared in window-policies.json)`);
    }

    if (!report.ok) {
      console.error("\nFAIL: window capabilities drifted from src-tauri/window-policies.json.");
      return 1;
    }
    console.log(`\nOK: ${report.results.length} window capability files ${write ? "synced" : "verified"}.`);
    return 0;
  } catch (error) {
    console.error(`FAIL: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
