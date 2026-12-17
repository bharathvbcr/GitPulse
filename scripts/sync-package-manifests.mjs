#!/usr/bin/env node
/**
 * Synchronize packaging manifests and install scripts with a verified
 * `Waylode_<version>_SHA256SUMS.txt` release manifest.
 *
 * Updates:
 *   - packaging/homebrew/waylode.rb (`version`, `sha256` for universal.dmg)
 *   - packaging/winget/vbcr.Waylode.installer.yaml (`PackageVersion`, `InstallerUrl`, `InstallerSha256` for x64 and arm64)
 *   - distribution/install.sh (`DEFAULT_VERSION`)
 *   - distribution/install.ps1 (`[string]$Version`)
 *
 * Validates the resulting files with `checkPackagingManifests` so drift from
 * `PLATFORM_INSTALLERS` in `scripts/check-release-assets.mjs` is rejected.
 *
 * Exit codes: 0 synced/valid · 1 drift or validation failure · 2 usage/internal error.
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { PLATFORM_INSTALLERS } from "./check-release-assets.mjs";
import {
  PACKAGING_MANIFESTS,
  checkPackagingManifests,
  parseReleaseVersion,
} from "./check-release-version.mjs";
import { parseChecksumsManifest } from "./release-state.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Rewrite `packaging/homebrew/waylode.rb` with `version` and `sha256Hex`.
 *
 * @param {string} source
 * @param {string} version
 * @param {string} sha256Hex
 * @returns {string}
 */
export function rewriteHomebrewCask(source, version, sha256Hex) {
  const lower = sha256Hex.toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(lower) || /^0{64}$/.test(lower)) {
    throw new Error(`Invalid Homebrew SHA-256 digest: ${sha256Hex}`);
  }
  let next = source.replace(/^(\s*version\s+)"[^"]*"/m, `$1"${version}"`);
  if (!/^\s*version\s+"[^"]*"/m.test(source)) {
    throw new Error("Homebrew cask has no version field");
  }
  if (/^\s*sha256\s+(?:"[^"]*"|:no_check)/m.test(next)) {
    next = next.replace(/^(\s*sha256\s+)(?:"[^"]*"|:no_check)/m, `$1"${lower}"`);
  } else {
    throw new Error("Homebrew cask has no sha256 field");
  }
  return next;
}

/**
 * Rewrite `packaging/winget/vbcr.Waylode.installer.yaml` with `version` and
 * real SHA-256 digests for `x64` and `arm64`.
 *
 * @param {string} source
 * @param {string} version
 * @param {{ x64: { asset: string, sha256: string }, arm64: { asset: string, sha256: string } }} installers
 * @returns {string}
 */
export function rewriteWingetManifest(source, version, installers) {
  for (const [arch, info] of Object.entries(installers)) {
    if (!/^[a-f0-9]{64}$/i.test(info.sha256) || /^0{64}$/.test(info.sha256)) {
      throw new Error(`Invalid Winget ${arch} SHA-256 digest: ${info.sha256}`);
    }
  }
  let next = source.replace(/^(PackageVersion:\s*)\S+/m, `$1${version}`);
  if (!/^PackageVersion:\s*\S+/m.test(source)) {
    throw new Error("Winget manifest has no PackageVersion field");
  }
  for (const [arch, info] of Object.entries(installers)) {
    const expectedUrl = `https://github.com/bharathvbcr/GitPulse/releases/download/v${version}/${info.asset}`;
    const upperSha = info.sha256.toUpperCase();
    const blockRe = new RegExp(
      `(Architecture:\\s*${arch}\\r?\\n\\s*InstallerUrl:\\s*)\\S+(\\r?\\n\\s*InstallerSha256:\\s*)\\S+`,
    );
    if (!blockRe.test(next)) {
      throw new Error(`Winget manifest is missing expected ${arch} installer block`);
    }
    next = next.replace(blockRe, `$1${expectedUrl}$2${upperSha}`);
  }
  return next;
}

/**
 * @param {string} source
 * @param {string} version
 */
export function rewriteInstallShVersion(source, version) {
  if (!/^DEFAULT_VERSION="[^"]*"/m.test(source)) {
    throw new Error("distribution/install.sh has no DEFAULT_VERSION assignment");
  }
  return source.replace(/^(DEFAULT_VERSION=)"[^"]*"/m, `$1"${version}"`);
}

/**
 * @param {string} source
 * @param {string} version
 */
export function rewriteInstallPs1Version(source, version) {
  if (!/\[string\]\$Version\s*=\s*"[^"]*"/m.test(source)) {
    throw new Error("distribution/install.ps1 has no [string]$Version default");
  }
  return source.replace(/(\[string\]\$Version\s*=\s*)"[^"]*"/m, `$1"${version}"`);
}

/**
 * Synchronize packaging manifests from a verified `Waylode_<version>_SHA256SUMS.txt`.
 *
 * @param {{ root: string, version: string, checksumsText: string, outDir?: string, checkOnly?: boolean }} options
 */
