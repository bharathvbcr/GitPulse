#!/usr/bin/env node
/**
 * Release version gate — every manifest that carries a version must agree,
 * and (when a tag is supplied) the tag must name that same version.
 *
 * Nothing else in the repo owns this invariant, and every part of the release
 * reads a *different* source:
 *
 *   - the Git tag             -> what the GitHub Release is called
 *   - src-tauri/tauri.conf.json -> `__VERSION__` in the release name, and the
 *                                bundle version baked into the .dmg/.msi/.deb
 *   - src-tauri/Cargo.toml    -> the compiled crate version
 *   - src-tauri/Cargo.lock    -> must track Cargo.toml or `--locked` builds fail
 *   - package.json            -> the frontend package version (bun.lock records
 *                                no root version, so it has no copy to drift)
 *   - every plugin manifest   -> the version an agent client reads out of the
 *                                package, and records at install time
 *
 * The plugin manifests are the reason this list grew: the MCP binary answers
 * `initialize` with the *crate* version, so a stale plugin manifest makes a
 * client's installed-version record disagree with the server that client is
 * talking to, with nothing in the handshake to reveal it.
 *
 * Those manifests are DISCOVERED, not listed. One package is published to
 * several agent clients that each want their own manifest file
 * (`plugin.json`, `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`),
 * and the set grows whenever a client is added. A hand-maintained list would
 * silently stop covering the newest one — which is the manifest most likely to
 * be wrong.
 *
 * So a tag pushed against a stale manifest produces a release *tagged* v0.0.2
 * whose assets are all 0.0.1 — a silent, published-artifact-level wrong answer
 * that no test, lint, or type check catches. This makes it a hard failure
 * before any build minutes are spent.
 *
 * Exit codes: 0 versions agree · 1 mismatch · 2 internal error.
 *
 * Flags (all optional; path flags exist so the tests can simulate drift on
 * scratch copies without touching the tree):
 *   --tag <vX.Y.Z>       also require the tag to match (leading `v` required)
 *   --root <dir>         resolve every default manifest under <dir>
 *   --package <path>     alternate package.json
 *   --tauri-conf <path>  alternate tauri.conf.json
 *   --cargo-toml <path>  alternate Cargo.toml
 *   --cargo-lock <path>  alternate Cargo.lock
 *
 * Plugin manifests are found under <root>/plugins/<name>, so --root moves them
 * along with everything else.
 */
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { PLATFORM_INSTALLERS, supplementNames } from "./check-release-assets.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** The crate whose `[[package]]` entry in Cargo.lock carries the app version. */
export const CRATE_NAME = "waylode";

/**
 * Default manifest locations, relative to a repo root.
 * @param {string} root
 */
export function defaultSources(root) {
  return {
    packagePath: path.join(root, "package.json"),
    tauriConfPath: path.join(root, "src-tauri", "tauri.conf.json"),
    cargoTomlPath: path.join(root, "src-tauri", "Cargo.toml"),
    cargoLockPath: path.join(root, "src-tauri", "Cargo.lock"),
    // Discovery needs the root itself; the plugin manifests are not a fixed
    // set of paths.
    root,
  };
}

/**
 * The two release channels' version shapes: stable `X.Y.Z`, and the beta of a
 * coming stable, `X.Y.Z-beta.N`. SemVer orders `X.Y.Z-beta.N` below `X.Y.Z`,
 * which is what carries a beta user onto the stable that follows it.
 *
 * Exactly one pre-release spelling is accepted. Cargo, npm and every plugin
 * host read `-beta.N` the same way, while `rc`, `alpha` or bare `-N` suffixes
 * would each need their own MSI mapping (see {@link msiVersion}). N is 1 to
 * 65535, the range of the MSI version field it becomes.
 */
const RELEASE_VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-beta\.([1-9]\d{0,4}))?$/;

/** The largest MSI major and minor (one byte each) and build field. */
const MSI_MAJOR_MINOR_MAX = 255;
const MSI_FIELD_MAX = 65535;

/**
 * Parses a release version into its parts, or null when it is neither shape.
 *
 * @param {string} version
 * @returns {{ major: number, minor: number, patch: number, beta: number | null } | null}
 */
export function parseReleaseVersion(version) {
  const match = RELEASE_VERSION.exec(version);
  if (!match) return null;
  const [major, minor, patch] = [match[1], match[2], match[3]].map(Number);
  const beta = match[4] === undefined ? null : Number(match[4]);
  if (![major, minor, patch].every(Number.isSafeInteger)) return null;
  if (beta !== null && beta > MSI_FIELD_MAX) return null;
  return { major, minor, patch, beta };
}

/** @param {string} version */
export function isPrerelease(version) {
  return parseReleaseVersion(version)?.beta != null;
}

/**
 * The MSI installer version a beta must carry in tauri.conf.json's
 * `bundle.windows.wix.version`, or null for a stable release, which needs none.
 *
 * WiX takes only numeric `major.minor.build.revision`, and Tauri's MSI bundler
 * fails a Windows build outright on a `-beta.N` app version. So
 * `X.Y.Z-beta.N` installs as `X.Y.Z.N`. Windows Installer ignores the fourth
 * field when it compares versions, and Tauri gives every MSI a major upgrade
 * that allows downgrades, so a later beta and the final `X.Y.Z` both replace
 * an installed beta.
 *
 * @param {string} version
 * @returns {string | null}
 */
