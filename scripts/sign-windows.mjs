#!/usr/bin/env node
/**
 * Tauri Windows Authenticode signing hook (`bundle.windows.signCommand`).
 *
 * Invoked by `tauri build` / `tauri bundle` for every Windows executable and
 * installer (`waylode.exe`, `*-setup.exe`, `*.msi`) with the target file path
 * as argv[2].
 *
 * Signing modes:
 * - `WINDOWS_SIGN_PFX_BASE64`: decodes a base64 PKCS#12 certificate to a
 *   private temporary file and signs via `signtool.exe` with SHA-256 + RFC 3161
 *   timestamping (`WINDOWS_SIGN_TIMESTAMP_URL`, default DigiCert).
 * - `WINDOWS_SIGN_THUMBPRINT`: signs via `signtool.exe` using a certificate
 *   installed in the Windows certificate store (e.g. HSM / Azure Trusted Signing).
 * - Neither set: skips signing cleanly for unsigned local/nightly builds unless
 *   `WINDOWS_SIGN_REQUIRED=true` is set, in which case it fails closed.
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_TIMESTAMP_URL = "http://timestamp.digicert.com";

/**
 * Builds the `signtool.exe` argument vector for `targetPath`, or returns `null`
 * when no Authenticode credentials are configured and signing is not required.
 *
 * @param {string} targetPath
 * @param {NodeJS.ProcessEnv} [env]
 * @param {{ pfxPath?: string }} [opts]
 * @returns {{ mode: "pfx" | "thumbprint" | "skip", args: string[] }}
 */
export function buildSigntoolPlan(targetPath, env = process.env, opts = {}) {
  if (typeof targetPath !== "string" || targetPath.trim() === "") {
    throw new Error("sign-windows requires a target file path");
  }
  const timestampUrl = (env.WINDOWS_SIGN_TIMESTAMP_URL || DEFAULT_TIMESTAMP_URL).trim();
  const pfxB64 = (env.WINDOWS_SIGN_PFX_BASE64 || "").trim();
  const thumbprint = (env.WINDOWS_SIGN_THUMBPRINT || "").trim();
  const required = (env.WINDOWS_SIGN_REQUIRED || "").trim().toLowerCase() === "true";

  if (pfxB64 !== "") {
    const pfxPath = opts.pfxPath;
    if (!pfxPath) throw new Error("pfxPath is required when WINDOWS_SIGN_PFX_BASE64 is set");
    const args = ["sign", "/fd", "SHA256", "/tr", timestampUrl, "/td", "SHA256", "/f", pfxPath];
    const password = env.WINDOWS_SIGN_PFX_PASSWORD;
    if (typeof password === "string" && password !== "") {
      args.push("/p", password);
    }
    args.push(targetPath);
    return { mode: "pfx", args };
  }

  if (thumbprint !== "") {
    const args = [
      "sign",
      "/fd",
      "SHA256",
      "/tr",
      timestampUrl,
      "/td",
      "SHA256",
      "/sha1",
      thumbprint,
      targetPath,
    ];
    return { mode: "thumbprint", args };
  }

  if (required) {
    throw new Error(
      "WINDOWS_SIGN_REQUIRED=true but neither WINDOWS_SIGN_PFX_BASE64 nor WINDOWS_SIGN_THUMBPRINT is set",
    );
  }
  return { mode: "skip", args: [] };
}

/**
 * Runs Authenticode signing for `targetPath`.
 *
 * @param {string} targetPath
 * @param {NodeJS.ProcessEnv} [env]
 */
export function signWindowsBinary(targetPath, env = process.env) {
  const pfxB64 = (env.WINDOWS_SIGN_PFX_BASE64 || "").trim();
  let tempDir = null;
  let pfxPath;
  try {
    if (pfxB64 !== "") {
      tempDir = mkdtempSync(path.join(tmpdir(), "waylode-win-sign-"));
      pfxPath = path.join(tempDir, "cert.pfx");
      writeFileSync(pfxPath, Buffer.from(pfxB64, "base64"), { mode: 0o600 });
    }
    const plan = buildSigntoolPlan(targetPath, env, { pfxPath });
    if (plan.mode === "skip") {
      console.log(`sign-windows: no Authenticode credentials configured; skipping ${path.basename(targetPath)}`);
      return;
    }
    const signtool = (env.SIGNTOOL_PATH || "signtool.exe").trim();
    const res = spawnSync(signtool, plan.args, { stdio: "inherit" });
    if (res.error) {
      throw new Error(`failed to execute ${signtool}: ${res.error.message}`);
    }
    if (res.status !== 0) {
      throw new Error(`${signtool} exited with status ${res.status} while signing ${path.basename(targetPath)}`);
    }
  } finally {
    if (tempDir) {
      rmSync(tempDir, { recursive: true, force: true });
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const target = process.argv[2];
  try {
    signWindowsBinary(target);
  } catch (err) {
    console.error(`sign-windows: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
