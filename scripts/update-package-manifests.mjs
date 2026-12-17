#!/usr/bin/env node
/**
 * Updates Winget (`packaging/winget/vbcr.Waylode*.yaml`) and Homebrew
 * (`packaging/homebrew/waylode.rb`) manifests with real SHA-256 digests parsed
 * from a published release's `Waylode_<version>_SHA256SUMS.txt`.
 *
 * Refuses missing digests or all-zero placeholder hashes so a manifest with
 * unverified or placeholder digests is never emitted.
 *
 * Exit codes: 0 manifests updated · 1 missing/invalid digest · 2 bad arguments.
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { appVersion } from "./app-version.mjs";
import { parseReleaseVersion } from "./check-release-version.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_REPO = "bharathvbcr/GitPulse";
const ZERO_SHA256 = "0".repeat(64);
const SHA256_RE = /^[0-9a-fA-F]{64}$/;

/**
 * Parses a canonical `SHA256SUMS.txt` (`<64-hex>  <filename>`) into a map of
 * asset filename to lowercase 64-char hex SHA-256 digest.
 *
 * @param {string} text
 * @returns {Map<string, string>}
 */
export function parseSha256Sums(text) {
  /** @type {Map<string, string>} */
  const map = new Map();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (line === "" || line.startsWith("#")) continue;
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
    if (!match) throw new Error(`malformed SHA256SUMS line: ${JSON.stringify(rawLine)}`);
    const digest = match[1].toLowerCase();
    const name = path.basename(match[2].trim());
    if (digest === ZERO_SHA256) throw new Error(`refusing all-zero placeholder SHA-256 for ${name}`);
    if (map.has(name)) throw new Error(`duplicate SHA256SUMS entry for ${name}`);
    map.set(name, digest);
  }
  if (map.size === 0) throw new Error("SHA256SUMS file contains no digests");
  return map;
}

/**
 * Validates that a SHA-256 digest is 64 hex chars and not an all-zero placeholder.
 *
 * @param {string | undefined} digest
 * @param {string} assetName
 * @returns {string}
 */
function requireDigest(digest, assetName) {
  if (typeof digest !== "string" || !SHA256_RE.test(digest)) {
    throw new Error(`missing or malformed SHA-256 digest for ${assetName}`);
  }
  const lower = digest.toLowerCase();
  if (lower === ZERO_SHA256) {
    throw new Error(`refusing all-zero placeholder SHA-256 for ${assetName}`);
  }
  return lower;
}

/**
 * Renders `packaging/winget/vbcr.Waylode.installer.yaml` with machine-wide NSIS
 * support and real x64 + arm64 SHA-256 digests.
 *
 * @param {{ version: string, releaseDate: string, x64Sha256: string, arm64Sha256: string, repo?: string }} input
 * @returns {string}
 */
export function renderWingetInstallerYaml({ version, releaseDate, x64Sha256, arm64Sha256, repo = DEFAULT_REPO }) {
  const x64 = requireDigest(x64Sha256, `Waylode_${version}_x64-setup.exe`).toUpperCase();
  const arm64 = requireDigest(arm64Sha256, `Waylode_${version}_arm64-setup.exe`).toUpperCase();
  return [
    "# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.9.0.schema.json",
    "PackageIdentifier: vbcr.Waylode",
    `PackageVersion: ${version}`,
    "Platform:",
    "  - Windows.Desktop",
    "MinimumOSVersion: 10.0.19041.0",
    "InstallerType: nullsoft",
    "Scope: machine",
    "InstallModes:",
    "  - interactive",
    "  - silent",
    "  - silentWithProgress",
    "InstallerSwitches:",
    "  Silent: /S /ALLUSERS",
    "  SilentWithProgress: /S /ALLUSERS",
    "UpgradeBehavior: install",
    "Protocols:",
    "  - waylode",
    "  - gitpulse",
    `ReleaseDate: ${releaseDate}`,
    "Installers:",
    "  - Architecture: x64",
    `    InstallerUrl: https://github.com/${repo}/releases/download/v${version}/Waylode_${version}_x64-setup.exe`,
    `    InstallerSha256: ${x64}`,
    "  - Architecture: arm64",
    `    InstallerUrl: https://github.com/${repo}/releases/download/v${version}/Waylode_${version}_arm64-setup.exe`,
    `    InstallerSha256: ${arm64}`,
    "ManifestType: installer",
    "ManifestVersion: 1.9.0",
    "",
  ].join("\n");
}