export function msiVersion(version) {
  const parsed = parseReleaseVersion(version);
  if (!parsed || parsed.beta === null) return null;
  return `${parsed.major}.${parsed.minor}.${parsed.patch}.${parsed.beta}`;
}

/**
 * A tag this repo's release workflow can trigger on (`tags: ['v*']`), carrying
 * a stable `X.Y.Z` or beta `X.Y.Z-beta.N` version. Any other suffix is
 * rejected rather than guessed at.
 *
 * @param {string} tag
 * @returns {{ ok: true, version: string, prerelease: boolean } | { ok: false, reason: string }}
 */
export function parseTag(tag) {
  if (!tag.startsWith("v")) {
    return { ok: false, reason: `tag ${JSON.stringify(tag)} must start with "v" (workflow triggers on tags: ['v*'])` };
  }
  const version = tag.slice(1);
  const parsed = parseReleaseVersion(version);
  if (!parsed) {
    return {
      ok: false,
      reason: `tag ${JSON.stringify(tag)} must be v<major>.<minor>.<patch> or v<major>.<minor>.<patch>-beta.<n>, got version part ${JSON.stringify(version)}`,
    };
  }
  return { ok: true, version, prerelease: parsed.beta !== null };
}

/**
 * The Tauri bundle targets a beta release must carry in `bundle.targets`.
 *
 * `tauri-codegen` requires a valid SemVer string in `version` (which only
 * permits `-` for pre-releases), while `tauri-bundler`'s RPM packager passes
 * `config.version` straight through with no version override and rejects `-`
 * in RPM `Version:`. Skipping `rpm` keeps `-beta.N` building `.deb` and
 * `.AppImage` on Linux; stable `X.Y.Z` restores `"all"`.
 */
export const BETA_BUNDLE_TARGETS = Object.freeze(["app", "dmg", "deb", "appimage", "nsis", "msi"]);

/**
 * The bundle target rules the app version and `bundle.targets` must meet
 * together. Checked on every run so a beta cannot build with `"rpm"` or `"all"`,
 * and a stable release cannot accidentally ship without `.rpm`.
 *
 * @param {string} version the agreed app version
 * @param {string} tauriConfPath
 * @returns {string[]} violations
 */
export function checkBundleTargets(version, tauriConfPath) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) return [];
  let targets;
  let hasTargets = false;
  try {
    const conf = /** @type {{ bundle?: { targets?: unknown } }} */ (readJson(tauriConfPath));
    hasTargets = conf.bundle !== undefined && Object.prototype.hasOwnProperty.call(conf.bundle, "targets");
    targets = conf.bundle?.targets;
  } catch {
    return [];
  }
  if (parsed.beta !== null) {
    const expected = [...BETA_BUNDLE_TARGETS].sort();
    const valid =
      Array.isArray(targets)
      && targets.every((t) => typeof t === "string")
      && new Set(targets).size === targets.length
      && JSON.stringify([...targets].sort()) === JSON.stringify(expected);
    if (!valid) {
      return [
        `beta ${version} needs bundle.targets = ${JSON.stringify([...BETA_BUNDLE_TARGETS])} in src-tauri/tauri.conf.json (found ${JSON.stringify(hasTargets ? targets : null)}): RPM rejects "-" in -beta.N versions`,
      ];
    }
    return [];
  }
  if (hasTargets && targets !== "all") {
    return [
      `stable ${version} must set bundle.targets = "all" in src-tauri/tauri.conf.json (found ${JSON.stringify(targets)})`,
    ];
  }
  return [];
}

/**
 * The MSI rules the app version and `bundle.windows.wix.version` must meet
 * together. Checked on every run, not only for tags: a stale override would
 * otherwise surface as a failed Windows leg ninety minutes into a release.
 *
 * @param {string} version the agreed app version
 * @param {string} tauriConfPath
 * @returns {string[]} violations
 */
export function checkMsiVersion(version, tauriConfPath) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) {
    return [`version ${JSON.stringify(version)} is neither <major>.<minor>.<patch> nor <major>.<minor>.<patch>-beta.<n>`];
  }
  /** @type {string[]} */
  const violations = [];
  if (parsed.major > MSI_MAJOR_MINOR_MAX || parsed.minor > MSI_MAJOR_MINOR_MAX || parsed.patch > MSI_FIELD_MAX) {
    violations.push(`version ${version} cannot be an MSI version (major and minor at most ${MSI_MAJOR_MINOR_MAX}, patch at most ${MSI_FIELD_MAX})`);
  }
  let wix;
  try {
    const conf = /** @type {{ bundle?: { windows?: { wix?: { version?: unknown } | null } | null } }} */ (readJson(tauriConfPath));
    wix = conf.bundle?.windows?.wix?.version ?? null;
  } catch {
    // The version collection above already reports an unreadable tauri.conf.json.
    return violations;
  }
  const expected = msiVersion(version);
  if (expected === null && wix !== null) {
    violations.push(`stable ${version} must not set bundle.windows.wix.version (found ${JSON.stringify(wix)}); the MSI takes the app version`);
  } else if (expected !== null && wix !== expected) {
    violations.push(`beta ${version} needs bundle.windows.wix.version = ${JSON.stringify(expected)} in src-tauri/tauri.conf.json (found ${JSON.stringify(wix)}): the MSI bundler refuses a -beta.N version`);
  }
  return violations;
}