export function syncPackageManifests({ root, version, checksumsText, outDir, checkOnly = false }) {
  const normalizedVersion = version.startsWith("v") ? version.slice(1) : version;
  if (!parseReleaseVersion(normalizedVersion)) {
    throw new Error(`Invalid release version: ${JSON.stringify(version)}`);
  }

  const parsedSums = parseChecksumsManifest(checksumsText);
  const dmgName = PLATFORM_INSTALLERS["macos-latest"](normalizedVersion).find((name) => name.endsWith(".dmg"));
  const winX64Exe = PLATFORM_INSTALLERS["windows-latest"](normalizedVersion).find((name) => name.endsWith("-setup.exe"));
  const winArm64Exe = PLATFORM_INSTALLERS["windows-11-arm"](normalizedVersion).find((name) => name.endsWith("-setup.exe"));

  if (!dmgName || !winX64Exe || !winArm64Exe) {
    throw new Error("PLATFORM_INSTALLERS is missing expected macOS DMG or Windows setup.exe entries");
  }

  /** @param {string} name */
  const requireHex = (name) => {
    const digest = parsedSums.get(name);
    if (!digest) throw new Error(`SHA256SUMS manifest is missing digest for ${name}`);
    return digest.replace(/^sha256:/i, "");
  };

  const dmgSha = requireHex(dmgName);
  const winX64Sha = requireHex(winX64Exe);
  const winArm64Sha = requireHex(winArm64Exe);

  const homebrewFile = path.join(root, PACKAGING_MANIFESTS.homebrew);
  const wingetFile = path.join(root, PACKAGING_MANIFESTS.winget);
  const installShFile = path.join(root, PACKAGING_MANIFESTS.installSh);
  const installPs1File = path.join(root, PACKAGING_MANIFESTS.installPs1);

  for (const file of [homebrewFile, wingetFile, installShFile, installPs1File]) {
    if (!existsSync(file)) throw new Error(`Missing required packaging/distribution file: ${file}`);
  }

  const planned = [
    {
      rel: PACKAGING_MANIFESTS.homebrew,
      before: readFileSync(homebrewFile, "utf8"),
      after: rewriteHomebrewCask(readFileSync(homebrewFile, "utf8"), normalizedVersion, dmgSha),
    },
    {
      rel: PACKAGING_MANIFESTS.winget,
      before: readFileSync(wingetFile, "utf8"),
      after: rewriteWingetManifest(readFileSync(wingetFile, "utf8"), normalizedVersion, {
        x64: { asset: winX64Exe, sha256: winX64Sha },
        arm64: { asset: winArm64Exe, sha256: winArm64Sha },
      }),
    },
    {
      rel: PACKAGING_MANIFESTS.installSh,
      before: readFileSync(installShFile, "utf8"),
      after: rewriteInstallShVersion(readFileSync(installShFile, "utf8"), normalizedVersion),
    },
    {
      rel: PACKAGING_MANIFESTS.installPs1,
      before: readFileSync(installPs1File, "utf8"),
      after: rewriteInstallPs1Version(readFileSync(installPs1File, "utf8"), normalizedVersion),
    },
  ];

  const drift = planned.filter((entry) => entry.before !== entry.after).map((entry) => entry.rel);

  if (checkOnly) {
    const violations = checkPackagingManifests(normalizedVersion, root);
    if (drift.length > 0) {
      violations.push(`manifests differ from SHA256SUMS.txt: ${drift.join(", ")}`);
    }
    return { ok: violations.length === 0, version: normalizedVersion, updated: [], drift, violations };
  }

  const targetRoot = outDir ? path.resolve(outDir) : root;
  const updated = [];
  for (const entry of planned) {
    const dest = path.join(targetRoot, entry.rel);
    mkdirSync(path.dirname(dest), { recursive: true });
    writeFileSync(dest, entry.after, "utf8");
    if (entry.before !== entry.after || outDir) updated.push(entry.rel);
  }

  const violations = checkPackagingManifests(normalizedVersion, targetRoot);
  return { ok: violations.length === 0, version: normalizedVersion, updated, drift, violations };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  let root = REPO_ROOT;
  /** @type {string | undefined} */
  let version;
  /** @type {string | undefined} */
  let checksumsPath;
  /** @type {string | undefined} */
  let outDir;
  let checkOnly = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = (/** @type {string} */ flag) => {
      const val = argv[++i];
      if (val === undefined) throw new Error(`${flag} requires a value`);
      return val;
    };
    if (arg === "--root") root = path.resolve(next(arg));
    else if (arg === "--version") version = next(arg);
    else if (arg === "--checksums") checksumsPath = path.resolve(next(arg));
    else if (arg === "--out-dir") outDir = path.resolve(next(arg));
    else if (arg === "--check") checkOnly = true;
    else throw new Error(`unknown argument: ${arg}`);
  }

  if (!version) throw new Error("--version is required");
  if (!checksumsPath) throw new Error("--checksums is required");
  return { root, version, checksumsPath, outDir, checkOnly };
}

export function usage() {
  return formatUsage({
    name: "sync-package-manifests",
    summary: "Sync Homebrew, Winget, and install scripts from a verified Waylode_<version>_SHA256SUMS.txt manifest.",
    flags: [
      { flag: "--version <ver>", description: "release version (with or without leading v)" },
      { flag: "--checksums <path>", description: "path to Waylode_<version>_SHA256SUMS.txt" },
      { flag: "--root <dir>", description: "repository root (defaults to current repo)" },
      { flag: "--out-dir <dir>", description: "write synced manifests to a separate directory instead of modifying --root" },
      { flag: "--check", description: "verify manifests already match --checksums without writing" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 synced/valid · 1 drift or validation failure · 2 usage/internal error",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  try {
    const args = parseArgs(argv);
    const checksumsText = readFileSync(args.checksumsPath, "utf8");
    const result = syncPackageManifests({
      root: args.root,
      version: args.version,
      checksumsText,
      outDir: args.outDir,
      checkOnly: args.checkOnly,
    });
    if (!result.ok) {
      for (const v of result.violations) console.error(`FAIL: ${v}`);
      return 1;
    }
    console.log(
      args.checkOnly
        ? `OK: packaging manifests match ${result.version} SHA256SUMS.`
        : `OK: synced ${result.updated.length} packaging manifests for ${result.version}.`,
    );
    return 0;
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
