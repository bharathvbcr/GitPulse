// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync } from "node:fs";
import path from "node:path";

const TARGET_TRIPLE_RE = /^[A-Za-z0-9][A-Za-z0-9_-]*$/;

/**
 * Inspect `tauri` CLI arguments to determine whether a release desktop build is
 * being invoked and therefore needs `waylode-rustc` staged under
 * `src-tauri/binaries/waylode-rustc-<triple>[.exe]` for Tauri's `externalBin`.
 *
 * Skips `tauri dev`, `tauri bundle` (where `macos-bundle` already stitches a
 * universal Mach-O binary via `lipo`), `--debug` builds, and the synthetic
 * `universal-apple-darwin` pseudo-target.
 *
 * @param {readonly string[]} args
 * @returns {{ shouldStage: boolean, explicitTarget: string | null }}
 */
export function parseTauriBuildTarget(args) {
  if (!Array.isArray(args) || args[0] !== "build") {
    return { shouldStage: false, explicitTarget: null };
  }

  const sepIdx = args.indexOf("--");
  const tauriArgs = sepIdx === -1 ? args.slice(1) : args.slice(1, sepIdx);
  if (tauriArgs.includes("--debug") || tauriArgs.includes("-d")) {
    return { shouldStage: false, explicitTarget: null };
  }

  let explicitTarget = null;
  for (let i = 0; i < tauriArgs.length; i += 1) {
    const arg = tauriArgs[i];
    if (arg === "--target" || arg === "-t") {
      explicitTarget = tauriArgs[i + 1] ?? null;
      i += 1;
    } else if (arg.startsWith("--target=")) {
      explicitTarget = arg.slice("--target=".length) || null;
    }
  }

  if (explicitTarget === "universal-apple-darwin") {
    return { shouldStage: false, explicitTarget };
  }

  return { shouldStage: true, explicitTarget };
}

/**
 * Resolve the active Rust host target triple from `rustc -vV`.
 */
export function resolveHostTargetTriple(execFileSyncFn = execFileSync, env = process.env) {
  const output = execFileSyncFn("rustc", ["-vV"], { encoding: "utf8", env });
  const match = /^host:\s*([A-Za-z0-9._-]+)\s*$/m.exec(output);
  if (!match) {
    throw new Error("Could not determine rustc host target triple from `rustc -vV`");
  }
  return match[1];
}

/**
 * Build `waylode-rustc` from `crates/waylode-worktree` (headlessly, without
 * GUI features) and stage it at `src-tauri/binaries/waylode-rustc-<triple>[.exe]`
 * before `tauri build` bundles the desktop application.
 *
 * @param {{ repoRoot: string, args: readonly string[], env?: NodeJS.ProcessEnv, execFileSyncFn?: typeof execFileSync }} options
 * @returns {{ triple: string, builtPath: string, destPath: string } | null}
 */
export function stageWaylodeRustcSidecar({
  repoRoot,
  args,
  env = process.env,
  execFileSyncFn = execFileSync,
}) {
  const { shouldStage, explicitTarget } = parseTauriBuildTarget(args);
  if (!shouldStage) return null;

  const triple = explicitTarget ?? resolveHostTargetTriple(execFileSyncFn, env);
  if (!TARGET_TRIPLE_RE.test(triple)) {
    throw new Error(`Invalid Rust target triple: ${triple}`);
  }

  const exe = triple.includes("-windows-") ? ".exe" : "";
  const cargoArgs = [
    "build",
    "--manifest-path",
    path.join(repoRoot, "crates", "waylode-worktree", "Cargo.toml"),
    "--release",
    "--locked",
    "--no-default-features",
  ];
  if (explicitTarget) {
    cargoArgs.push("--target", explicitTarget);
  }
  cargoArgs.push("--bin", "waylode-rustc");

  execFileSyncFn("cargo", cargoArgs, {
    cwd: repoRoot,
    env,
    stdio: "inherit",
  });

  const targetBase = env.CARGO_TARGET_DIR
    ? path.resolve(repoRoot, env.CARGO_TARGET_DIR)
    : path.join(repoRoot, "crates", "waylode-worktree", "target");
  const builtPath = explicitTarget
    ? path.join(targetBase, explicitTarget, "release", `waylode-rustc${exe}`)
    : path.join(targetBase, "release", `waylode-rustc${exe}`);

  const destDir = path.join(repoRoot, "src-tauri", "binaries");
  const destPath = path.join(destDir, `waylode-rustc-${triple}${exe}`);
  mkdirSync(destDir, { recursive: true });
  copyFileSync(builtPath, destPath);
  if (!exe) {
    chmodSync(destPath, 0o755);
  }

  return { triple, builtPath, destPath };
}