/**
 * Read a string key (`name` or `version`) from the `[package]` section of a Cargo manifest.
 *
 * Scoped to `[package]` on purpose: a naive `version = "..."` scan would
 * happily return a dependency's version and report agreement that does not
 * exist. Returns null when the section or key is absent.
 *
 * @param {string} source raw Cargo.toml contents
 * @param {"name" | "version"} key
 */
function parseCargoPackageField(source, key) {
  const lines = source.split(/\r?\n/);
  let inPackage = false;
  const matcher = new RegExp(`^${key}\\s*=\\s*"([^"]*)"`);
  for (const rawLine of lines) {
    const line = rawLine.replace(/#.*$/, "").trim();
    if (/^\[[^\]]+\]$/.test(line)) {
      inPackage = line === "[package]";
      continue;
    }
    if (!inPackage) continue;
    const match = matcher.exec(line);
    if (match) return match[1];
  }
  return null;
}

/**
 * Read the `[package]` section's `version` from a Cargo manifest.
 *
 * @param {string} source raw Cargo.toml contents
 */
export function parseCargoTomlVersion(source) {
  return parseCargoPackageField(source, "version");
}

/**
 * Read the `[package]` section's `name` from a Cargo manifest.
 *
 * @param {string} source raw Cargo.toml contents
 */
export function parseCargoTomlName(source) {
  return parseCargoPackageField(source, "name");
}

/**
 * Read the version of `crate` from a Cargo.lock's `[[package]]` blocks.
 *
 * @param {string} source raw Cargo.lock contents
 * @param {string} crate
 */
export function parseCargoLockVersion(source, crate) {
  const blocks = source.split(/^\[\[package\]\]\s*$/m).slice(1);
  for (const block of blocks) {
    const upToNextSection = block.split(/^\[/m)[0];
    const name = /^name\s*=\s*"([^"]*)"/m.exec(upToNextSection);
    if (!name || name[1] !== crate) continue;
    const version = /^version\s*=\s*"([^"]*)"/m.exec(upToNextSection);
    return version ? version[1] : null;
  }
  return null;
}

/** @param {string} dir */
function isDirectory(dir) {
  try {
    return statSync(dir).isDirectory();
  } catch {
    return false;
  }
}

/**
 * Every directory under `plugins/` that is an agent-plugin package.
 *
 * @param {string} root
 * @returns {string[]} absolute directories, stable order
 */
export function discoverPluginPackages(root) {
  /** @type {string[]} */
  const packages = [];
  const nested = path.join(root, "plugins");
  if (isDirectory(nested)) {
    for (const name of readdirSync(nested).sort()) {
      const dir = path.join(nested, name);
      if (isDirectory(dir)) packages.push(dir);
    }
  }
  return packages;
}

/**
 * Every `crates/<name>/Cargo.lock`, in a stable order. Whether one is a
 * version source depends on whether it records the app crate, which the
 * caller decides by reading it.
 *
 * @param {string} root
 * @returns {string[]} absolute lockfile paths
 */
export function discoverCrateLocks(root) {
  /** @type {string[]} */
  const locks = [];
  const crates = path.join(root, "crates");
  if (isDirectory(crates)) {
    for (const name of readdirSync(crates).sort()) {
      const lock = path.join(crates, name, "Cargo.lock");
      if (existsSync(lock)) locks.push(lock);
    }
  }
  return locks;
}

/**
 * Crates under `crates/` that ship beside the app and report its version but
 * do not depend on the app crate, so their lock never records it and the
 * lock-based discovery cannot see them. Named here instead.
 */
export const APP_VERSIONED_CRATES = Object.freeze(["waylode-gate-proxy"]);

/**
 * Whether a `crates/<name>/` crate must track the app version: its lock
 * records the app crate, or its manifest names one of APP_VERSIONED_CRATES.
 *
 * @param {string} lockText
 * @param {string | null} manifestText `null` when the crate has no manifest
 * @returns {boolean}
 */
export function crateFollowsAppVersion(lockText, manifestText) {
  if (parseCargoLockVersion(lockText, CRATE_NAME) !== null) return true;
  if (manifestText === null) return false;
  const name = parseCargoTomlName(manifestText);
  return name !== null && APP_VERSIONED_CRATES.includes(name);
}

/**
 * Every `src-tauri/crates/<name>/Cargo.toml`, in a stable order.
 *
 * @param {string} root
 * @returns {string[]} absolute Cargo.toml paths
 */
export function discoverInternalCrateManifests(root) {
  /** @type {string[]} */
  const manifests = [];
  const dir = path.join(root, "src-tauri", "crates");
  if (isDirectory(dir)) {
    for (const name of readdirSync(dir).sort()) {
      const manifest = path.join(dir, name, "Cargo.toml");
      if (existsSync(manifest)) manifests.push(manifest);
    }
  }
  return manifests;
}

