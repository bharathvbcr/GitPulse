/**
 * Shared locator for DevCouncil's compiled `dc-parity` binary.
 *
 * Resolution order:
 *   1. `DC_PARITY_BIN` environment variable (if set and present)
 *   2. `dc-parity` on `PATH`
 *   3. Built binary inside a sibling DevCouncil checkout (`rust/target/{release,debug}/dc-parity`)
 *   4. On-demand `cargo build -q -p dc-parity --bin dc-parity` in the sibling DevCouncil checkout
 */
import { spawnSync } from "node:child_process";
import { accessSync, constants, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { findSibling } from "./vendor-crates.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const EXE = process.platform === "win32" ? ".exe" : "";

/** @param {string} full */
function isExecutable(full) {
  try {
    accessSync(full, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * @param {string} name
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {string | null}
 */
function findOnPath(name, env = process.env) {
  const pathVal = env.PATH ?? env.Path ?? "";
  const candidates = process.platform === "win32" ? [`${name}.exe`, name] : [name];
  for (const dir of pathVal.split(path.delimiter)) {
    if (!dir) continue;
    for (const candidate of candidates) {
      const full = path.join(dir, candidate);
      if (isExecutable(full)) return full;
    }
  }
  return null;
}

/**
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {string | null}
 */
export function resolveDevCouncilRoot(env = process.env) {
  const override = env.WAYLODE_DEVCOUNCIL_ROOT ?? env.GITPULSE_DEVCOUNCIL_ROOT;
  const candidate = override ?? findSibling("DevCouncil", REPO_ROOT);
  return candidate && existsSync(candidate) ? candidate : null;
}

/**
 * Locates (or builds from sibling DevCouncil) the `dc-parity` binary.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {{ bin: string } | { error: string }}
 */
export function resolveDcParity(env = process.env) {
  if (env.DC_PARITY_BIN) {
    if (existsSync(env.DC_PARITY_BIN)) return { bin: env.DC_PARITY_BIN };
    return { error: `DC_PARITY_BIN does not exist: ${env.DC_PARITY_BIN}` };
  }

  const onPath = findOnPath("dc-parity", env);
  if (onPath) return { bin: onPath };

  const devcouncil = resolveDevCouncilRoot(env);
  if (devcouncil) {
    for (const profile of ["release", "debug"]) {
      const built = path.join(devcouncil, "rust", "target", profile, `dc-parity${EXE}`);
      if (isExecutable(built)) return { bin: built };
    }
    const crateManifest = path.join(devcouncil, "rust", "dc-parity", "Cargo.toml");
    if (existsSync(crateManifest)) {
      const cargo = findOnPath("cargo", env);
      if (cargo) {
        const build = spawnSync(cargo, ["build", "-q", "-p", "dc-parity", "--bin", "dc-parity"], {
          cwd: path.join(devcouncil, "rust"),
          encoding: "utf8",
          env,
          timeout: 180_000,
        });
        const built = path.join(devcouncil, "rust", "target", "debug", `dc-parity${EXE}`);
        if (build.status === 0 && isExecutable(built)) return { bin: built };
        return {
          error: `failed to build dc-parity from ${devcouncil}: ${(build.stderr || build.error?.message || "").trim()}`,
        };
      }
    }
  }

  return {
    error: "dc-parity binary not found on PATH and no built DevCouncil checkout found (set DC_PARITY_BIN or WAYLODE_DEVCOUNCIL_ROOT)",
  };
}