/**
 * Renders `packaging/winget/vbcr.Waylode.yaml`.
 *
 * @param {{ version: string }} input
 * @returns {string}
 */
export function renderWingetVersionYaml({ version }) {
  return [
    "# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.9.0.schema.json",
    "PackageIdentifier: vbcr.Waylode",
    `PackageVersion: ${version}`,
    "DefaultLocale: en-US",
    "ManifestType: version",
    "ManifestVersion: 1.9.0",
    "",
  ].join("\n");
}

/**
 * Updates `PackageVersion` and `ReleaseNotesUrl` in `vbcr.Waylode.locale.en-US.yaml`.
 *
 * @param {{ version: string, existingContent: string, repo?: string }} input
 * @returns {string}
 */
export function renderWingetLocaleYaml({ version, existingContent, repo = DEFAULT_REPO }) {
  return existingContent
    .replace(/^PackageVersion:\s*.+$/m, `PackageVersion: ${version}`)
    .replace(/^ReleaseNotesUrl:\s*.+$/m, `ReleaseNotesUrl: https://github.com/${repo}/releases/tag/v${version}`);
}

/**
 * Renders `packaging/homebrew/waylode.rb` for the universal macOS DMG with a
 * real SHA-256 digest (never `:no_check`).
 *
 * @param {{ version: string, dmgSha256: string, repo?: string }} input
 * @returns {string}
 */
export function renderHomebrewCask({ version, dmgSha256, repo = DEFAULT_REPO }) {
  const sha = requireDigest(dmgSha256, `Waylode_${version}_universal.dmg`);
  return [
    'cask "waylode" do',
    `  version "${version}"`,
    `  sha256 "${sha}"`,
    "",
    `  url "https://github.com/${repo}/releases/download/v#{version}/Waylode_#{version}_universal.dmg",`,
    `      verified: "github.com/${repo}/"`,
    '  name "Waylode"',
    '  desc "Local-first command centre for agentic coding, worktrees, and native Git"',
    `  homepage "https://github.com/${repo}"`,
    "",
    "  livecheck do",
    "    url :url",
    "    strategy :github_latest",
    "  end",
    "",
    '  depends_on macos: ">= :sonoma"',
    "",
    '  app "Waylode.app"',
    '  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-mcp"',
    '  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-hook"',
    '  binary "#{appdir}/Waylode.app/Contents/MacOS/waylode-ptyd"',
    "",
    "  zap trash: [",
    '    "~/.config/waylode",',
    '    "~/Library/Application Support/dev.vbcr.waylode",',
    '    "~/Library/Caches/dev.vbcr.waylode",',
    '    "~/Library/Preferences/dev.vbcr.waylode.plist",',
    '    "~/Library/Saved Application State/dev.vbcr.waylode.savedState",',
    "  ]",
    "end",
    "",
  ].join("\n");
}

/**
 * Updates all Winget and Homebrew manifests in `repoDir` from `checksumsText`.
 *
 * @param {{
 *   version: string,
 *   checksumsText: string,
 *   repoDir?: string,
 *   releaseDate?: string,
 *   repo?: string,
 * }} options
 */