/**
 * Root marketplace manifests that may optionally carry a version field.
 * Checked when present and carrying a version so they can never drift silently.
 */
export const MARKETPLACE_MANIFESTS = Object.freeze([
  path.join(".claude-plugin", "marketplace.json"),
  path.join(".agents", "plugins", "marketplace.json"),
]);

/**
 * Packaging manifests and distribution install scripts checked when present
 * under the repository root so version, asset names, and SHA-256 digests stay
 * aligned with `PLATFORM_INSTALLERS` in `scripts/check-release-assets.mjs`.
 */
export const PACKAGING_MANIFESTS = Object.freeze({
  homebrew: path.join("packaging", "homebrew", "waylode.rb"),
  winget: path.join("packaging", "winget", "vbcr.Waylode.installer.yaml"),
  installSh: path.join("distribution", "install.sh"),
  installPs1: path.join("distribution", "install.ps1"),
});

const SHA256_HEX_RE = /^[a-f0-9]{64}$/i;
const ALL_ZERO_SHA256_RE = /^0{64}$/;

/** @param {string} source */
export function parseHomebrewCaskVersion(source) {
  const match = /^\s*version\s+"([^"]+)"/m.exec(source);
  return match ? match[1] : null;
}

/** @param {string} source */
export function parseWingetVersion(source) {
  const match = /^PackageVersion:\s*(\S+)\s*$/m.exec(source);
  return match ? match[1] : null;
}

/** @param {string} source */
export function parseInstallShVersion(source) {
  const match = /^DEFAULT_VERSION="([^"]+)"/m.exec(source);
  return match ? match[1] : null;
}

/** @param {string} source */
export function parseInstallPs1Version(source) {
  const match = /\[string\]\$Version\s*=\s*"([^"]+)"/m.exec(source);
  return match ? match[1] : null;
}

/**
 * Validate Homebrew, Winget, and shell/PowerShell installer files against
 * `PLATFORM_INSTALLERS` and `supplementNames(version)`.
 *
 * @param {string} version
 * @param {string} root
 * @returns {string[]} violations
 */
