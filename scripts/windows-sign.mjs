#!/usr/bin/env node
/**
 * Windows Authenticode signing wrapper invoked by Tauri's `bundle.windows.signCommand`.
 *
 * Uses Azure Trusted Signing (`signtool.exe` + `Azure.CodeSigning.Dlib.dll` +
 * metadata JSON) authenticated via GitHub OIDC in CI. Local contributor builds
 * without Azure Trusted Signing env vars skip signing cleanly and exit 0 so
 * `bun tauri build` works out of the box without CI secrets.
 *
 * When invoked on the main binary (`waylode.exe`), also signs every unsigned
 * sibling `[[bin]]` declared in `src-tauri/Cargo.toml` in the same directory
 * so all five executables are signed before WiX/NSIS packages them.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { declaredBinaryNames } from "./check-release-assets.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_TIMESTAMP_URL = "http://timestamp.acs.microsoft.com";

/**
 * Whether Azure Trusted Signing environment variables are configured.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isAzureSigningConfigured(env = process.env) {
  return Boolean(env.AZURE_SIGNING_DLIB?.trim() && env.AZURE_SIGNING_METADATA?.trim());
}

/**
 * Whether signing is strictly required (set in CI release workflows so a
 * missing secret or misconfigured runner never silently ships unsigned assets).
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isWindowsSigningRequired(env = process.env) {
  return env.WAYLODE_REQUIRE_WINDOWS_SIGNING === "1";
}

/**
 * Locate `signtool.exe`, preferring `SIGNTOOL_PATH`, then Windows Kits 10
 * matching the host architecture (`arm64` or `x64`), then `"signtool.exe"` on PATH.
 *
 * @param {{ env?: NodeJS.ProcessEnv, arch?: string, existsFn?: (p: string) => boolean, readdirFn?: (p: string) => string[] }} [options]
 * @returns {string}
 */
export function findSigntool({
  env = process.env,
  arch = process.arch,
  existsFn = existsSync,
  readdirFn = readdirSync,
} = {}) {
  const explicit = env.SIGNTOOL_PATH?.trim();
  if (explicit) return explicit;

  const kitsBin = path.win32.join("C:\\Program Files (x86)", "Windows Kits", "10", "bin");
  if (existsFn(kitsBin)) {
    const preferredArchs = arch === "arm64" ? ["arm64", "x64"] : ["x64", "arm64"];
    const versions = readdirFn(kitsBin)
      .filter((entry) => /^\d+\.\d+\.\d+\.\d+$/.test(entry))
      .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }));
    for (const version of versions) {
      for (const sdkArch of preferredArchs) {
        const candidate = path.win32.join(kitsBin, version, sdkArch, "signtool.exe");
        if (existsFn(candidate)) return candidate;
      }
    }
  }
  return "signtool.exe";
}

/**
 * Build the `signtool.exe sign` argument vector for Azure Trusted Signing.
 *
 * @param {{ filePath: string, dlibPath: string, metadataPath: string, timestampUrl?: string }} input
 * @returns {string[]}
 */
export function buildSigntoolSignArgs({
  filePath,
  dlibPath,
  metadataPath,
  timestampUrl = DEFAULT_TIMESTAMP_URL,
}) {
  return [
    "sign",
    "/v",
    "/fd",
    "SHA256",
    "/tr",
    timestampUrl,
    "/td",
    "SHA256",
    "/dlib",
    dlibPath,
    "/dmdf",
    metadataPath,
    filePath,
  ];
}

/**
 * Derive sibling helper `.exe` paths when `targetPath` is the main application
 * binary (`<mainBinaryName>.exe`), reading `[[bin]]` entries from `Cargo.toml`.
 *
 * @param {{ targetPath: string, repoRoot?: string, existsFn?: (p: string) => boolean, readFileFn?: (p: string) => string }} input
 * @returns {string[]}
 */
export function siblingHelperExecutables({
  targetPath,
  repoRoot = REPO_ROOT,
  existsFn = existsSync,
  readFileFn = (p) => readFileSync(p, "utf8"),
}) {
  const tauriConfPath = path.join(repoRoot, "src-tauri", "tauri.conf.json");
  const cargoTomlPath = path.join(repoRoot, "src-tauri", "Cargo.toml");
  if (!existsFn(tauriConfPath) || !existsFn(cargoTomlPath)) return [];

  const conf = /** @type {{ mainBinaryName?: unknown }} */ (JSON.parse(readFileFn(tauriConfPath)));
  if (typeof conf.mainBinaryName !== "string" || !conf.mainBinaryName) return [];

  const mainExe = `${conf.mainBinaryName}.exe`.toLowerCase();
  if (path.basename(targetPath).toLowerCase() !== mainExe) return [];

  const dir = path.dirname(targetPath);
  const declared = declaredBinaryNames(readFileFn(cargoTomlPath));
  /** @type {string[]} */
  const helpers = [];
  for (const name of declared) {
    if (name === conf.mainBinaryName) continue;
    const candidate = path.join(dir, `${name}.exe`);
    if (existsFn(candidate)) helpers.push(candidate);
  }
  return helpers;
}