export function updatePackageManifests({
  version,
  checksumsText,
  repoDir = REPO_ROOT,
  releaseDate = new Date().toISOString().slice(0, 10),
  repo = DEFAULT_REPO,
}) {
  if (parseReleaseVersion(version) === null) {
    throw new Error(`not a release version: ${JSON.stringify(version)}`);
  }
  if (!/^\d{4}-\d{2}-\d{2}$/.test(releaseDate)) {
    throw new Error(`releaseDate must be YYYY-MM-DD, got ${JSON.stringify(releaseDate)}`);
  }
  const sums = parseSha256Sums(checksumsText);
  const x64Asset = `Waylode_${version}_x64-setup.exe`;
  const arm64Asset = `Waylode_${version}_arm64-setup.exe`;
  const dmgAsset = `Waylode_${version}_universal.dmg`;

  const x64Sha256 = requireDigest(sums.get(x64Asset), x64Asset);
  const arm64Sha256 = requireDigest(sums.get(arm64Asset), arm64Asset);
  const dmgSha256 = requireDigest(sums.get(dmgAsset), dmgAsset);

  const installerPath = path.join(repoDir, "packaging", "winget", "vbcr.Waylode.installer.yaml");
  const versionPath = path.join(repoDir, "packaging", "winget", "vbcr.Waylode.yaml");
  const localePath = path.join(repoDir, "packaging", "winget", "vbcr.Waylode.locale.en-US.yaml");
  const homebrewPath = path.join(repoDir, "packaging", "homebrew", "waylode.rb");

  writeFileSync(installerPath, renderWingetInstallerYaml({ version, releaseDate, x64Sha256, arm64Sha256, repo }), "utf8");
  writeFileSync(versionPath, renderWingetVersionYaml({ version }), "utf8");
  const existingLocale = readFileSync(localePath, "utf8");
  writeFileSync(localePath, renderWingetLocaleYaml({ version, existingContent: existingLocale, repo }), "utf8");
  writeFileSync(homebrewPath, renderHomebrewCask({ version, dmgSha256, repo }), "utf8");

  return {
    version,
    x64Sha256: x64Sha256.toUpperCase(),
    arm64Sha256: arm64Sha256.toUpperCase(),
    dmgSha256,
    files: [installerPath, versionPath, localePath, homebrewPath],
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ version?: string, checksums?: string, releaseDate?: string, repo?: string, repoDir?: string }} */
  const options = {};
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = argv[i + 1];
    if (value === undefined || value.startsWith("--")) throw new Error(`${flag} requires a value`);
    if (flag === "--version") options.version = value;
    else if (flag === "--checksums") options.checksums = path.resolve(value);
    else if (flag === "--release-date") options.releaseDate = value;
    else if (flag === "--repo") options.repo = value;
    else if (flag === "--repo-dir") options.repoDir = path.resolve(value);
    else throw new Error(`unknown argument: ${flag}`);
    i += 1;
  }
  if (!options.version) throw new Error("--version is required");
  if (!options.checksums) throw new Error("--checksums is required");
  return {
    version: options.version,
    checksums: options.checksums,
    releaseDate: options.releaseDate ?? new Date().toISOString().slice(0, 10),
    repo: options.repo ?? DEFAULT_REPO,
    repoDir: options.repoDir ?? REPO_ROOT,
  };
}

export function usage() {
  return formatUsage({
    name: "update-package-manifests",
    summary: "Update Winget and Homebrew manifests with real SHA-256 digests from Waylode_<version>_SHA256SUMS.txt.",
    flags: [
      { flag: "--version <version>", description: `release version (e.g. ${appVersion()})` },
      { flag: "--checksums <path>", description: "path to Waylode_<version>_SHA256SUMS.txt" },
      { flag: "--release-date <YYYY-MM-DD>", description: "Winget ReleaseDate (default: today UTC)" },
      { flag: "--repo <owner/repo>", description: `GitHub repository (default: ${DEFAULT_REPO})` },
      { flag: "--repo-dir <dir>", description: "repository root containing packaging/ (default: this repo)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 manifests updated · 1 missing or invalid SHA-256 digest · 2 bad arguments",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let options;
  try {
    options = parseArgs(argv);
  } catch (error) {
    console.error(`update-package-manifests: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
  try {
    const checksumsText = readFileSync(options.checksums, "utf8");
    const result = updatePackageManifests({
      version: options.version,
      checksumsText,
      repoDir: options.repoDir,
      releaseDate: options.releaseDate,
      repo: options.repo,
    });
    console.log(`Updated Winget and Homebrew manifests for ${result.version} (${result.files.length} files)`);
    return 0;
  } catch (error) {
    console.error(`update-package-manifests: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