export function checkPackagingManifests(version, root) {
  /** @type {string[]} */
  const violations = [];
  const expectedMacDmg = PLATFORM_INSTALLERS["macos-latest"](version).find((name) => name.endsWith(".dmg"));
  const expectedWinX64 = PLATFORM_INSTALLERS["windows-latest"](version);
  const expectedWinArm64 = PLATFORM_INSTALLERS["windows-11-arm"](version);
  const expectedChecksums = supplementNames(version).checksums;

  // 1. Homebrew Cask
  const homebrewPath = path.join(root, PACKAGING_MANIFESTS.homebrew);
  if (existsSync(homebrewPath)) {
    const src = readFileSync(homebrewPath, "utf8");
    if (/:no_check\b/.test(src)) {
      violations.push("packaging/homebrew/waylode.rb must not use sha256 :no_check");
    }
    const shaMatch = /^\s*sha256\s+"([^"]+)"/m.exec(src);
    if (!shaMatch || !SHA256_HEX_RE.test(shaMatch[1]) || ALL_ZERO_SHA256_RE.test(shaMatch[1])) {
      violations.push("packaging/homebrew/waylode.rb must declare a non-zero 64-character SHA-256 digest");
    }
    const urlMatch = /^\s*url\s+"([^"]+)"/m.exec(src);
    const resolvedUrl = urlMatch ? urlMatch[1].replace(/#\{version\}/g, version) : "";
    const expectedUrlSuffix = `/releases/download/v${version}/${expectedMacDmg}`;
    if (!urlMatch || !resolvedUrl.endsWith(expectedUrlSuffix)) {
      violations.push(
        `packaging/homebrew/waylode.rb url must target ${expectedMacDmg} (expected suffix ${expectedUrlSuffix}, found ${JSON.stringify(urlMatch?.[1] ?? null)})`,
      );
    }
  }

  // 2. Winget Installer Manifest
  const wingetPath = path.join(root, PACKAGING_MANIFESTS.winget);
  if (existsSync(wingetPath)) {
    const src = readFileSync(wingetPath, "utf8");
    const blocks = src.split(/^\s*-\s+Architecture:\s*/m).slice(1);
    /** @type {Map<string, { url: string | null, sha: string | null }>} */
    const installers = new Map();
    for (const block of blocks) {
      const arch = /^(\S+)/.exec(block)?.[1] ?? "";
      const url = /^\s*InstallerUrl:\s*(\S+)/m.exec(block)?.[1] ?? null;
      const sha = /^\s*InstallerSha256:\s*(\S+)/m.exec(block)?.[1] ?? null;
      if (arch) installers.set(arch, { url, sha });
    }
    for (const [arch, allowedNames] of [
      ["x64", expectedWinX64],
      ["arm64", expectedWinArm64],
    ]) {
      const entry = installers.get(/** @type {string} */ (arch));
      if (!entry) {
        violations.push(`packaging/winget/vbcr.Waylode.installer.yaml is missing an ${arch} installer entry`);
        continue;
      }
      if (!entry.sha || !SHA256_HEX_RE.test(entry.sha) || ALL_ZERO_SHA256_RE.test(entry.sha)) {
        violations.push(`packaging/winget/vbcr.Waylode.installer.yaml ${arch} InstallerSha256 must be a non-zero 64-character hex digest`);
      }
      const allowedSuffixes = (/** @type {string[]} */ (allowedNames)).map((name) => `/releases/download/v${version}/${name}`);
      if (!entry.url || !allowedSuffixes.some((suffix) => entry.url?.endsWith(suffix))) {
        violations.push(
          `packaging/winget/vbcr.Waylode.installer.yaml ${arch} InstallerUrl (${JSON.stringify(entry.url)}) does not match PLATFORM_INSTALLERS (${(/** @type {string[]} */ (allowedNames)).join(", ")})`,
        );
      }
    }
  }

  // 3. distribution/install.sh
  const installShPath = path.join(root, PACKAGING_MANIFESTS.installSh);
  if (existsSync(installShPath)) {
    const src = readFileSync(installShPath, "utf8");
    if (src.includes("waylode-cli-")) {
      violations.push("distribution/install.sh must not reference non-existent waylode-cli-* archives");
    }
    const resolvedChecksumsTemplate = expectedChecksums.replace(version, "${VERSION}");
    if (!src.includes(resolvedChecksumsTemplate)) {
      violations.push(`distribution/install.sh must verify against ${resolvedChecksumsTemplate}`);
    }
    const requiredTemplates = [
      ...PLATFORM_INSTALLERS["macos-latest"](version).filter((n) => n.endsWith(".dmg")),
      ...PLATFORM_INSTALLERS["ubuntu-22.04"](version).filter((n) => !n.endsWith(".rpm")),
      ...PLATFORM_INSTALLERS["ubuntu-22.04-arm"](version).filter((n) => !n.endsWith(".rpm")),
    ].map((name) => name.replace(version, "${VERSION}"));
    for (const template of requiredTemplates) {
      if (!src.includes(template)) {
        violations.push(`distribution/install.sh is missing PLATFORM_INSTALLERS asset template ${template}`);
      }
    }
  }

  // 4. distribution/install.ps1
  const installPs1Path = path.join(root, PACKAGING_MANIFESTS.installPs1);
  if (existsSync(installPs1Path)) {
    const src = readFileSync(installPs1Path, "utf8");
    if (src.includes("waylode-cli-")) {
      violations.push("distribution/install.ps1 must not reference non-existent waylode-cli-* archives");
    }
    if (!/Waylode_\$\{(?:Normalized)?Version\}_SHA256SUMS\.txt/.test(src)) {
      violations.push("distribution/install.ps1 must verify against Waylode_<version>_SHA256SUMS.txt");
    }
    if (!/Waylode_\$\{(?:Normalized)?Version\}_\$\{Arch\}-setup\.exe/.test(src)) {
      violations.push("distribution/install.ps1 must target Waylode_<version>_<arch>-setup.exe matching PLATFORM_INSTALLERS");
    }
    if (!/Waylode_\$\{(?:Normalized)?Version\}_\$\{Arch\}_en-US\.msi/.test(src)) {
      violations.push("distribution/install.ps1 must target Waylode_<version>_<arch>_en-US.msi matching PLATFORM_INSTALLERS");
    }
  }

  return violations;
}

/**
 * Verify internal crates under `src-tauri/crates/<name>/` agree with their own
 * lockfile (if present) and with every repo lockfile that records them
 * (`src-tauri/Cargo.lock`, `crates/<name>/Cargo.lock`). These crates may carry
 * their own independent version (e.g. `waylode-protocol` at `0.1.0`), so they
 * are checked for internal lock consistency rather than forced to the app version.
 *
 * @param {ReturnType<typeof defaultSources>} sources
 * @returns {string[]} violations
 */
export function checkInternalCrateLocks(sources) {
  /** @type {string[]} */
  const violations = [];
  const manifests = discoverInternalCrateManifests(sources.root);
  if (manifests.length === 0) return violations;

  /** @type {Array<{ label: string, text: string }>} */
  const sharedLocks = [];
  for (const lock of [sources.cargoLockPath, ...discoverCrateLocks(sources.root)]) {
    if (!existsSync(lock)) continue;
    try {
      const label = path.relative(sources.root, lock).split(path.sep).join("/") || path.basename(lock);
      sharedLocks.push({ label, text: readFileSync(lock, "utf8") });
    } catch {
      // Unreadable lockfiles are already surfaced by collectVersions.
    }
  }

  for (const manifest of manifests) {
    const rel = path.relative(sources.root, manifest).split(path.sep).join("/");
    let text;
    try {
      text = readFileSync(manifest, "utf8");
    } catch (err) {
      violations.push(`unreadable: ${rel} (${/** @type {Error} */ (err).message})`);
      continue;
    }
    const crateName = parseCargoTomlName(text);
    const crateVersion = parseCargoTomlVersion(text);
    if (!crateName || !crateVersion) {
      violations.push(`unreadable: ${rel} yielded no [package] name/version`);
      continue;
    }
    const ownLock = path.join(path.dirname(manifest), "Cargo.lock");
    if (existsSync(ownLock)) {
      const ownRel = path.relative(sources.root, ownLock).split(path.sep).join("/");
      try {
        const locked = parseCargoLockVersion(readFileSync(ownLock, "utf8"), crateName);
        if (locked !== crateVersion) {
          violations.push(
            `internal crate lock drift: ${ownRel} (${crateName}) = ${JSON.stringify(locked)} but ${rel} = ${JSON.stringify(crateVersion)}`,
          );
        }
      } catch (err) {
        violations.push(`unreadable: ${ownRel} (${/** @type {Error} */ (err).message})`);
      }
    }
    for (const shared of sharedLocks) {
      const locked = parseCargoLockVersion(shared.text, crateName);
      if (locked !== null && locked !== crateVersion) {
        violations.push(
          `internal crate lock drift: ${shared.label} (${crateName}) = ${JSON.stringify(locked)} but ${rel} = ${JSON.stringify(crateVersion)}`,
        );
      }
    }
  }
  return violations;
}