/**
 * Check whether `filePath` already carries a valid Authenticode signature.
 *
 * @param {string} signtool
 * @param {string} filePath
 * @param {(cmd: string, args: string[]) => { status: number | null, stdout?: string, stderr?: string, error?: Error }} runFn
 * @returns {boolean}
 */
export function isAlreadySigned(signtool, filePath, runFn) {
  const result = runFn(signtool, ["verify", "/pa", "/q", filePath]);
  return !result.error && result.status === 0;
}

/**
 * Run `signtool.exe sign` with bounded retries for transient timestamp/network errors.
 *
 * @param {{
 *   filePath: string,
 *   signtool: string,
 *   args: string[],
 *   runFn: (cmd: string, args: string[]) => { status: number | null, stdout?: string, stderr?: string, error?: Error },
 *   maxAttempts?: number,
 *   sleepMs?: (ms: number) => void,
 * }} input
 */
export function signFileWithRetry({
  filePath,
  signtool,
  args,
  runFn,
  maxAttempts = 3,
  sleepMs = (ms) => {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
  },
}) {
  let lastError = "unknown signtool failure";
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    const result = runFn(signtool, args);
    if (!result.error && result.status === 0) return;
    lastError = result.error
      ? result.error.message
      : `signtool exited ${result.status ?? "unknown"}: ${(result.stderr || result.stdout || "").trim()}`;
    if (attempt < maxAttempts) {
      sleepMs(attempt * 2_000);
    }
  }
  throw new Error(`Failed to sign ${filePath} after ${maxAttempts} attempts: ${lastError}`);
}

/**
 * Sign `filePath` (and any unsigned sibling helper executables when `filePath`
 * is the main binary), or skip cleanly on local builds without Azure credentials.
 *
 * @param {{
 *   filePath: string,
 *   env?: NodeJS.ProcessEnv,
 *   repoRoot?: string,
 *   signtool?: string,
 *   runFn?: (cmd: string, args: string[]) => { status: number | null, stdout?: string, stderr?: string, error?: Error },
 *   existsFn?: (p: string) => boolean,
 *   readFileFn?: (p: string) => string,
 *   maxAttempts?: number,
 *   sleepMs?: (ms: number) => void,
 * }} options
 * @returns {{ skipped: boolean, signed: string[] }}
 */
export function signTarget({
  filePath,
  env = process.env,
  repoRoot = REPO_ROOT,
  signtool,
  runFn = (cmd, args) => spawnSync(cmd, args, { encoding: "utf8", timeout: 180_000 }),
  existsFn = existsSync,
  readFileFn = (p) => readFileSync(p, "utf8"),
  maxAttempts = 3,
  sleepMs,
}) {
  if (!filePath || filePath.trim() === "") {
    throw new Error("windows-sign requires a target file path");
  }
  if (!isAzureSigningConfigured(env)) {
    if (isWindowsSigningRequired(env)) {
      throw new Error(
        "WAYLODE_REQUIRE_WINDOWS_SIGNING=1 but AZURE_SIGNING_DLIB and AZURE_SIGNING_METADATA are not configured",
      );
    }
    console.info(`[waylode-windows-sign] Azure Trusted Signing not configured; skipping signing for ${filePath}`);
    return { skipped: true, signed: [] };
  }

  const dlibPath = /** @type {string} */ (env.AZURE_SIGNING_DLIB).trim();
  const metadataPath = /** @type {string} */ (env.AZURE_SIGNING_METADATA).trim();
  if (!existsFn(dlibPath)) {
    throw new Error(`AZURE_SIGNING_DLIB does not exist: ${dlibPath}`);
  }
  if (!existsFn(metadataPath)) {
    throw new Error(`AZURE_SIGNING_METADATA does not exist: ${metadataPath}`);
  }

  const resolvedSigntool = signtool ?? findSigntool({ env, existsFn });
  const timestampUrl = env.AZURE_SIGNING_TIMESTAMP_URL?.trim() || DEFAULT_TIMESTAMP_URL;

  /** @type {string[]} */
  const signed = [];
  const helpers = siblingHelperExecutables({ targetPath: filePath, repoRoot, existsFn, readFileFn });
  for (const helperPath of helpers) {
    if (isAlreadySigned(resolvedSigntool, helperPath, runFn)) continue;
    const args = buildSigntoolSignArgs({ filePath: helperPath, dlibPath, metadataPath, timestampUrl });
    signFileWithRetry({ filePath: helperPath, signtool: resolvedSigntool, args, runFn, maxAttempts, sleepMs });
    signed.push(helperPath);
  }

  const args = buildSigntoolSignArgs({ filePath, dlibPath, metadataPath, timestampUrl });
  signFileWithRetry({ filePath, signtool: resolvedSigntool, args, runFn, maxAttempts, sleepMs });
  signed.push(filePath);
  return { skipped: false, signed };
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  const [filePath] = argv;
  if (!filePath || filePath === "--help" || filePath === "-h") {
    console.log("Usage: node scripts/windows-sign.mjs <file-to-sign>");
    return filePath ? 0 : 2;
  }
  try {
    signTarget({ filePath });
    return 0;
  } catch (err) {
    console.error(`windows-sign: ${err instanceof Error ? err.message : String(err)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
