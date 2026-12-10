#!/usr/bin/env node
/**
 * Compile and stage schema-matched DevCouncil (`devmap`, `dcstore`, `dcverify`,
 * `dcgrep`) and Manvi (`manvi` on macOS/Linux) binaries into `src-tauri/binaries/`
 * for Tauri `bundle.externalBin` packaging.
 *
 * Pinning: reads `PUBLIC_DEVMAP_REV` and `MANVI_GO_REV` from
 * `src-tauri/src/tool_install/mod.rs` unless overridden via `DEVMAP_REV` /
 * `MANVI_REV`, so the bundled sidecars always match the schema versions Waylode
 * is qualified against.
 */
import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const TOOL_INSTALL_RS = path.join(REPO_ROOT, "src-tauri", "src", "tool_install", "mod.rs");

export const PUBLIC_DEVCOUNCIL_GIT = "https://github.com/bharathvbcr/DevCouncil.git";
export const PUBLIC_MANVI_GIT = "https://github.com/bharathvbcr/Manvi.git";

/** @type {readonly { id: string, pkg: string, bin: string }[]} */
export const DEVCOUNCIL_SIDECARS = Object.freeze([
  { id: "devmap", pkg: "devmap-cli", bin: "devmap" },
  { id: "dcstore", pkg: "dc-store", bin: "dcstore" },
  { id: "dcverify", pkg: "dc-verify", bin: "dcverify" },
  { id: "dcgrep", pkg: "dc-grep", bin: "dcgrep" },
]);

/**
 * @param {string} target
 * @returns {boolean}
 */
export function isWindowsTarget(target) {
  return target.includes("windows");
}

/**
 * @param {string} target
 * @returns {string}
 */
export function targetExeSuffix(target) {
  return isWindowsTarget(target) ? ".exe" : "";
}

/**
 * Sidecars bundled for a given Rust target triple.
 * Manvi is Unix-only (macOS & Linux) because it uses `syscall.O_NOFOLLOW`.
 *
 * @param {string} target
 * @returns {string[]}
 */
export function sidecarNamesForTarget(target) {
  const names = DEVCOUNCIL_SIDECARS.map((spec) => spec.id);
  if (!isWindowsTarget(target)) {
    names.push("manvi");
  }
  return names;
}

/**
 * Tauri `externalBin` filename for `name` and `target`.
 *
 * @param {string} name
 * @param {string} target
 * @returns {string}
 */
export function sidecarOutputName(name, target) {
  return `${name}-${target}${targetExeSuffix(target)}`;
}

/**
 * Map a Unix Rust target triple to Go cross-compile env vars.
 *
 * @param {string} target
 * @returns {{ GOOS: string, GOARCH: string, CGO_ENABLED: string }}
 */
export function goEnvForTarget(target) {
  switch (target) {
    case "aarch64-apple-darwin":
      return { GOOS: "darwin", GOARCH: "arm64", CGO_ENABLED: "0" };
    case "x86_64-apple-darwin":
      return { GOOS: "darwin", GOARCH: "amd64", CGO_ENABLED: "0" };
    case "x86_64-unknown-linux-gnu":
      return { GOOS: "linux", GOARCH: "amd64", CGO_ENABLED: "0" };
    case "aarch64-unknown-linux-gnu":
      return { GOOS: "linux", GOARCH: "arm64", CGO_ENABLED: "0" };
    default:
      throw new Error(`Unsupported Go target triple for manvi: ${target}`);
  }
}

/**
 * Release profile env vars bounding compressed sidecar size via thin LTO and
 * stripped debug symbols.
 *
 * @param {NodeJS.ProcessEnv} [baseEnv]
 * @returns {NodeJS.ProcessEnv}
 */
export function rustReleaseEnv(baseEnv = process.env) {
  return {
    ...baseEnv,
    CARGO_PROFILE_RELEASE_LTO: "thin",
    CARGO_PROFILE_RELEASE_STRIP: "symbols",
    CARGO_PROFILE_RELEASE_OPT_LEVEL: "s",
  };
}