/**
 * The per-client manifest names inside one package directory.
 *
 * `plugin.json` is required — it is the manifest every client falls back to,
 * and a package without one is a packaging error rather than a version one.
 * The dot-directory manifests are optional, because which clients a package
 * targets is a choice; whichever are present must still agree.
 */
export const REQUIRED_PLUGIN_MANIFEST = "plugin.json";
export const OPTIONAL_PLUGIN_MANIFESTS = Object.freeze([
  path.join(".claude-plugin", "plugin.json"),
  path.join(".codex-plugin", "plugin.json"),
  path.join(".cursor-plugin", "plugin.json"),
  path.join(".agents", "plugin.json"),
]);

/**
 * @param {string} filePath
 * @returns {unknown}
 */
function readJson(filePath) {
  return JSON.parse(readFileSync(filePath, "utf8"));
}

/**
 * Collect every version source. A source that cannot be read or has no
 * version is recorded as `null` and reported as a violation by the caller —
 * never quietly dropped, which would let the remaining sources "agree".
 *
 * @param {ReturnType<typeof defaultSources>} sources
 * @returns {Array<{ label: string, file: string, version: string | null, error?: string }>}
 */
export function collectVersions(sources) {
  /** @type {Array<{ label: string, file: string, version: string | null, error?: string }>} */
  const found = [];

  /**
   * @param {string} label
   * @param {string} file
   * @param {() => string | null | undefined} read
   */
  const add = (label, file, read) => {
    try {
      const version = read();
      found.push({ label, file, version: typeof version === "string" ? version : null });
    } catch (err) {
      found.push({ label, file, version: null, error: /** @type {Error} */ (err).message });
    }
  };

  add("package.json", sources.packagePath, () => {
    const pkg = /** @type {{ version?: unknown }} */ (readJson(sources.packagePath));
    return typeof pkg.version === "string" ? pkg.version : null;
  });
  add("src-tauri/tauri.conf.json", sources.tauriConfPath, () => {
    const conf = /** @type {{ version?: unknown }} */ (readJson(sources.tauriConfPath));
    return typeof conf.version === "string" ? conf.version : null;
  });
  add("src-tauri/Cargo.toml", sources.cargoTomlPath, () =>
    parseCargoTomlVersion(readFileSync(sources.cargoTomlPath, "utf8")),
  );
  add(`src-tauri/Cargo.lock (${CRATE_NAME})`, sources.cargoLockPath, () =>
    parseCargoLockVersion(readFileSync(sources.cargoLockPath, "utf8"), CRATE_NAME),
  );
  // A crate under crates/ that depends on the app by path records the app's
  // version in its own lock, and `--locked` refuses to build it once that
  // copy lags. Its own `[package]` version and lock entry must also track the
  // app version so companion CLIs (e.g. `waylode-worktree`, `waylode-rustc`)
  // do not report a stale pre-reset release version. A lock with no entry for
  // the app crate is not a version source unless its manifest names a crate in
  // APP_VERSIONED_CRATES (e.g. `waylode-gate-proxy`, which never depends on it).
  for (const lock of discoverCrateLocks(sources.root)) {
    const rel = path.relative(sources.root, lock).split(path.sep).join("/");
    let text;
    try {
      text = readFileSync(lock, "utf8");
    } catch (err) {
      found.push({ label: `${rel} (${CRATE_NAME})`, file: lock, version: null, error: /** @type {Error} */ (err).message });
      continue;
    }
    const manifest = path.join(path.dirname(lock), "Cargo.toml");
    let manifestSource = null;
    try {
      manifestSource = existsSync(manifest) ? readFileSync(manifest, "utf8") : null;
    } catch (err) {
      // Whether this crate tracks the app version cannot be told, so the
      // unreadable manifest is itself a failing source, never a skipped crate.
      const manifestRel = path.relative(sources.root, manifest).split(path.sep).join("/");
      found.push({ label: manifestRel, file: manifest, version: null, error: /** @type {Error} */ (err).message });
      continue;
    }
    if (!crateFollowsAppVersion(text, manifestSource)) continue;
    if (parseCargoLockVersion(text, CRATE_NAME) !== null) {
      add(`${rel} (${CRATE_NAME})`, lock, () => parseCargoLockVersion(text, CRATE_NAME));
    }

    if (existsSync(manifest)) {
      const manifestRel = path.relative(sources.root, manifest).split(path.sep).join("/");
      let manifestText = "";
      /** @type {string | null} */
      let crateName = null;
      add(manifestRel, manifest, () => {
        manifestText = readFileSync(manifest, "utf8");
        crateName = parseCargoTomlName(manifestText);
        return parseCargoTomlVersion(manifestText);
      });
      if (crateName && crateName !== CRATE_NAME) {
        const companionName = crateName;
        add(`${rel} (${companionName})`, lock, () => parseCargoLockVersion(text, companionName));
      }
    }
  }
  // Root marketplace manifests do not require a version field today, but if
  // one is present (top-level, metadata.version, or per-plugin entry) it must
  // match so a published marketplace cannot advertise a stale version.
  for (const relPath of MARKETPLACE_MANIFESTS) {
    const file = path.join(sources.root, relPath);
    if (!existsSync(file)) continue;
    const labelBase = relPath.split(path.sep).join("/");
    try {
      const doc = /** @type {{ version?: unknown, metadata?: { version?: unknown }, plugins?: unknown }} */ (readJson(file));
      if (typeof doc.version === "string") {
        found.push({ label: `${labelBase} (version)`, file, version: doc.version });
      }
      if (doc.metadata && typeof doc.metadata === "object" && typeof doc.metadata.version === "string") {
        found.push({ label: `${labelBase} (metadata.version)`, file, version: doc.metadata.version });
      }
      if (Array.isArray(doc.plugins)) {
        for (const entry of doc.plugins) {
          if (!entry || typeof entry !== "object") continue;
          const plugin = /** @type {{ name?: unknown, version?: unknown }} */ (entry);
          if (typeof plugin.version === "string") {
            const name = typeof plugin.name === "string" ? plugin.name : "plugin";
            found.push({ label: `${labelBase} (${name})`, file, version: plugin.version });
          }
        }
      }
    } catch (err) {
      found.push({ label: labelBase, file, version: null, error: /** @type {Error} */ (err).message });
    }
  }
  // Plugin manifests are separate files for separate clients, so each is read
  // on its own; a shared reader would hide one lagging the others.
  const packages = discoverPluginPackages(sources.root);
  if (packages.length === 0) {
    found.push({
      label: "plugin package",
      file: sources.root,
      version: null,
      error: "no plugins/<name>/ package directory found",
    });
  }
  for (const dir of packages) {
    const rel = (/** @type {string} */ file) => path.relative(sources.root, file).split(path.sep).join("/");
    const required = path.join(dir, REQUIRED_PLUGIN_MANIFEST);
    // Required, so absence is a violation rather than something discovery
    // quietly skips — a deleted manifest must not read as "nothing to check".
    add(rel(required), required, () => {
      const manifest = /** @type {{ version?: unknown }} */ (readJson(required));
      return typeof manifest.version === "string" ? manifest.version : null;
    });
    for (const name of OPTIONAL_PLUGIN_MANIFESTS) {
      const file = path.join(dir, name);
      if (!existsSync(file)) continue;
      add(rel(file), file, () => {
        const manifest = /** @type {{ version?: unknown }} */ (readJson(file));
        return typeof manifest.version === "string" ? manifest.version : null;
      });
    }
  }

  // Packaging manifests and distribution install scripts, checked when present
  // under the repo root so they never drift from package.json / Cargo.toml.
  const packagingReaders = [
    { rel: PACKAGING_MANIFESTS.homebrew, parse: parseHomebrewCaskVersion },
    { rel: PACKAGING_MANIFESTS.winget, parse: parseWingetVersion },
    { rel: PACKAGING_MANIFESTS.installSh, parse: parseInstallShVersion },
    { rel: PACKAGING_MANIFESTS.installPs1, parse: parseInstallPs1Version },
  ];
  for (const { rel, parse } of packagingReaders) {
    const file = path.join(sources.root, rel);
    if (!existsSync(file)) continue;
    const label = rel.split(path.sep).join("/");
    add(label, file, () => parse(readFileSync(file, "utf8")));
  }

  return found;
}

