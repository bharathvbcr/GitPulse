#!/usr/bin/env node
/**
 * Windows Authenticode signing wrapper invoked by Tauri's `bundle.windows.signCommand`
 * and by the isolated `windows-bundle` release job for helper executables.
 *
 * Local developer builds without cloud HSM credentials succeed as a no-op so
 * `bun tauri build` keeps working offline. Inside CI / `windows-bundle`
 * (`WAYLODE_WINDOWS_SIGN=1` or `CI` with HSM env vars), this script fails closed
 * when credentials or tools are missing and signs the target with RFC 3161
 * SHA-256 timestamping through the synced cloud HSM certificate (DigiCert
 * KeyLocker KSP + `signtool.exe`).
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

export const DEFAULT_TIMESTAMP_URL = "http://timestamp.digicert.com";

const SHA1_THUMBPRINT_RE = /^[0-9a-fA-F]{40}$/;

/**
 * Resolve whether to skip (local dev without credentials) or sign (CI / HSM configured).
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {{ mode: "skip", reason: string } | { mode: "sign", certSha1: string, timestampUrl: string, signtoolPath: string }}
 */
export function resolveSignConfig(env) {
  const required = env.WAYLODE_WINDOWS_SIGN === "1";
  const certSha1 = (env.WINDOWS_HSM_CERT_SHA1 ?? "").trim();
  const hasAnyHsmVar = Boolean(
    certSha1 ||
      (env.SM_HOST ?? "").trim() ||
      (env.SM_API_KEY ?? "").trim() ||
      (env.SM_CLIENT_CERT_FILE ?? "").trim(),
  );

  if (!required && !hasAnyHsmVar) {
    return {
      mode: "skip",
      reason: "no Windows cloud HSM signing configuration present; skipping Authenticode signing for local build",
    };
  }

  /** @type {string[]} */
  const missing = [];
  if (!certSha1) missing.push("WINDOWS_HSM_CERT_SHA1");
  if (!(env.SM_HOST ?? "").trim()) missing.push("SM_HOST");
  if (!(env.SM_API_KEY ?? "").trim()) missing.push("SM_API_KEY");
  if (!(env.SM_CLIENT_CERT_FILE ?? "").trim()) missing.push("SM_CLIENT_CERT_FILE");
  if (!(env.SM_CLIENT_CERT_PASSWORD ?? "").trim()) missing.push("SM_CLIENT_CERT_PASSWORD");
  if (missing.length > 0) {
    throw new Error(`Windows cloud HSM signing requires: ${missing.join(", ")}`);
  }

  if (!SHA1_THUMBPRINT_RE.test(certSha1)) {
    throw new Error("WINDOWS_HSM_CERT_SHA1 must be a 40-character hexadecimal SHA-1 thumbprint");
  }

  const timestampUrl = (env.WINDOWS_TIMESTAMP_URL ?? DEFAULT_TIMESTAMP_URL).trim();
  if (!/^https?:\/\/\S+$/.test(timestampUrl)) {
    throw new Error(`WINDOWS_TIMESTAMP_URL must be an http(s) URL, got ${JSON.stringify(timestampUrl)}`);
  }

  const signtoolPath = (env.SIGNTOOL_PATH ?? "signtool.exe").trim() || "signtool.exe";
  return { mode: "sign", certSha1, timestampUrl, signtoolPath };
}

/**
 * Build the `signtool.exe sign` argument list using SHA-256 digest and RFC 3161 timestamping.
 *
 * @param {{ filePath: string, certSha1: string, timestampUrl?: string }} input
 * @returns {string[]}
 */
export function buildSigntoolArgs({ filePath, certSha1, timestampUrl = DEFAULT_TIMESTAMP_URL }) {
  return ["sign", "/v", "/fd", "sha256", "/tr", timestampUrl, "/td", "sha256", "/sha1", certSha1, filePath];
}

/**
 * Sign a single Windows executable or installer file.
 *
 * @param {string} filePath
 * @param {{ env?: NodeJS.ProcessEnv, spawn?: typeof spawnSync, exists?: (p: string) => boolean }} [options]
 * @returns {{ skipped: boolean, filePath: string, message: string }}
 */
export function signWindowsFile(filePath, { env = process.env, spawn = spawnSync, exists = existsSync } = {}) {
  if (!filePath || filePath.trim() === "") {
    throw new Error("target file path is required");
  }
  const config = resolveSignConfig(env);
  if (config.mode === "skip") {
    return { skipped: true, filePath, message: `[waylode-win-sign] ${config.reason}` };
  }
  if (!exists(filePath)) {
    throw new Error(`cannot sign missing file: ${filePath}`);
  }
  const args = buildSigntoolArgs({
    filePath,
    certSha1: config.certSha1,
    timestampUrl: config.timestampUrl,
  });
  const result = spawn(config.signtoolPath, args, { encoding: "utf8", env });
  if (result.error) {
    throw new Error(`failed to invoke ${config.signtoolPath}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = [result.stdout, result.stderr].filter(Boolean).join("\n").trim();
    throw new Error(`${config.signtoolPath} exited ${result.status} while signing ${filePath}${detail ? `:\n${detail}` : ""}`);
  }
  return { skipped: false, filePath, message: `[waylode-win-sign] signed ${filePath}` };
}

export function usage() {
  return formatUsage({
    name: "windows-sign",
    summary: "Sign a Windows binary or installer with RFC 3161 timestamping via cloud HSM (no-op in local dev without HSM env).",
    flags: [
      { flag: "<file>", description: "path to .exe or .msi to sign (passed as %1 by bundle.windows.signCommand)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 signed (or skipped in local dev) · 1 signing error · 2 bad arguments",
  });
}

/**
 * @param {string[]} [argv]
 * @param {{ env?: NodeJS.ProcessEnv, spawn?: typeof spawnSync, exists?: (p: string) => boolean }} [options]
 */
export function main(argv = process.argv.slice(2), options = {}) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  if (argv.length !== 1 || argv[0].startsWith("-")) {
    console.error("windows-sign: expected a single target file path (use --help for usage)");
    return 2;
  }
  try {
    const result = signWindowsFile(argv[0], options);
    console.info(result.message);
    return 0;
  } catch (error) {
    console.error(`windows-sign: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