/**
 * Go build arguments producing a stripped, reproducible `manvi` binary.
 *
 * @param {string} outPath
 * @returns {string[]}
 */
export function manviGoBuildArgs(outPath) {
  return ["build", "-trimpath", "-ldflags=-s -w", "-o", outPath, "./cmd/manvi"];
}

/**
 * Read pinned DevCouncil and Manvi commit SHAs from `tool_install/mod.rs`.
 *
 * @param {string} [source]
 * @returns {{ devmapRev: string, manviRev: string }}
 */
export function readPinnedRevs(source = readFileSync(TOOL_INSTALL_RS, "utf8")) {
  const devmapMatch = source.match(/pub const PUBLIC_DEVMAP_REV:\s*&str\s*=\s*"([0-9a-f]{40})"/);
  const manviMatch = source.match(/pub const MANVI_GO_REV:\s*&str\s*=\s*"([0-9a-f]{40})"/);
  if (!devmapMatch || !manviMatch) {
    throw new Error("Could not read PUBLIC_DEVMAP_REV and MANVI_GO_REV from tool_install/mod.rs");
  }
  return { devmapRev: devmapMatch[1], manviRev: manviMatch[1] };
}

/**
 * @param {string} filePath
 * @returns {boolean}
 */
function isNonEmptyFile(filePath) {
  try {
    const st = statSync(filePath);
    return st.isFile() && st.size > 0;
  } catch {
    return false;
  }
}

/**
 * @param {string} repoUrl
 * @param {string} rev
 * @param {string} destDir
 */
function fetchAtRev(repoUrl, rev, destDir) {
  mkdirSync(destDir, { recursive: true });
  execFileSync("git", ["init", "-q"], { cwd: destDir, stdio: "inherit" });
  execFileSync("git", ["remote", "add", "origin", repoUrl], { cwd: destDir, stdio: "inherit" });
  execFileSync("git", ["fetch", "--depth", "1", "origin", rev], { cwd: destDir, stdio: "inherit" });
  execFileSync("git", ["checkout", "-q", "--detach", "FETCH_HEAD"], { cwd: destDir, stdio: "inherit" });
}

/**
 * @param {string[]} argv
 */