/**
 * @param {{ sources: ReturnType<typeof defaultSources>, tag?: string }} input
 */
export function runVersionCheck({ sources, tag }) {
  const found = collectVersions(sources);
  /** @type {string[]} */
  const violations = [];

  for (const entry of found) {
    if (entry.version === null) {
      violations.push(
        `unreadable: ${entry.label} yielded no version${entry.error ? ` (${entry.error})` : ""}`,
      );
    }
  }

  const readable = found.filter((entry) => entry.version !== null);
  const distinct = [...new Set(readable.map((entry) => entry.version))];
  if (distinct.length > 1) {
    // Name every source and its value; "they disagree" is not actionable.
    violations.push(`manifest versions disagree: ${distinct.map((v) => JSON.stringify(v)).join(" vs ")}`);
    for (const entry of readable) {
      violations.push(`  ${entry.label} = ${JSON.stringify(entry.version)}`);
    }
  }

  const tauriEntry = readable.find((entry) => entry.label === "src-tauri/tauri.conf.json");
  const msiTargetVersion =
    distinct.length === 1 && typeof distinct[0] === "string"
      ? distinct[0]
      : typeof tauriEntry?.version === "string"
        ? tauriEntry.version
        : null;
  if (msiTargetVersion !== null) {
    violations.push(...checkMsiVersion(msiTargetVersion, sources.tauriConfPath));
    violations.push(...checkBundleTargets(msiTargetVersion, sources.tauriConfPath));
    violations.push(...checkPackagingManifests(msiTargetVersion, sources.root));
  }

  violations.push(...checkInternalCrateLocks(sources));

  /** @type {string | null} */
  let tagVersion = null;
  if (tag !== undefined) {
    const parsed = parseTag(tag);
    if (!parsed.ok) {
      violations.push(parsed.reason);
    } else {
      tagVersion = parsed.version;
      for (const entry of readable) {
        if (entry.version !== tagVersion) {
          violations.push(
            `tag ${tag} declares version ${JSON.stringify(tagVersion)} but ${entry.label} = ${JSON.stringify(entry.version)}`,
          );
        }
      }
    }
  }

  return {
    found,
    tag: tag ?? null,
    tagVersion,
    version: distinct.length === 1 ? distinct[0] : null,
    violations,
    ok: violations.length === 0,
  };
}

/**
 * @param {ReturnType<typeof runVersionCheck>} result
 * @param {string} rootLabel
 */
export function formatReport(result, rootLabel) {
  const lines = [`Release version gate (${rootLabel})`, ""];
  for (const entry of result.found) {
    lines.push(`  ${entry.label.padEnd(34)} : ${entry.version ?? "<unreadable>"}`);
  }
  if (result.tag !== null) lines.push(`  ${"git tag".padEnd(34)} : ${result.tag}`);
  if (result.violations.length > 0) {
    lines.push("", "  violations:");
    for (const violation of result.violations) lines.push(`    - ${violation}`);
  }
  lines.push(
    "",
    result.ok
      ? `OK: all version sources agree on ${result.version}${result.tagVersion ? ` and match tag ${result.tag}` : ""}.`
      : "FAIL: release version gate violated — do not tag or publish until resolved.",
  );
  return lines.join("\n");
}

/**
 * @param {string[]} argv
 */
export function parseArgs(argv) {
  let root = REPO_ROOT;
  /** @type {Partial<ReturnType<typeof defaultSources>>} */
  const overrides = {};
  /** @type {string | undefined} */
  let tag;
  let json = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    /** @param {string} flag */
    const next = (flag) => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${flag} requires a value`);
      return value;
    };
    if (arg === "--json") json = true;
    else if (arg === "--tag") tag = next(arg);
    else if (arg === "--root") root = path.resolve(next(arg));
    else if (arg === "--package") overrides.packagePath = path.resolve(next(arg));
    else if (arg === "--tauri-conf") overrides.tauriConfPath = path.resolve(next(arg));
    else if (arg === "--cargo-toml") overrides.cargoTomlPath = path.resolve(next(arg));
    else if (arg === "--cargo-lock") overrides.cargoLockPath = path.resolve(next(arg));
    else throw new Error(`unknown argument: ${arg}`);
  }

  if (tag !== undefined && tag.trim() === "") throw new Error("--tag requires a non-empty value");

  return { root, sources: { ...defaultSources(root), ...overrides }, tag, json };
}

/**
 * @param {string[]} [argv]
 */

/** Backlog A2: asking for help is not an error, so this exits 0. */
export function usage() {
  return formatUsage({
    name: "check-release-version",
    summary: "Assert every version manifest names one version, and that it matches the release tag when given.",
    flags: [
      { flag: "--tag <tag>".replace(/^"|"$/g, ""), description: "release tag the manifests must match (omit for branch checks)" },
      { flag: "--root <dir>".replace(/^"|"$/g, ""), description: "repository root to resolve the default manifest paths from" },
      { flag: "--package <path>".replace(/^"|"$/g, ""), description: "override package.json" },
      { flag: "--tauri-conf <path>".replace(/^"|"$/g, ""), description: "override tauri.conf.json" },
      { flag: "--cargo-toml <path>".replace(/^"|"$/g, ""), description: "override Cargo.toml" },
      { flag: "--cargo-lock <path>".replace(/^"|"$/g, ""), description: "override Cargo.lock" },
      { flag: "--help, -h".replace(/^"|"$/g, ""), description: "print this message and exit 0" }
    ],
    exits: "0 the manifests agree · 1 they disagree · 2 the check could not run",
  });
}

export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  /** @type {ReturnType<typeof parseArgs>} */
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`check-release-version: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  /** @type {ReturnType<typeof runVersionCheck>} */
  let result;
  try {
    result = runVersionCheck(opts);
  } catch (err) {
    console.error(`check-release-version: internal error: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  if (opts.json) console.log(JSON.stringify(result, null, 2));
  else console.log(formatReport(result, path.relative(REPO_ROOT, opts.root) || "."));
  return result.ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