function parseArgs(argv) {
  /** @type {{ target: string | null, outDir: string, cacheDir: string, dryRun: boolean }} */
  const opts = {
    target: null,
    outDir: path.join(REPO_ROOT, "src-tauri", "binaries"),
    cacheDir: process.env.WAYLODE_SIDECAR_CACHE_DIR || path.join(os.homedir(), ".cache", "waylode-sidecars"),
    dryRun: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--target" && argv[i + 1]) opts.target = argv[++i];
    else if (arg === "--out-dir" && argv[i + 1]) opts.outDir = path.resolve(argv[++i]);
    else if (arg === "--cache-dir" && argv[i + 1]) opts.cacheDir = path.resolve(argv[++i]);
    else if (arg === "--dry-run") opts.dryRun = true;
    else throw new Error(`Unknown argument: ${arg}`);
  }
  if (!opts.target) {
    throw new Error("Missing required --target <triple> argument");
  }
  return {
    target: opts.target,
    outDir: opts.outDir,
    cacheDir: opts.cacheDir,
    dryRun: opts.dryRun,
  };
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const pinned = readPinnedRevs();
  const devmapRev = process.env.DEVMAP_REV || pinned.devmapRev;
  const manviRev = process.env.MANVI_REV || pinned.manviRev;
  const expectedNames = sidecarNamesForTarget(opts.target);
  const suffix = targetExeSuffix(opts.target);
  const cacheBucket = path.join(opts.cacheDir, `${opts.target}-${devmapRev.slice(0, 12)}-${manviRev.slice(0, 12)}`);

  if (opts.dryRun) {
    console.log(JSON.stringify({
      target: opts.target,
      devmapRev,
      manviRev,
      outDir: opts.outDir,
      cacheBucket,
      outputs: expectedNames.map((name) => sidecarOutputName(name, opts.target)),
    }, null, 2));
    return;
  }

  mkdirSync(opts.outDir, { recursive: true });
  mkdirSync(cacheBucket, { recursive: true });

  const allCached = expectedNames.every((name) => isNonEmptyFile(path.join(cacheBucket, sidecarOutputName(name, opts.target))));
  if (allCached) {
    console.log(`[build-sidecars] Restoring ${expectedNames.length} cached sidecars for ${opts.target}`);
    for (const name of expectedNames) {
      const fileName = sidecarOutputName(name, opts.target);
      const dst = path.join(opts.outDir, fileName);
      copyFileSync(path.join(cacheBucket, fileName), dst);
      if (!isWindowsTarget(opts.target)) chmodSync(dst, 0o755);
    }
    return;
  }

  const workRoot = path.join(os.tmpdir(), `waylode-sidecars-${opts.target}-${Date.now()}`);
  mkdirSync(workRoot, { recursive: true });

  // 1. Build DevCouncil analysis suite (devmap, dcstore, dcverify, dcgrep)
  const devcouncilDir = path.join(workRoot, "DevCouncil");
  console.log(`[build-sidecars] Fetching DevCouncil@${devmapRev.slice(0, 12)} for ${opts.target}`);
  fetchAtRev(PUBLIC_DEVCOUNCIL_GIT, devmapRev, devcouncilDir);
  const rustDir = path.join(devcouncilDir, "rust");
  const cargoEnv = rustReleaseEnv(process.env);
  const cargoArgs = [
    "build",
    "--release",
    "--locked",
    "--target",
    opts.target,
    ...DEVCOUNCIL_SIDECARS.flatMap((spec) => ["-p", spec.pkg, "--bin", spec.bin]),
  ];
  console.log(`[build-sidecars] Running cargo ${cargoArgs.join(" ")}`);
  execFileSync("cargo", cargoArgs, { cwd: rustDir, env: cargoEnv, stdio: "inherit" });

  for (const spec of DEVCOUNCIL_SIDECARS) {
    const built = path.join(rustDir, "target", opts.target, "release", `${spec.bin}${suffix}`);
    if (!isNonEmptyFile(built)) {
      throw new Error(`Expected built DevCouncil binary missing or empty: ${built}`);
    }
    const outName = sidecarOutputName(spec.id, opts.target);
    const dst = path.join(opts.outDir, outName);
    copyFileSync(built, dst);
    copyFileSync(built, path.join(cacheBucket, outName));
    if (!isWindowsTarget(opts.target)) chmodSync(dst, 0o755);
    console.log(`[build-sidecars] Staged ${outName} (${statSync(dst).size} bytes)`);
  }

  // 2. Build Manvi on Unix targets (macOS & Linux)
  if (!isWindowsTarget(opts.target)) {
    const manviDir = path.join(workRoot, "Manvi");
    console.log(`[build-sidecars] Fetching Manvi@${manviRev.slice(0, 12)} for ${opts.target}`);
    fetchAtRev(PUBLIC_MANVI_GIT, manviRev, manviDir);
    const outName = sidecarOutputName("manvi", opts.target);
    const dst = path.join(opts.outDir, outName);
    const goEnv = { ...process.env, ...goEnvForTarget(opts.target) };
    const goArgs = manviGoBuildArgs(dst);
    console.log(`[build-sidecars] Running go ${goArgs.join(" ")}`);
    execFileSync("go", goArgs, { cwd: path.join(manviDir, "manvi"), env: goEnv, stdio: "inherit" });
    if (!isNonEmptyFile(dst)) {
      throw new Error(`Expected built manvi binary missing or empty: ${dst}`);
    }
    chmodSync(dst, 0o755);
    copyFileSync(dst, path.join(cacheBucket, outName));
    console.log(`[build-sidecars] Staged ${outName} (${statSync(dst).size} bytes)`);
  }

  for (const name of expectedNames) {
    const dst = path.join(opts.outDir, sidecarOutputName(name, opts.target));
    if (!existsSync(dst) || !isNonEmptyFile(dst)) {
      throw new Error(`Sidecar verification failed: ${dst}`);
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
