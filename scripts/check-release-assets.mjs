#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Verify the exact asset set produced by the configured Tauri release matrix.
 *
 * A suffix-only check can pass an old or unrelated installer. The matrix is
 * intentionally explicit here: changing a platform, target, or Tauri output
 * name must update this manifest and its tests at the same time.
 *
 * Exit codes: 0 exact non-empty manifest · 1 missing/unexpected asset ·
 * 2 malformed input or invalid asset metadata.
 */
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, lstatSync, mkdtempSync, openSync, readFileSync, readSync, readdirSync, readlinkSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { gunzipSync } from "node:zlib";
import { SOURCE_MAP_SCANNED_EXTENSIONS, hasSourceMapComment, isSourceMapDocument, isSourceMapPath } from "./build-evidence.mjs";
import { channelOf, isPrerelease, parseTag, tagForVersion } from "./check-release-version.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * The Linux `.rpm`, which a beta does not ship.
 *
 * RPM forbids `-` in a version, and a beta's version is `X.Y.Z-beta.N`. Tauri
 * takes the rpm version verbatim from `tauri.conf.json > version`, which must
 * be semver (so it cannot be spelled `X.Y.Z~beta.N`), and has no rpm-only
 * version setting like `bundle > windows > wix > version` for the MSI. The
 * bundler therefore fails on a beta's rpm (`invalid version "0.2.0-beta.1":
 * contains invalid character`), so a beta's Linux legs bundle the deb and the
 * AppImage only ({@link bundleArgs}) and its manifest omits the rpm. A stable
 * release ships it.
 *
 * @param {string} version
 * @param {string} rpm
 * @returns {string[]}
 */
function rpmFor(version, rpm) {
  return isPrerelease(version) ? [] : [rpm];
}

/**
 * The installers a nightly leaves out: it ships what the updater applies (the
 * macOS app archive, NSIS, AppImage) plus the dmg, and no deb or MSI.
 *
 * @param {string} version
 * @param {string} name
 * @returns {string[]}
 */
function unlessNightly(version, name) {
  return channelOf(version) === "nightly" ? [] : [name];
}

/**
 * These are the installers emitted by the current five-runner matrix: twelve
 * for a stable release, ten for a beta (no rpm, see {@link rpmFor}). macOS
 * DMG and app archive, for Apple silicon only; Linux RPM/AppImage/deb on x86_64 and
 * aarch64; and Windows MSI/NSIS on x64 and arm64. The ARM names are the Tauri
 * bundler's own arch spellings (deb/NSIS/MSI `arm64`, RPM/AppImage
 * `aarch64`), not a convention chosen here.
 *
 * The macOS updater archive carries the version like every other asset.
 * `tauri-action@v0` emitted it unversioned; v1 does not, and this manifest
 * caught the rename on the first release built with v1 — which is what it is
 * for: the three build jobs were green and had uploaded a complete set, so
 * nothing else would have noticed the name change.
 *
 * Keyed by the release.yml runner label that uploads each group, which is also
 * the end of its artifact's name (`release-assets-<label>`): the four matrix
 * legs, and `macos-latest` for the macOS bundle job.
 *
 * @type {Readonly<Record<string, (version: string) => string[]>>}
 */
export const PLATFORM_INSTALLERS = Object.freeze({
  "macos-latest": (version) => [
    `Waylode_${version}_aarch64.dmg`,
    `Waylode_${version}_aarch64.app.tar.gz`,
    ...unlessNightly(version, `Waylode_${version}_aarch64.pkg`),
  ],
  "ubuntu-22.04": (version) => [
    ...rpmFor(version, `Waylode-${version}-1.x86_64.rpm`), `Waylode_${version}_amd64.AppImage`, ...unlessNightly(version, `Waylode_${version}_amd64.deb`),
  ],
  "ubuntu-22.04-arm": (version) => [
    ...rpmFor(version, `Waylode-${version}-1.aarch64.rpm`), `Waylode_${version}_aarch64.AppImage`, ...unlessNightly(version, `Waylode_${version}_arm64.deb`),
  ],
  "windows-latest": (version) => [`Waylode_${version}_x64-setup.exe`, ...unlessNightly(version, `Waylode_${version}_x64_en-US.msi`)],
  "windows-11-arm": (version) => [`Waylode_${version}_arm64-setup.exe`, ...unlessNightly(version, `Waylode_${version}_arm64_en-US.msi`)],
});

/**
 * The five headless CLI/daemon/wrapper binaries shipped in each Linux headless
 * `.tar.gz` bundle (`cargo build --release --locked --no-default-features`).
 * The desktop GUI binary (`waylode`) is intentionally excluded so
 * cloud/headless Linux hosts do not need WebKitGTK or desktop libraries.
 *
 * @type {readonly string[]}
 */
export const HEADLESS_BINARIES = Object.freeze([
  "waylode-hook",
  "waylode-mcp",
  "wayloded",
  "waylode-ptyd",
  "waylode-rustc",
]);

/**
 * Headless Linux `.tar.gz` bundles produced by the Linux legs of the release
 * matrix alongside the desktop installers. Keyed by the same runner label as
 * {@link PLATFORM_INSTALLERS}.
 *
 * @type {Readonly<Record<string, (version: string) => string[]>>}
 */
export const PLATFORM_HEADLESS_BUNDLES = Object.freeze({
  "ubuntu-22.04": (version) => [`Waylode_${version}_linux_x86_64_headless.tar.gz`],
  "ubuntu-22.04-arm": (version) => [`Waylode_${version}_linux_aarch64_headless.tar.gz`],
});

/**
 * Headless CLI archives emitted by the `headless-cli` job in release.yml
 * (`wl`, `wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`), keyed by
 * Rust target triple.
 *
 * @type {Readonly<Record<string, (version: string) => string>>}
 */
export const HEADLESS_CLI_ARCHIVES = Object.freeze({
  "x86_64-unknown-linux-musl": (version) => `waylode-cli-${version}-x86_64-unknown-linux-musl.tar.gz`,
  "aarch64-unknown-linux-musl": (version) => `waylode-cli-${version}-aarch64-unknown-linux-musl.tar.gz`,
  "aarch64-apple-darwin": (version) => `waylode-cli-${version}-aarch64-apple-darwin.tar.gz`,
  "x86_64-pc-windows-msvc": (version) => `waylode-cli-${version}-x86_64-pc-windows-msvc.zip`,
  "aarch64-pc-windows-msvc": (version) => `waylode-cli-${version}-aarch64-pc-windows-msvc.zip`,
});

/**
 * Extra `tauri build` arguments for one release runner at `version`: on a
 * Linux leg building a beta, `--bundles deb,appimage`, so the bundler skips
 * the rpm it cannot build (see {@link rpmFor}); otherwise none, and
 * `bundle > targets: "all"` applies. release.yml and ci.yml's arm-bundle job
 * read this through `--bundle-args`, so the targets bundled and the names
 * {@link PLATFORM_INSTALLERS} expects come from one rule.
 *
 * @param {string} platform
 * @param {string} version
 * @returns {string[]}
 */
export function bundleArgs(platform, version) {
  if (!Object.hasOwn(PLATFORM_INSTALLERS, platform)) throw new Error(`unknown release platform ${JSON.stringify(platform)}`);
  const channel = channelOf(version);
  if (channel === "nightly") {
    // Only what the updater applies; the version has no rpm, deb or MSI form.
    if (platform.startsWith("ubuntu-")) return ["--bundles", "appimage"];
    if (platform.startsWith("windows-")) return ["--bundles", "nsis"];
    return [];
  }
  return platform.startsWith("ubuntu-") && isPrerelease(version) ? ["--bundles", "deb,appimage"] : [];
}

/**
 * The programs in every unified headless suite archive: 6 of Waylode, 7 of
 * DevCouncil and 3 of Manvi. Linux archives also hold `manvi-proxy-bridge`.
 * The one list: check-suite-lock.mjs takes it from here.
 *
 * @type {readonly string[]}
 */
export const SUITE_BINARIES = Object.freeze([
  "wl",
  "wayloded",
  "waylode-mcp",
  "waylode-hook",
  "waylode-ptyd",
  "waylode-rustc",
  "devcouncil",
  "devmap",
  "dcstore",
  "dcverify",
  "dcgrep",
  "dcredact",
  "dc-compat",
  "manvi",
  "manvi-desktop",
  "anthropic-account",
]);

/**
 * Unified headless CLI + sidecar suite archives produced by the `headless-suite`
 * job in `release.yml`, keyed by target triple.
 *
 * @type {Readonly<Record<string, (version: string) => string[]>>}
 */
export const PLATFORM_SUITE_ARCHIVES = Object.freeze({
  "x86_64-unknown-linux-musl": (version) => [`waylode-suite-${version}-x86_64-unknown-linux-musl.tar.gz`],
  "aarch64-unknown-linux-musl": (version) => [`waylode-suite-${version}-aarch64-unknown-linux-musl.tar.gz`],
  "aarch64-apple-darwin": (version) => [`waylode-suite-${version}-aarch64-apple-darwin.tar.gz`],
  "x86_64-pc-windows-msvc": (version) => [`waylode-suite-${version}-x86_64-pc-windows-msvc.zip`],
  "aarch64-pc-windows-msvc": (version) => [`waylode-suite-${version}-aarch64-pc-windows-msvc.zip`],
});

/**
 * @param {string} version
 * @returns {string[]}
 */
export function expectedInstallerNames(version) {
  return Object.values(PLATFORM_INSTALLERS).flatMap((names) => names(version)).sort();
}

/**
 * Unified headless suite archive names expected for `version`.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedSuiteArchiveNames(version) {
  return Object.values(PLATFORM_SUITE_ARCHIVES).flatMap((names) => names(version)).sort();
}

/**
 * Headless CLI archive names expected for `version`.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedHeadlessCliNames(version) {
  return Object.values(HEADLESS_CLI_ARCHIVES).map((name) => name(version)).sort();
}

/**
 * Every primary release artifact uploaded by `publish` on stable/beta releases:
 * desktop installers, headless CLI archives, and unified headless suite archives.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedPublishedArtifactNames(version) {
  return [...expectedInstallerNames(version), ...expectedHeadlessCliNames(version), ...expectedSuiteArchiveNames(version)].sort();
}

/**
 * Headless Linux `.tar.gz` bundle names expected for `version`.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedHeadlessBundleNames(version) {
  return Object.values(PLATFORM_HEADLESS_BUNDLES).flatMap((names) => names(version)).sort();
}

/**
 * Linux headless suite archive names that are minisign-signed and published in
 * channel manifests for non-nightly releases (`stable`, `beta`, `labs`).
 * Nightly builds do not produce headless suite archives.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedLinuxHeadlessSuiteNames(version) {
  if (channelOf(version) === "nightly") return [];
  return [
    ...PLATFORM_SUITE_ARCHIVES["x86_64-unknown-linux-musl"](version),
    ...PLATFORM_SUITE_ARCHIVES["aarch64-unknown-linux-musl"](version),
  ].sort();
}

/**
 * Every build-produced release asset staged by `build-installers.yml` (all
 * desktop installers plus the headless Linux bundles), before signing adds
 * `.sig` files and `update-meta.json`.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedStagedNames(version) {
  return [...expectedInstallerNames(version), ...expectedHeadlessBundleNames(version)].sort();
}

/**
 * Every build-produced release asset staged in the `sign` job before updater
 * signing runs: everything from `build-installers.yml`, plus the two Linux
 * headless suite archives on non-nightly releases.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedSigningStageNames(version) {
  return [...expectedStagedNames(version), ...expectedLinuxHeadlessSuiteNames(version)].sort();
}

/**
 * Checks the installers one runner bundled locally (tauri-action's
 * `artifactPaths`) against the names that runner must upload. tauri-action
 * renames the macOS updater archive at upload time, so a local macOS bundle
 * cannot be judged by its file name and is refused rather than passed.
 *
 * @param {{ platform: string, version: string, paths: unknown }} input
 * @returns {{ ok: boolean, expected: string[], actual: string[], violations: string[] }}
 */
export function inspectBundles({ platform, version, paths }) {
  const names = PLATFORM_INSTALLERS[platform];
  if (!names) throw new Error(`unknown release platform ${JSON.stringify(platform)}`);
  if (platform.startsWith("macos-")) throw new Error("macOS bundle names are rewritten at upload; only the release draft can check them");
  if (!Array.isArray(paths) || paths.length === 0 || !paths.every((entry) => typeof entry === "string" && entry !== "")) {
    throw new Error("artifact paths must be a non-empty array of strings");
  }
  const installer = /\.(?:rpm|deb|AppImage|msi|exe)$/;
  const actual = paths.map((entry) => path.basename(entry.replace(/\\/g, "/"))).filter((name) => installer.test(name)).sort();
  const expected = names(version).sort();
  const violations = [
    ...expected.filter((name) => !actual.includes(name)).map((name) => `missing: ${name}`),
    ...actual.filter((name) => !expected.includes(name)).map((name) => `unexpected: ${name}`),
  ];
  if (new Set(actual).size !== actual.length) violations.push("duplicate installer name");
  return { ok: violations.length === 0, expected, actual, violations };
}

/**
 * Files the attest stage of release.yml adds once every installer is on the
 * draft: the SHA-256 manifest of every other asset, an SPDX SBOM of the whole
 * build tree (Cargo, npm, Go, Actions), a CycloneDX SBOM of the Rust graph,
 * and a keyless Sigstore Cosign bundle for each of those three files.
 *
 * @param {string} version
 */
export function supplementNames(version) {
  const checksums = `Waylode_${version}_SHA256SUMS.txt`;
  const spdx = `Waylode_${version}_sbom.spdx.json`;
  const cargo = `Waylode_${version}_sbom.cargo.cdx.json`;
  const suiteLock = "suite-lock.json";
  return {
    checksums,
    checksumsBundle: `${checksums}.sigstore.json`,
    spdx,
    spdxBundle: `${spdx}.sigstore.json`,
    cargo,
    cargoBundle: `${cargo}.sigstore.json`,
    suiteLock,
    suiteLockBundle: `${suiteLock}.sigstore.json`,
  };
}

/**
 * The complete published set: every desktop installer, every headless CLI
 * archive, every unified headless suite archive, signatures, update metadata,
 * plus every supplement.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedAssetNames(version) {
  return [...expectedUploadNames(version), ...Object.values(supplementNames(version))].sort();
}

/**
 * The installers and headless suite archives the updater applies, which
 * release.yml signs: the macOS app archive, the NSIS installers, the AppImages,
 * the MSIs of a stable release (a beta or nightly MSI is never offered as an
 * update; the manifest's msi key is stable-only), and the two Linux headless
 * suite archives on non-nightly releases. Each gets a detached `.sig` from
 * `tauri signer sign` in the sign job, the only job that holds the signing key.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function signedInstallerNames(version) {
  const stable = channelOf(version) === "stable";
  return [
    ...expectedInstallerNames(version).filter(
      (name) => /\.(?:app\.tar\.gz|AppImage|exe)$/.test(name) || (stable && name.endsWith(".msi")),
    ),
    ...expectedLinuxHeadlessSuiteNames(version),
  ].sort();
}

/**
 * The detached signature asset of each signed installer.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedSignatureNames(version) {
  return signedAssetNames(version).map((name) => `${name}.sig`).sort();
}

/**
 * The signed update metadata of a release: its eligible channels, the platform
 * payload hashes, the notes hash and the optional min_supported / critical
 * flags (scripts/sign-updater-assets.mjs writes and signs it).
 *
 * @param {string} version
 */
export function updateMetaName(version) {
  return `Waylode_${version}_update-meta.json`;
}

/**
 * Everything the sign job signs: the updater payloads and the update metadata.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function signedAssetNames(version) {
  return [...signedInstallerNames(version), updateMetaName(version)].sort();
}

/**
 * The workflow artifacts the build matrix uploads, one per runner, by exact
 * name. Every consumer (sign, publish) downloads exactly these, never a glob.
 *
 * @returns {string[]}
 */
export function releaseArtifactNames() {
  return Object.keys(PLATFORM_INSTALLERS).map((platform) => `release-assets-${platform}`).sort();
}

/**
 * Platform key to installer asset name, per version, in the plugin's
 * `{os}-{arch}-{installer}` form. macOS has Apple silicon only. Every signed installer has a key: the plugin answers
 * TargetsNotFound on a machine whose installer has none. The MSI keys exist
 * only for a stable release: an MSI install is only auto-updated stable to
 * stable.
 *
 * @param {string} version
 * @returns {Record<string, string>}
 */
export function platformAssets(version) {
  /** @type {Record<string, string>} */
  const keys = {
    "darwin-aarch64-app": `Waylode_${version}_aarch64.app.tar.gz`,
    "windows-x86_64-nsis": `Waylode_${version}_x64-setup.exe`,
    "windows-aarch64-nsis": `Waylode_${version}_arm64-setup.exe`,
    "linux-x86_64-appimage": `Waylode_${version}_amd64.AppImage`,
    "linux-aarch64-appimage": `Waylode_${version}_aarch64.AppImage`,
  };
  const channel = channelOf(version);
  if (channel === "stable") {
    keys["windows-x86_64-msi"] = `Waylode_${version}_x64_en-US.msi`;
    keys["windows-aarch64-msi"] = `Waylode_${version}_arm64_en-US.msi`;
  }
  if (channel !== "nightly") {
    keys["linux-x86_64-headless-suite"] = PLATFORM_SUITE_ARCHIVES["x86_64-unknown-linux-musl"](version)[0];
    keys["linux-aarch64-headless-suite"] = PLATFORM_SUITE_ARCHIVES["aarch64-unknown-linux-musl"](version)[0];
  }
  return keys;
}

/**
 * Linux installers that receive a detached ASCII-armored GPG signature (`.asc`)
 * in the `release-signing` environment before updater signing and publishing.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function gpgSignedInstallerNames(version) {
  return expectedInstallerNames(version)
    .filter((name) => /\.(?:deb|rpm|AppImage)$/.test(name))
    .sort();
}

/**
 * The detached ASCII-armored GPG signature asset of each Linux installer.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedGpgSignatureNames(version) {
  return gpgSignedInstallerNames(version).map((name) => `${name}.asc`).sort();
}

/**
 * What the publish job uploads: every staged release asset (desktop installers,
 * including macOS `.pkg` on stable/beta, and headless Linux bundles), every
 * headless CLI archive and unified headless suite archive on non-nightly
 * releases, the update metadata, every detached updater `.sig`, and every
 * detached Linux GPG `.asc`. The attest stage then adds the supplements.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedUploadNames(version) {
  return [
    ...expectedStagedNames(version),
    ...(channelOf(version) === "nightly" ? [] : expectedHeadlessCliNames(version)),
    ...(channelOf(version) === "nightly" ? [] : expectedSuiteArchiveNames(version)),
    updateMetaName(version),
    ...expectedSignatureNames(version),
    ...expectedGpgSignatureNames(version),
  ].sort();
}

/**
 * Verifies the cross-file contract aligning `DEFAULT_OCI_IMAGE`,
 * `.github/workflows/headless-release.yml` OCI tag rules,
 * `.github/workflows/release.yml` unified Linux musl `waylode-suite-*` assets,
 * `scripts/cloud/bootstrap.sh`, `scripts/cloud/cloud-init.yaml`,
 * `Containerfile.headless`, and `sidecar-pins.json`.
 *
 * @param {string} [repoRoot]
 * @returns {{ ok: boolean, violations: string[] }}
 */
export function inspectHeadlessProvisioningContract(repoRoot = REPO_ROOT) {
  /** @type {string[]} */
  const violations = [];
  /** @param {string} rel */
  const readText = (rel) => {
    const full = path.join(repoRoot, rel);
    if (!existsSync(full)) {
      violations.push(`missing required file: ${rel}`);
      return "";
    }
    return readFileSync(full, "utf8");
  };

  const cloudRs = readText("src-tauri/src/runner/cloud.rs");
  const provisionRs = readText("src-tauri/src/runner/provision.rs");
  const headlessWf = readText(".github/workflows/headless-release.yml");
  const headlessPrWf = readText(".github/workflows/headless-pr.yml");
  const releaseWf = readText(".github/workflows/release.yml");
  const bootstrapSh = readText("scripts/cloud/bootstrap.sh");
  const cloudInitYaml = readText("scripts/cloud/cloud-init.yaml");
  const containerfile = readText("Containerfile.headless");
  const sidecarPinsRaw = readText("sidecar-pins.json");

  const defaultImageMatch = /pub const DEFAULT_OCI_IMAGE:\s*&str\s*=\s*"([^"]+)";/.exec(cloudRs);
  if (!defaultImageMatch) {
    violations.push("src-tauri/src/runner/cloud.rs missing DEFAULT_OCI_IMAGE constant");
  } else {
    const defaultImage = defaultImageMatch[1];
    if (!provisionRs.includes(defaultImage)) {
      violations.push(`src-tauri/src/runner/provision.rs does not reference DEFAULT_OCI_IMAGE (${defaultImage})`);
    }
    const [imageRepo, imageTag] = defaultImage.split(":");
    if (imageTag !== "latest") {
      violations.push(`DEFAULT_OCI_IMAGE must use :latest tag (got ${defaultImage})`);
    }
    if (!headlessWf.includes(`images: ${imageRepo}`)) {
      violations.push(`.github/workflows/headless-release.yml images does not match DEFAULT_OCI_IMAGE repo (${imageRepo})`);
    }
    if (!headlessWf.includes(`subject-name: ${imageRepo}`)) {
      violations.push(`.github/workflows/headless-release.yml must attest build provenance for ${imageRepo}`);
    }
  }

  // headless-release.yml: tag-only release workflow publishing :latest on stable refs/tags/v*
  // (excluding prereleases with `-`, never gated on is_default_branch), attesting build provenance,
  // build/sign/publish static Linux musl waylode-suite archives with tag-commit verification, and
  // without retired gnu archive uploads.
  if (/^\s*pull_request:/m.test(headlessWf)) {
    violations.push(".github/workflows/headless-release.yml must not trigger on pull_request");
  }
  if (headlessWf.includes("{{is_default_branch}}")) {
    violations.push(".github/workflows/headless-release.yml must not gate :latest on {{is_default_branch}}");
  }
  if (!headlessWf.includes("type=semver,pattern={{version}}") || !headlessWf.includes("type=semver,pattern={{major}}.{{minor}}")) {
    violations.push(".github/workflows/headless-release.yml must publish semver {{version}} and {{major}}.{{minor}} tags");
  }
  if (!/type=raw,value=latest,enable=\$\{\{[^\n]*refs\/tags\/v[^\n]*!contains\(github\.ref_name,\s*'-'\)/.test(headlessWf)) {
    violations.push(".github/workflows/headless-release.yml must enable :latest on stable refs/tags/v* tags excluding prereleases");
  }
  if (
    !headlessWf.includes("uses: actions/attest-build-provenance@") ||
    !headlessWf.includes("subject-digest: ${{ steps.build.outputs.digest }}")
  ) {
    violations.push(".github/workflows/headless-release.yml must attest the pushed image digest with actions/attest-build-provenance");
  }
  if (headlessWf.includes("waylode-headless-*.tar.gz") || headlessWf.includes("package-headless-linux.sh")) {
    violations.push(".github/workflows/headless-release.yml must not upload redundant gnu archives");
  }
  if (!headlessWf.includes('ASSET="waylode-suite-${VERSION}-${TARGET}.${ARCHIVE_EXT}"')) {
    violations.push(".github/workflows/headless-release.yml does not package waylode-suite-${VERSION}-${TARGET}.${ARCHIVE_EXT}");
  }
  if (!headlessWf.includes("scripts/start-packed-programs.sh")) {
    violations.push(".github/workflows/headless-release.yml must run scripts/start-packed-programs.sh smoke test");
  }
  if (!headlessWf.includes("environment: release-signing") || !headlessWf.includes("GPG_PRIVATE_KEY") || !headlessWf.includes("docs/security/WAYLODE_RELEASE_GPG.asc")) {
    violations.push(".github/workflows/headless-release.yml must sign SHA256SUMS in environment release-signing and verify against docs/security/WAYLODE_RELEASE_GPG.asc");
  }
  if (!headlessWf.includes("git ls-remote --exit-code origin")) {
    violations.push(".github/workflows/headless-release.yml must verify remote refs/tags/<tag> resolves to the preflight commit");
  }

  // headless-pr.yml: read-only pull_request validation of Containerfile.headless.
  if (!/^\s*pull_request:/m.test(headlessPrWf)) {
    violations.push(".github/workflows/headless-pr.yml must trigger on pull_request");
  }
  if (!headlessPrWf.includes("file: Containerfile.headless") || !headlessPrWf.includes("platforms: linux/amd64,linux/arm64")) {
    violations.push(".github/workflows/headless-pr.yml must validate multi-arch Containerfile.headless builds");
  }
  if (!headlessPrWf.includes("push: false")) {
    violations.push(".github/workflows/headless-pr.yml must set push: false");
  }
  if (/:\s*write\b/.test(headlessPrWf)) {
    violations.push(".github/workflows/headless-pr.yml must not grant any write permissions");
  }

  // release.yml and headless-release.yml: static Linux musl waylode-suite archives and SHA256SUMS.
  const linuxMuslTargets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];
  for (const target of linuxMuslTargets) {
    if (!Object.hasOwn(PLATFORM_SUITE_ARCHIVES, target)) {
      violations.push(`PLATFORM_SUITE_ARCHIVES missing Linux musl target ${target}`);
    }
    if (!headlessWf.includes(target)) {
      violations.push(`.github/workflows/headless-release.yml missing Linux musl suite target ${target}`);
    }
    if (!releaseWf.includes(target)) {
      violations.push(`.github/workflows/release.yml missing Linux musl suite target ${target}`);
    }
    if (!bootstrapSh.includes(target)) {
      violations.push(`scripts/cloud/bootstrap.sh missing Linux musl suite target ${target}`);
    }
  }
  const sampleSuite = PLATFORM_SUITE_ARCHIVES["x86_64-unknown-linux-musl"]("1.2.3")[0];
  if (sampleSuite !== "waylode-suite-1.2.3-x86_64-unknown-linux-musl.tar.gz") {
    violations.push(`unexpected suite archive naming: ${sampleSuite}`);
  }
  if (!releaseWf.includes('ASSET="waylode-suite-${VERSION}-${TARGET}.${ARCHIVE_EXT}"')) {
    violations.push(".github/workflows/release.yml does not package waylode-suite-${VERSION}-${TARGET}.${ARCHIVE_EXT}");
  }
  const sampleChecksums = supplementNames("1.2.3").checksums;
  if (sampleChecksums !== "Waylode_1.2.3_SHA256SUMS.txt") {
    violations.push(`unexpected checksums manifest naming: ${sampleChecksums}`);
  }

  // sidecar-pins.json alignment across Containerfile.headless and bootstrap.sh.
  if (sidecarPinsRaw) {
    let pins;
    try {
      pins = JSON.parse(sidecarPinsRaw);
    } catch {
      violations.push("sidecar-pins.json is not valid JSON");
      pins = null;
    }
    if (pins) {
      const hex40 = /^[0-9a-f]{40}$/;
      if (!hex40.test(pins.devmap_rev ?? "") || !hex40.test(pins.dc_compat_rev ?? "") || !hex40.test(pins.manvi_rev ?? "")) {
        violations.push("sidecar-pins.json must pin 40-char lowercase hex revisions for devmap_rev, dc_compat_rev, and manvi_rev");
      } else if (pins.devmap_rev !== pins.dc_compat_rev) {
        violations.push("sidecar-pins.json devmap_rev must match dc_compat_rev");
      } else {
        if (!bootstrapSh.includes(`DEVMAP_VERSION="\${DEVMAP_VERSION:-${pins.devmap_rev}}"`)) {
          violations.push("scripts/cloud/bootstrap.sh default DEVMAP_VERSION does not match sidecar-pins.json devmap_rev");
        }
        if (!bootstrapSh.includes(`MANVI_VERSION="\${MANVI_VERSION:-${pins.manvi_rev}}"`)) {
          violations.push("scripts/cloud/bootstrap.sh default MANVI_VERSION does not match sidecar-pins.json manvi_rev");
        }
      }
    }
  }

  // Containerfile.headless must consume sidecar-pins.json, have no stale v0.3.2 / v0.2.0 defaults,
  // and bundle bubblewrap + passt in its runtime stage (never slirp4netns in any stage).
  if (!containerfile.includes("COPY sidecar-pins.json")) {
    violations.push("Containerfile.headless must copy sidecar-pins.json");
  }
  if (!containerfile.includes("devmap_rev") || !containerfile.includes("manvi_rev")) {
    violations.push("Containerfile.headless must read devmap_rev and manvi_rev from sidecar-pins.json");
  }
  if (/DEVMAP_VERSION=v0\.3\.2|MANVI_VERSION=v0\.2\.0/.test(containerfile)) {
    violations.push("Containerfile.headless must not hardcode stale DEVMAP_VERSION=v0.3.2 or MANVI_VERSION=v0.2.0");
  }
  // `runtime-base` installs the packages and `runtime` copies the programs on top; check both.
  const runtimeStage = containerfile
    .split(/^FROM /m)
    .filter((stage) => /\bAS runtime\b/.test(stage.split("\n")[0] ?? ""))
    .join("");
  if (!/\bbubblewrap\b/.test(runtimeStage) || !/\bpasst\b/.test(runtimeStage)) {
    violations.push("Containerfile.headless runtime stage must install bubblewrap and passt");
  }
  if (!runtimeStage.includes("/usr/bin/bwrap") || !runtimeStage.includes("/usr/bin/pasta")) {
    violations.push("Containerfile.headless runtime stage must verify /usr/bin/bwrap and /usr/bin/pasta");
  }
  if (/\bslirp4netns\b/.test(containerfile)) {
    violations.push("Containerfile.headless must not bundle slirp4netns (Waylode and Manvi use bwrap + pasta)");
  }

  // headless-release.yml must smoke-check /usr/bin/bwrap, /usr/bin/pasta, and wl doctor --json.
  if (
    !headlessWf.includes("/usr/bin/bwrap") ||
    !headlessWf.includes("/usr/bin/pasta") ||
    !headlessWf.includes("wl doctor --json")
  ) {
    violations.push(
      ".github/workflows/headless-release.yml must smoke-check /usr/bin/bwrap, /usr/bin/pasta, and wl doctor --json",
    );
  }

  // runner/cloud.rs must bundle bubblewrap, conditionally install passt, and preserve sudo: false.
  if (!cloudRs.includes('"  - bubblewrap"') || !cloudRs.includes("passt")) {
    violations.push("src-tauri/src/runner/cloud.rs render_cloud_init_user_data must include bubblewrap and conditional passt");
  }
  if (!cloudRs.includes('"    sudo: false"')) {
    violations.push("src-tauri/src/runner/cloud.rs render_cloud_init_user_data must keep sudo: false");
  }

  // bootstrap.sh + cloud-init.yaml suite download, checksums, GPG hook, --from-source bridge, and byte-for-byte parity.
  if (!bootstrapSh.includes('archive="waylode-suite-${VERSION}-${SUITE_TARGET}.tar.gz"')) {
    violations.push("scripts/cloud/bootstrap.sh must download waylode-suite-${VERSION}-${SUITE_TARGET}.tar.gz");
  }
  // A default no release carries makes every unattended install fail, so it follows the
  // tree's own version. A nightly bump leaves it alone: nightlies have no `v` tag.
  const treeVersion = /** @type {{ version?: unknown }} */ (JSON.parse(readText("package.json") || "{}")).version;
  if (typeof treeVersion !== "string") {
    violations.push("package.json has no version");
  } else if (tagForVersion(treeVersion) === `v${treeVersion}` && !bootstrapSh.includes(`WAYLODE_VERSION="\${WAYLODE_VERSION:-v${treeVersion}}"`)) {
    violations.push(`scripts/cloud/bootstrap.sh default WAYLODE_VERSION is not v${treeVersion}, the version in package.json`);
  }
  if (Buffer.byteLength(cloudInitYaml) > 16 * 1024) {
    violations.push("scripts/cloud/cloud-init.yaml is over 16 KiB, the most EC2 accepts as user-data");
  }
  if (!/^\s*-\s*bubblewrap\b/m.test(cloudInitYaml)) {
    violations.push("scripts/cloud/cloud-init.yaml must declare bubblewrap in packages:");
  }
  if (!cloudInitYaml.includes("passt")) {
    violations.push("scripts/cloud/cloud-init.yaml must conditionally install passt in runcmd");
  }
  if (!bootstrapSh.includes('checksums_asset="Waylode_${VERSION}_SHA256SUMS.txt"')) {
    violations.push("scripts/cloud/bootstrap.sh must verify against Waylode_${VERSION}_SHA256SUMS.txt");
  }
  if (!bootstrapSh.includes("${checksums_asset}.asc")) {
    violations.push("scripts/cloud/bootstrap.sh must support optional GPG verification against Waylode_${VERSION}_SHA256SUMS.txt.asc");
  }
  if (!bootstrapSh.includes("./cmd/manvi-proxy-bridge")) {
    violations.push("scripts/cloud/bootstrap.sh --from-source must build ./cmd/manvi-proxy-bridge");
  }
  if (bootstrapSh.includes("waylode-headless-${WAYLODE_VERSION}") || bootstrapSh.includes("devcouncil_${DEVMAP_VERSION}")) {
    violations.push("scripts/cloud/bootstrap.sh must not reference retired gnu or separate DevCouncil archives");
  }

  const yamlLines = cloudInitYaml.split("\n");
  const contentIdx = yamlLines.findIndex((line) => line === "    content: |");
  if (contentIdx === -1) {
    violations.push("scripts/cloud/cloud-init.yaml missing embedded bootstrap.sh content block");
  } else {
    const embedded = [];
    for (const line of yamlLines.slice(contentIdx + 1)) {
      if (line !== "" && !line.startsWith("      ")) break;
      embedded.push(line.slice(6));
    }
    while (embedded.length > 0 && embedded[embedded.length - 1] === "") embedded.pop();
    const source = bootstrapSh.replace(/\n+$/, "").split("\n");
    if (embedded.join("\n") !== source.join("\n")) {
      violations.push("scripts/cloud/cloud-init.yaml embedded bootstrap.sh has drifted from scripts/cloud/bootstrap.sh");
    }
  }

  return { ok: violations.length === 0, violations };
}

/** @param {unknown} error */
function errorMessage(error) {
  return error instanceof Error ? error.message : String(error);
}

/**
 * @typedef {{ name: string, size: number, state: string | null }} ReleaseAsset
 * @typedef {{ ok: boolean, invalid: boolean, version: string | null, expected: string[], actual: string[], violations: string[] }} AssetCheck
 */

/**
 * @param {unknown} value
 * @returns {ReleaseAsset[]}
 */
function parseAssets(value) {
  if (!value || typeof value !== "object") {
    throw new Error("JSON must contain an assets array");
  }
  const container = /** @type {{ assets: unknown[] }} */ (value);
  if (!Array.isArray(container.assets)) throw new Error("JSON must contain an assets array");
  /** @type {ReleaseAsset[]} */
  const assets = [];
  for (const [index, raw] of container.assets.entries()) {
    if (!raw || typeof raw !== "object") throw new Error(`assets[${index}] must be an object`);
    const asset = /** @type {{ name?: unknown, size?: unknown, state?: unknown }} */ (raw);
    if (typeof asset.name !== "string" || asset.name.trim() === "") {
      throw new Error(`assets[${index}].name must be a non-empty string`);
    }
    if (typeof asset.size !== "number" || !Number.isSafeInteger(asset.size) || asset.size <= 0) {
      throw new Error(`assets[${index}] ${JSON.stringify(asset.name)} must have a positive safe integer size`);
    }
    if (asset.state !== "uploaded") {
      throw new Error(`assets[${index}] ${JSON.stringify(asset.name)} is not uploaded (state=${JSON.stringify(asset.state)})`);
    }
    assets.push({
      name: asset.name,
      size: asset.size,
      state: typeof asset.state === "string" ? asset.state : null,
    });
  }
  if (assets.length === 0) throw new Error("assets array is empty");
  return assets;
}

/**
 * @param {{ tag: string, json: string | unknown }} input
 * @returns {AssetCheck}
 */
export function inspectReleaseAssets({ tag, json }) {
  const parsedTag = parseTag(tag);
  if (!parsedTag.ok) {
    return {
      ok: false,
      invalid: true,
      version: null,
      expected: [],
      actual: [],
      violations: [parsedTag.reason],
    };
  }

  let document;
  try {
    document = typeof json === "string" ? JSON.parse(json) : json;
  } catch (error) {
    return {
      ok: false,
      invalid: true,
      version: parsedTag.version,
      expected: expectedAssetNames(parsedTag.version),
      actual: [],
      violations: [`malformed JSON: ${errorMessage(error)}`],
    };
  }

  let assets;
  try {
    assets = parseAssets(document);
  } catch (error) {
    return {
      ok: false,
      invalid: true,
      version: parsedTag.version,
      expected: expectedAssetNames(parsedTag.version),
      actual: [],
      violations: [errorMessage(error)],
    };
  }

  const expected = expectedAssetNames(parsedTag.version);
  const actual = assets.map(({ name }) => name).sort();
  const violations = [];
  const seen = new Set();
  for (const asset of assets) {
    if (seen.has(asset.name)) violations.push(`duplicate: ${asset.name}`);
    seen.add(asset.name);
  }
  if (violations.length > 0) {
    return {
      ok: false,
      invalid: true,
      version: parsedTag.version,
      expected,
      actual,
      violations,
    };
  }
  const actualSet = new Set(actual);
  for (const name of expected) {
    if (!actualSet.has(name)) violations.push(`missing: ${name}`);
  }
  const expectedSet = new Set(expected);
  for (const name of actual) {
    if (!expectedSet.has(name)) violations.push(`unexpected: ${name}`);
  }
  return {
    ok: violations.length === 0,
    invalid: false,
    version: parsedTag.version,
    expected,
    actual,
    violations,
  };
}

/**
 * The executables the app crate builds, read from its Cargo manifest so no
 * second list can drift from it: a sixth `[[bin]]` becomes required here the
 * moment it is declared. Walks lines, not one regex, so the key may sit
 * anywhere in its block and a commented-out block counts for nothing. Reads
 * basic and literal strings, quoted keys and a spaced `[[ bin ]]` header.
 *
 * It fails closed: a binary it cannot read would silently become optional in
 * every bundle, so a `[[bin]]` table without a readable name, an inline
 * `bin = [...]` array or any other `bin` table form it does not parse throws,
 * and so does a manifest that declares no binary at all.
 *
 * @param {string} cargoToml
 * @returns {string[]}
 */
export function declaredBinaryNames(cargoToml) {
  /** @type {string[]} */
  const names = [];
  let inBin = false;
  let atRoot = true;
  /** @type {string | null} */
  let blockName = null;
  const closeBlock = () => {
    if (inBin && blockName === null) throw new Error("Cargo.toml has a [[bin]] table whose name could not be read");
    inBin = false;
    blockName = null;
  };
  for (const raw of cargoToml.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    if (line.startsWith("[")) {
      closeBlock();
      atRoot = false;
      if (/^\[\[\s*(?:bin|"bin"|'bin')\s*\]\]\s*(?:#.*)?$/.test(line)) inBin = true;
      else if (/^\[\[?\s*(?:bin|"bin"|'bin')\s*[.\]]/.test(line)) throw new Error(`Cargo.toml declares binaries as ${line}, which is not understood`);
      continue;
    }
    if (atRoot && /^(?:bin|"bin"|'bin')\s*[.=]/.test(line)) throw new Error("Cargo.toml declares binaries as an inline bin value, which is not understood");
    if (!inBin || !/^(?:name|"name"|'name')\s*=/.test(line)) continue;
    const match = /^(?:name|"name"|'name')\s*=\s*(?:"([^"\\]+)"|'([^']+)')\s*(?:#.*)?$/.exec(line);
    if (!match) throw new Error(`Cargo.toml has a [[bin]] name that could not be read: ${line}`);
    if (blockName !== null) throw new Error("Cargo.toml has a [[bin]] table with two names");
    blockName = match[1] ?? match[2];
    names.push(blockName);
  }
  closeBlock();
  if (names.length === 0) throw new Error("Cargo.toml declares no [[bin]] tables");
  return names;
}

/** Bounds on what one bundle may cost to open. */
const MAX_BUNDLE_BYTES = 512 * 1024 * 1024;
/** The macOS app unpacks to roughly 150 MB or less; this is a gzip-bomb ceiling, not a target. */
const MAX_UNPACKED_BYTES = 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES = 100_000;
const EXTRACT_TIMEOUT_MS = 120_000;

const MACHO_MAGIC_64 = 0xfeedfacf;
const MACHO_FILETYPE_EXECUTE = 2;
const MACHO_CPU_ARM64 = 0x0100000c;
const MACHO_CPU_X86_64 = 0x01000007;
const ELF_MACHINE = { x64: 0x3e, arm64: 0xb7 };
const PE_MACHINE = { x64: 0x8664, arm64: 0xaa64 };
/** The app's main binary; every other `[[bin]]` is an extra the installer lays beside it. */
const MAIN_BINARY = "waylode";

/** The check could not read a bundle at all, which is not the same as reading it and finding it wrong. */
class UnreadableBundle extends Error {}

/** The overall time budget ran out; callers say how far they got. */
export class BudgetExhausted extends Error {}

/**
 * @typedef {{ callTimeout: (capMs: number) => number }} Budget
 */

/**
 * One deadline for a whole check. `callTimeout(cap)` is what one download or
 * 7z call may take: `min(cap, time left)`, and it throws `BudgetExhausted`
 * when nothing is left, so no call starts after the deadline. The clock is a
 * parameter, so a test advances it instead of sleeping.
 *
 * @param {{ totalMs: number, now?: () => number }} options
 * @returns {Budget}
 */
export function createBudget({ totalMs, now = Date.now }) {
  const started = now();
  return {
    callTimeout(capMs) {
      const left = totalMs - (now() - started);
      if (!(left > 0)) throw new BudgetExhausted();
      return Math.min(capMs, left);
    },
  };
}

/**
 * @param {Buffer} block
 * @param {number} start
 * @param {number} length
 * @returns {number}
 */
function tarNumber(block, start, length) {
  const field = block.subarray(start, start + length);
  if (field[0] & 0x80) {
    let value = field[0] & 0x7f;
    for (let index = 1; index < field.length; index += 1) value = value * 256 + field[index];
    if (!Number.isSafeInteger(value)) throw new UnreadableBundle("tar number out of range");
    return value;
  }
  const text = field.toString("latin1").replace(/[\0 ]+$/, "").replace(/^ +/, "");
  if (text === "") return 0;
  if (!/^[0-7]+$/.test(text)) throw new UnreadableBundle("tar number is not octal");
  return parseInt(text, 8);
}

/** @param {Buffer} buffer @param {number} start @param {number} length */
function cString(buffer, start, length) {
  const field = buffer.subarray(start, start + length);
  const end = field.indexOf(0);
  return (end === -1 ? field : field.subarray(0, end)).toString("utf8");
}

/** @param {Buffer} data @returns {Map<string, string>} */
function paxRecords(data) {
  /** @type {Map<string, string>} */
  const records = new Map();
  let offset = 0;
  while (offset < data.length) {
    const space = data.indexOf(0x20, offset);
    const length = space === -1 ? NaN : Number(data.subarray(offset, space).toString("latin1"));
    if (!Number.isSafeInteger(length) || length <= space - offset + 1 || offset + length > data.length || data[offset + length - 1] !== 0x0a) {
      throw new UnreadableBundle("malformed pax record");
    }
    const body = data.subarray(space + 1, offset + length - 1).toString("utf8");
    const equals = body.indexOf("=");
    if (equals === -1) throw new UnreadableBundle("malformed pax record");
    records.set(body.slice(0, equals), body.slice(equals + 1));
    offset += length;
  }
  return records;
}

/**
 * @typedef {{ path: string, type: "file" | "dir" | "symlink" | "hardlink" | "other", mode: number, data: Buffer }} TarEntry
 */

/**
 * Reads a ustar/GNU/pax archive. The path an extractor would write is the one
 * returned: a pax `path` or a GNU `L` long name replaces the header's own name.
 * A size that runs past the archive, a checksum that does not match, or a
 * size on an entry that carries no data refuses the whole archive.
 *
 * @param {Buffer} tar
 * @returns {TarEntry[]}
 */
export function readTar(tar) {
  /** @type {TarEntry[]} */
  const entries = [];
  let offset = 0;
  /** @type {string | null} */
  let longName = null;
  /** @type {Map<string, string> | null} */
  let pax = null;
  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) return entries;
    if (entries.length >= MAX_ARCHIVE_ENTRIES) throw new UnreadableBundle("tar has too many entries");
    const recorded = tarNumber(header, 148, 8);
    let sum = 0;
    for (let index = 0; index < 512; index += 1) sum += index >= 148 && index < 156 ? 0x20 : header[index];
    if (sum !== recorded) throw new UnreadableBundle("tar header checksum mismatch");
    const flag = String.fromCharCode(header[156] || 0x30);
    let size = tarNumber(header, 124, 12);
    // A pax `size` governs the entry that follows its extended header, as it
    // does for an extractor; reading the header's own size there would desync.
    if (pax?.has("size") && !"LKxg".includes(flag)) {
      size = Number(pax.get("size"));
      if (!Number.isSafeInteger(size) || size < 0) throw new UnreadableBundle("pax size is not a number");
    }
    const carriesData = "0 7 L K x g".split(" ").includes(flag);
    if (!carriesData && size !== 0) throw new UnreadableBundle(`tar ${flag} entry has a size`);
    const start = offset + 512;
    if (carriesData && start + size > tar.length) throw new UnreadableBundle("tar entry runs past the archive");
    const data = carriesData ? tar.subarray(start, start + size) : tar.subarray(start, start);
    offset = start + Math.ceil(size / 512) * 512;
    if (flag === "L") { longName = cString(data, 0, data.length); continue; }
    if (flag === "K" || flag === "g") continue;
    if (flag === "x") { pax = paxRecords(data); continue; }
    const magic = header.subarray(257, 263).toString("latin1");
    let name = cString(header, 0, 100);
    if (magic === "ustar\0" && header[345] !== 0) name = `${cString(header, 345, 155)}/${name}`;
    if (longName !== null) name = longName;
    if (pax?.has("path")) name = pax.get("path") ?? name;
    longName = null;
    pax = null;
    /** @type {TarEntry["type"]} */
    const type = flag === "0" || flag === "7" ? "file" : flag === "5" ? "dir" : flag === "2" ? "symlink" : flag === "1" ? "hardlink" : "other";
    entries.push({ path: name, type, mode: tarNumber(header, 100, 8), data });
  }
  throw new UnreadableBundle("tar has no end-of-archive marker");
}

/**
 * Returns the `data.tar.gz` and `control.tar.gz` members of a Debian package.
 * Another compression for either is a layout this check cannot open, so it
 * refuses rather than passing a package it did not read.
 *
 * @param {Buffer} deb
 * @returns {{ data: Buffer, control: Buffer }}
 */
export function readDebMembers(deb) {
  if (deb.subarray(0, 8).toString("latin1") !== "!<arch>\n") throw new UnreadableBundle("not an ar archive");
  /** @type {Buffer | null} */
  let data = null;
  /** @type {Buffer | null} */
  let control = null;
  let offset = 8;
  while (offset + 60 <= deb.length) {
    const header = deb.subarray(offset, offset + 60);
    if (header.subarray(58, 60).toString("latin1") !== "`\n") throw new UnreadableBundle("ar member header is damaged");
    const name = header.subarray(0, 16).toString("latin1").trim().replace(/\/$/, "");
    const sizeText = header.subarray(48, 58).toString("latin1").trim();
    if (!/^\d+$/.test(sizeText)) throw new UnreadableBundle("ar member size is not decimal");
    const size = Number(sizeText);
    const start = offset + 60;
    if (start + size > deb.length) throw new UnreadableBundle("ar member runs past the archive");
    if (name.startsWith("#1/")) throw new UnreadableBundle("ar BSD long member names are not supported");
    if (name.startsWith("data.tar")) {
      if (name !== "data.tar.gz") throw new UnreadableBundle(`deb data member is ${name}; only data.tar.gz can be opened`);
      if (data) throw new UnreadableBundle("deb has two data members");
      data = deb.subarray(start, start + size);
    } else if (name.startsWith("control.tar")) {
      if (name !== "control.tar.gz") throw new UnreadableBundle(`deb control member is ${name}; only control.tar.gz can be opened`);
      if (control) throw new UnreadableBundle("deb has two control members");
      control = deb.subarray(start, start + size);
    }
    offset = start + size + (size % 2);
  }
  if (!data) throw new UnreadableBundle("deb has no data.tar.gz member");
  if (!control) throw new UnreadableBundle("deb has no control.tar.gz member");
  return { data, control };
}

/**
 * Returns the one `data.tar.gz` member of a Debian package.
 *
 * @param {Buffer} deb
 * @returns {Buffer}
 */
export function readDebData(deb) {
  return readDebMembers(deb).data;
}

/** Expected macOS bundle identifier (`src-tauri/tauri.conf.json > identifier`). */
export const EXPECTED_BUNDLE_IDENTIFIER = "dev.vbcr.waylode";

/**
 * Read `<key>K</key><string>V</string>` pairs out of an XML `Info.plist`.
 *
 * @param {string} xml
 * @returns {Map<string, string>}
 */
export function parsePlistStrings(xml) {
  /** @type {Map<string, string>} */
  const map = new Map();
  const re = /<key>\s*([^<\s]+)\s*<\/key>\s*<string>([^<]*)<\/string>/g;
  for (const match of xml.matchAll(re)) {
    map.set(match[1], match[2].trim());
  }
  return map;
}

/** Expected Debian package name (`src-tauri/tauri.conf.json > productName`, lowercased). */
export const EXPECTED_DEB_PACKAGE = "waylode";

/**
 * Validate `CFBundleShortVersionString`, `CFBundleVersion`, and `CFBundleIdentifier`
 * in an XML `Info.plist`.
 *
 * Both version keys carry the release version verbatim, prerelease suffix included:
 * the pinned bundler (`@tauri-apps/cli` 2.13.0) writes `tauri.conf.json > version` to
 * `CFBundleVersion` because the config sets no `bundle > macOS > bundleVersion`
 * (Tauri v2 config reference: `version` "is used as the default CFBundleVersion").
 * Measured on real bundles: 0.2.0-beta.1 (three builds) and 0.2.0-beta.2 carry the
 * suffixed value in both keys. Apple documents period-separated integers for
 * `CFBundleVersion`; this app ships ad-hoc signed outside the App Store, and
 * nothing here enforces that. If the config ever sets `bundleVersion`, this
 * expectation must follow it.
 *
 * @param {string} plistText
 * @param {{ expectedVersion?: string, expectedIdentifier?: string }} expected
 * @returns {string[]}
 */
export function judgeInfoPlist(plistText, { expectedVersion, expectedIdentifier }) {
  /** @type {string[]} */
  const violations = [];
  const fields = parsePlistStrings(plistText);
  if (expectedVersion !== undefined) {
    const got = fields.get("CFBundleShortVersionString");
    if (got !== expectedVersion) {
      violations.push(`plist-version: expected ${expectedVersion}, found ${got ?? "<missing>"}`);
    }
    const gotBundle = fields.get("CFBundleVersion");
    if (gotBundle !== expectedVersion) {
      violations.push(`plist-bundle-version: expected ${expectedVersion}, found ${gotBundle ?? "<missing>"}`);
    }
  }
  if (expectedIdentifier !== undefined) {
    const got = fields.get("CFBundleIdentifier");
    if (got !== expectedIdentifier) {
      violations.push(`plist-identifier: expected ${expectedIdentifier}, found ${got ?? "<missing>"}`);
    }
  }
  return violations;
}

/**
 * Parse top-level `Key: Value` fields from a Debian `control` file.
 *
 * @param {string} controlText
 * @returns {Map<string, string>}
 */
export function parseDebControlFields(controlText) {
  /** @type {Map<string, string>} */
  const fields = new Map();
  for (const rawLine of controlText.split(/\r?\n/)) {
    const match = /^([A-Za-z0-9-]+):\s*(\S+)\s*$/.exec(rawLine);
    if (match) fields.set(match[1], match[2]);
  }
  return fields;
}

/**
 * Extract `Version:` from a Debian `control` file.
 *
 * @param {string} controlText
 * @returns {string | null}
 */
export function parseDebControlVersion(controlText) {
  return parseDebControlFields(controlText).get("Version") ?? null;
}

/**
 * Validate the `control` file inside a `.deb`'s `control.tar.gz` carries
 * matching `Package`, `Version`, and `Architecture` fields.
 *
 * @param {TarEntry[]} entries
 * @param {string} expectedVersion
 * @param {"x64" | "arm64"} arch
 * @returns {string[]}
 */
function judgeDebControl(entries, expectedVersion, arch) {
  const found = entries.filter((entry) => normalizeTarPath(entry.path) === "control");
  if (found.length === 0) return ["missing: deb control"];
  if (found.length > 1) return ["duplicate: deb control"];
  const [entry] = found;
  if (entry.type !== "file" || entry.data.length === 0) return ["invalid: deb control"];
  const fields = parseDebControlFields(entry.data.toString("utf8"));
  /** @type {string[]} */
  const violations = [];
  const gotPkg = fields.get("Package");
  if (gotPkg !== EXPECTED_DEB_PACKAGE) {
    violations.push(`deb-package: expected ${EXPECTED_DEB_PACKAGE}, found ${gotPkg ?? "<missing>"}`);
  }
  const gotVersion = fields.get("Version");
  if (gotVersion !== expectedVersion) {
    violations.push(`deb-version: expected ${expectedVersion}, found ${gotVersion ?? "<missing>"}`);
  }
  const expectedDebArch = arch === "arm64" ? "arm64" : "amd64";
  const gotArch = fields.get("Architecture");
  if (gotArch !== expectedDebArch) {
    violations.push(`deb-arch: expected ${expectedDebArch}, found ${gotArch ?? "<missing>"}`);
  }
  return violations;
}

/**
 * Validate `Waylode.app/Contents/Info.plist` inside a macOS `.app.tar.gz`.
 *
 * @param {TarEntry[]} entries
 * @param {string} expectedVersion
 * @param {string} expectedIdentifier
 * @returns {string[]}
 */
function judgeTarPlist(entries, expectedVersion, expectedIdentifier) {
  const found = entries.filter((entry) => normalizeTarPath(entry.path) === "Waylode.app/Contents/Info.plist");
  if (found.length === 0) return ["missing: Contents/Info.plist"];
  if (found.length > 1) return ["duplicate: Contents/Info.plist"];
  const [entry] = found;
  if (entry.type === "symlink") return ["symlink: Contents/Info.plist"];
  if (entry.type === "hardlink") return ["hardlink: Contents/Info.plist"];
  if (entry.type !== "file") return ["not-regular: Contents/Info.plist"];
  if (entry.data.length === 0) return ["empty: Contents/Info.plist"];
  return judgeInfoPlist(entry.data.toString("utf8"), { expectedVersion, expectedIdentifier });
}

/** @param {string} entryPath @returns {string} */
function normalizeTarPath(entryPath) {
  return entryPath.replace(/^(?:\.\/)+/, "").replace(/\/+$/, "");
}

/**
 * Violations for one binary found by path in a tar's entries.
 *
 * @param {TarEntry[]} entries
 * @param {string} wanted
 * @param {string} binary
 * @param {(entry: TarEntry) => string | null} judge
 * @returns {string[]}
 */
function judgeTarBinary(entries, wanted, binary, judge) {
  const found = entries.filter((entry) => normalizeTarPath(entry.path) === wanted);
  if (found.length === 0) return [`missing: ${binary}`];
  if (found.length > 1) return [`duplicate: ${binary}`];
  const [entry] = found;
  if (entry.type === "symlink") return [`symlink: ${binary}`];
  if (entry.type === "hardlink") return [`hardlink: ${binary}`];
  if (entry.type !== "file") return [`not-regular: ${binary}`];
  if (entry.data.length === 0) return [`empty: ${binary}`];
  if ((entry.mode & 0o111) === 0) return [`not-executable: ${binary}`];
  const problem = judge(entry);
  return problem ? [`${problem}: ${binary}`] : [];
}

/** @param {TarEntry[]} entries @returns {string[]} */
function unsafeTarPaths(entries) {
  return entries
    .filter((entry) => normalizeTarPath(entry.path).split("/").includes("..") || entry.path.startsWith("/"))
    .map((entry) => `unsafe-path: ${entry.path}`);
}

/**
 * An extractor writes a file named under a symlinked or hard-linked directory
 * through the link, so the binary would not be inside the bundle. Every
 * ancestor of a required path that has an entry of its own must be a real
 * directory; an ancestor with no entry is an implicit directory.
 *
 * @param {TarEntry[]} entries
 * @param {string[]} required  normalized paths of the required binaries
 * @returns {string[]}
 */
function judgeTarParents(entries, required) {
  const parents = new Set(required.flatMap((target) => {
    const parts = target.split("/");
    return parts.slice(0, -1).map((_part, index) => parts.slice(0, index + 1).join("/"));
  }));
  return entries
    .filter((entry) => entry.type !== "dir" && parents.has(normalizeTarPath(entry.path)))
    .map((entry) => `${entry.type}-parent: ${normalizeTarPath(entry.path)} is not a directory`);
}

/**
 * @param {TarEntry[]} entries
 * @returns {string[]}
 */
function judgeTarSourceMaps(entries) {
  /** @type {string[]} */
  const found = [];
  for (const entry of entries) {
    const normalized = normalizeTarPath(entry.path);
    if (isSourceMapPath(normalized)) {
      found.push(`sourcemap: ${normalized}`);
    } else if (
      entry.type === "file"
      && SOURCE_MAP_SCANNED_EXTENSIONS.has(path.extname(normalized).toLowerCase())
      && hasSourceMapComment(normalized, entry.data.toString("utf8"))
    ) {
      found.push(`sourcemap-ref: ${normalized}`);
    }
  }
  return found;
}

/**
 * A released macOS program is a thin 64-bit arm64 executable. A universal file
 * is refused too: it would carry an Intel half nobody built or tested.
 *
 * @param {Buffer} header
 * @returns {string | null}
 */
function judgeArm64MachOHeader(header) {
  const ok = header.length >= 16
    && header.readUInt32LE(0) === MACHO_MAGIC_64
    && header.readUInt32LE(4) === MACHO_CPU_ARM64
    && header.readUInt32LE(12) === MACHO_FILETYPE_EXECUTE;
  return ok ? null : "wrong-arch";
}

/** @param {TarEntry} entry */
function judgeArm64MachO(entry) {
  return judgeArm64MachOHeader(entry.data);
}

/**
 * Checks a Mach-O executable on disk without reading the whole binary into memory.
 * When `requireArm64` is true it must be what a release ships; otherwise a local
 * build for an Intel Mac is accepted as well.
 *
 * @param {string} filePath
 * @param {number} fileSize
 * @param {boolean} requireArm64
 * @returns {string | null}
 */
function judgeMachOFile(filePath, fileSize, requireArm64) {
  const fd = openSync(filePath, "r");
  try {
    const head = Buffer.alloc(Math.min(fileSize, 4096));
    const bytesRead = readSync(fd, head, 0, head.length, 0);
    const sample = head.subarray(0, bytesRead);
    if (judgeArm64MachOHeader(sample) === null) return null;
    if (
      !requireArm64
      && sample.length >= 16
      && sample.readUInt32LE(0) === MACHO_MAGIC_64
      && sample.readUInt32LE(4) === MACHO_CPU_X86_64
      && sample.readUInt32LE(12) === MACHO_FILETYPE_EXECUTE
    ) {
      return null;
    }
    return "wrong-arch";
  } finally {
    closeSync(fd);
  }
}

/** @param {"x64" | "arm64"} arch @returns {(entry: TarEntry) => string | null} */
function judgeElf(arch) {
  return ({ data }) => {
    const ok = data.length >= 20 && data.readUInt32BE(0) === 0x7f454c46 && data[4] === 2 && data[5] === 1 &&
      data.readUInt16LE(18) === ELF_MACHINE[arch];
    return ok ? null : "wrong-arch";
  };
}

/**
 * Reads the PE machine of a file on disk without loading it.
 *
 * @param {string} file
 * @returns {number | null}
 */
function peMachine(file) {
  const fd = openSync(file, "r");
  try {
    const head = Buffer.alloc(64);
    if (readSync(fd, head, 0, 64, 0) < 64 || head.readUInt16BE(0) !== 0x4d5a) return null;
    const lfanew = head.readUInt32LE(0x3c);
    const nt = Buffer.alloc(6);
    if (lfanew > 0x10_0000 || readSync(fd, nt, 0, 6, lfanew) < 6 || nt.readUInt32BE(0) !== 0x50450000) return null;
    return nt.readUInt16LE(4);
  } finally {
    closeSync(fd);
  }
}

/** Environment names that carry a credential, by the conventions CI and `gh` use. */
const CREDENTIAL_ENV = /TOKEN|SECRET|PASSWORD|CREDENTIAL/i;

/**
 * The environment for a tool that parses untrusted bytes. The verify job runs
 * with `GH_TOKEN` set for `gh`; 7-Zip needs no credential, so a parser bug an
 * installer can reach must not find one in its environment.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {NodeJS.ProcessEnv}
 */
export function credentialFreeEnv(env) {
  return Object.fromEntries(Object.entries(env).filter(([name]) => !CREDENTIAL_ENV.test(name)));
}

/**
 * Extracts a Windows installer with 7-Zip, which opens both MSI and NSIS and
 * ships on the runner image the release `verify` job uses. A missing `7z`
 * throws, so it can never read as an installer that held everything.
 *
 * 7-Zip has no switch that caps what it writes, and its extraction path
 * handling is not a documented guarantee (`7z --help` lists no such option;
 * `-spf` only widens paths). So the archive is listed first (`l -slt`, which
 * also lists what an MSI's embedded CAB holds), and extraction starts only if
 * every entry's path stays inside the output directory and the declared sizes
 * fit `maxBytes`. `inspectWindowsInstaller` then checks what was actually
 * written.
 *
 * Each 7z call gets `min(per-call cap, what is left of the budget)`, and a
 * call that the clamped limit kills is reported as the budget running out.
 *
 * @param {string} archive
 * @param {string} outDir
 * @param {{ format: "msi" | "nsis", maxBytes?: number, budget?: Budget }} options
 */
export function extractWithSevenZip(archive, outDir, { format, maxBytes = MAX_UNPACKED_BYTES, budget }) {
  /** @param {string[]} args @param {import("node:child_process").SpawnSyncOptionsWithStringEncoding} spawnOptions */
  const sevenZip = (args, spawnOptions) => {
    const timeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
    const result = spawnSync("7z", args, { ...spawnOptions, env: credentialFreeEnv(process.env), timeout });
    if (result.error) {
      if (timeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (result.error).code === "ETIMEDOUT") throw new BudgetExhausted();
      throw new UnreadableBundle(`7z could not run: ${result.error.message}`);
    }
    return result;
  };
  const listing = sevenZip(["l", "-slt", "-bd", archive], { encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
  if (listing.status !== 0) throw new UnreadableBundle(`7z could not list the installer (exit ${listing.status}): ${(listing.stderr || listing.stdout).trim().slice(-300)}`);
  checkSevenZipListing(listing.stdout, maxBytes, format);
  // -aou keeps a second entry of the same name beside the first (as `name_1`)
  // instead of overwriting it, so a duplicate is visible in the output.
  const result = sevenZip(["x", "-aou", "-bd", "-bso0", "-bsp0", `-o${outDir}`, archive], {
    stdio: ["ignore", "ignore", "pipe"], encoding: "utf8", maxBuffer: 1024 * 1024,
  });
  if (result.status !== 0) throw new UnreadableBundle(`7z exited ${result.status}: ${(result.stderr ?? "").trim().slice(0, 300)}`);
}

/** What `7z l -slt` prints as `Type =` for each installer kind: an MSI is a Compound file holding a Cab. */
const SEVEN_ZIP_TYPES = Object.freeze({ msi: ["Compound", "Msi", "Cab"], nsis: ["Nsis"] });

/**
 * Judges a `7z l -slt` listing. Before the last `----------` line it is the
 * archive's own header: every `Type` must be one this installer kind opens as,
 * so a tar or zip renamed `.msi` is refused rather than extracted. After it,
 * each entry must not be a symlink or hardlink, must have no absolute or
 * drive-letter path or `..` segment, and the declared sizes must total at most
 * `maxBytes`.
 *
 * @param {string} listing
 * @param {number} maxBytes
 * @param {"msi" | "nsis"} format
 */
export function checkSevenZipListing(listing, maxBytes, format) {
  const marker = listing.lastIndexOf("\n----------\n");
  if (marker === -1) throw new UnreadableBundle("7z listing has no entries");
  const types = [...listing.slice(0, marker).matchAll(/^Type = (.*)$/gm)].map((match) => match[1].trim());
  const allowed = SEVEN_ZIP_TYPES[format];
  if (types.length === 0 || !types.every((type) => allowed.includes(type))) {
    throw new UnreadableBundle(`7z opens this ${format} installer as ${types.join(", ") || "nothing"}, not ${allowed.join("/")}`);
  }
  let total = 0;
  let entries = 0;
  for (const block of listing.slice(marker + "\n----------\n".length).split(/\r?\n\r?\n/)) {
    const fields = new Map(block.split(/\r?\n/).map((line) => /^([^=]+?) = (.*)$/.exec(line)).filter((match) => match !== null).map((match) => [match[1], match[2]]));
    const entryPath = fields.get("Path");
    if (entryPath === undefined) continue;
    entries += 1;
    if (entries > MAX_ARCHIVE_ENTRIES) throw new UnreadableBundle("installer lists too many files");
    if (fields.get("Symbolic Link") || fields.get("Hard Link") || /^l/.test(fields.get("Mode") ?? "")) {
      throw new UnreadableBundle(`installer holds a link, which is not extracted: ${entryPath}`);
    }
    if (/^(?:[\\/]|[A-Za-z]:)/.test(entryPath) || entryPath.split(/[\\/]/).includes("..")) {
      throw new UnreadableBundle(`installer holds a path that leaves the output directory: ${entryPath}`);
    }
    const size = fields.get("Size");
    // An entry whose size 7z does not know (it prints `Size = `) adds nothing
    // here; the walk after extraction bounds what was actually written.
    if (size !== undefined && size !== "") {
      if (!/^\d+$/.test(size)) throw new UnreadableBundle(`7z listing has a size that is not a number: ${size}`);
      total += Number(size);
      if (total > maxBytes) throw new UnreadableBundle(`installer declares more than ${maxBytes} bytes unpacked`);
    }
  }
  if (entries === 0) throw new UnreadableBundle("7z listing has no entries");
}

/**
 * @typedef {{ name: string, full: string, symlink: boolean, hardlink: boolean, size: number, regular: boolean, dir: boolean, mode: number }} WalkedEntry
 */

/**
 * Every entry under `root`, by `lstat`: a symlink is never followed, so the
 * walk stays strictly inside `root`.
 *
 * @param {string} root
 * @param {string} [tooManyMessage]
 * @returns {WalkedEntry[]}
 */
function walkExtracted(root, tooManyMessage = "installer unpacks to too many files") {
  /** @type {WalkedEntry[]} */
  const found = [];
  const pending = [root];
  while (pending.length > 0) {
    const dir = /** @type {string} */ (pending.pop());
    for (const item of readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))) {
      const full = path.join(dir, item.name);
      const stat = lstatSync(full);
      const isDir = stat.isDirectory();
      found.push({
        name: item.name,
        full,
        symlink: stat.isSymbolicLink(),
        hardlink: stat.isFile() && stat.nlink > 1,
        size: isDir ? 0 : stat.size,
        regular: stat.isFile(),
        dir: isDir,
        mode: stat.mode,
      });
      if (found.length > MAX_ARCHIVE_ENTRIES) throw new UnreadableBundle(tooManyMessage);
      if (isDir) pending.push(full);
    }
  }
  return found;
}

/**
 * Enforces an unpacked byte ceiling and verifies no symlink points outside `root`.
 *
 * @param {WalkedEntry[]} entries
 * @param {string} root
 * @param {number} maxBytes
 * @param {string} subject
 */
function checkExtractedBoundsAndLinks(entries, root, maxBytes, subject) {
  const total = entries.reduce((sum, entry) => sum + (entry.regular ? entry.size : 0), 0);
  if (total > maxBytes) throw new UnreadableBundle(`${subject} unpacked to ${total} bytes, over the ${maxBytes} bound`);
  for (const entry of entries) {
    if (!entry.symlink) continue;
    const target = path.resolve(path.dirname(entry.full), readlinkSync(entry.full));
    if (target !== root && !target.startsWith(root + path.sep)) {
      throw new UnreadableBundle(`${subject} left a link pointing outside its directory: ${entry.name}`);
    }
  }
}

/**
 * Flags any `.map` entry, `.js`/`.mjs`/`.cjs`/`.css` `sourceMappingURL` comment,
 * or (for WiX MSIs whose CAB IDs erase filenames) Source Map v3 JSON payload.
 *
 * @param {WalkedEntry[]} entries
 * @param {string} root
 * @param {{ detectWixMapJson?: boolean }} [options]
 * @returns {string[]}
 */
function judgeExtractedSourceMaps(entries, root, { detectWixMapJson = false } = {}) {
  /** @type {string[]} */
  const violations = [];
  const withRel = entries
    .map((entry) => ({ entry, rel: path.relative(root, entry.full).split(path.sep).join("/") }))
    .sort((a, b) => (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  for (const { entry, rel } of withRel) {
    if (isSourceMapPath(rel)) {
      violations.push(`sourcemap: ${rel}`);
    } else if (entry.regular && !entry.symlink) {
      if (SOURCE_MAP_SCANNED_EXTENSIONS.has(path.extname(rel).toLowerCase())) {
        if (hasSourceMapComment(rel, readFileSync(entry.full, "utf8"))) violations.push(`sourcemap-ref: ${rel}`);
      } else if (
        detectWixMapJson
        && /^PathFile_I[0-9a-f]{32}(?:_\d+)?$/i.test(entry.name)
        && entry.size >= 2
        && entry.size <= 64 * 1024 * 1024
        && isSourceMapDocument(readFileSync(entry.full))
      ) {
        violations.push(`sourcemap: ${rel}`);
      }
    }
  }
  return violations;
}

/**
 * @param {unknown} binaries
 */
function validateBinaries(binaries) {
  if (!Array.isArray(binaries) || binaries.length === 0 || !binaries.every((name) => typeof name === "string" && /^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(name))) {
    throw new Error("binaries must be a non-empty list of binary names");
  }
  if (new Set(binaries).size !== binaries.length) throw new Error("binaries contains duplicate binary names");
  if (!binaries.includes(MAIN_BINARY)) throw new Error(`binaries must include the main binary ${MAIN_BINARY}`);
}

/**
 * The File Id the WiX template gives each binary. The main binary is `Path`;
 * every other `[[bin]]` is `Bin_<name>` with `-` as `_` (tauri-bundler's
 * main.wxs; observed on the v1.3.1 MSI as Bin_gitpulse_hook and friends).
 * 7-Zip names an MSI's files by Id, since the real name lives in a table it
 * does not apply.
 *
 * @param {string} binary
 */
function msiFileId(binary) {
  return binary === MAIN_BINARY ? "Path" : `Bin_${binary.replaceAll("-", "_")}`;
}

/**
 * @param {string} archive
 * @param {"msi" | "nsis"} format
 * @param {"x64" | "arm64"} arch
 * @param {string[]} binaries
 * @param {string} workDir
 * @param {Extractor} extract
 * @param {number} maxBytes
 * @param {Budget | undefined} budget
 * @returns {string[]}
 */
function inspectWindowsInstaller(archive, format, arch, binaries, workDir, extract, maxBytes, budget) {
  const outDir = mkdtempSync(path.join(workDir, "unpack-"));
  try {
    extract(archive, outDir, { format, maxBytes, budget });
    const entries = walkExtracted(outDir);
    const root = path.resolve(outDir);
    checkExtractedBoundsAndLinks(entries, root, maxBytes, "extraction");
    const files = entries.filter((entry) => !entry.dir);
    /** @type {string[]} */
    const violations = [];
    const atRoot = new Set(files.filter((file) => path.dirname(file.full) === root).map((file) => file.name));
    for (const binary of binaries) {
      // Both real installers extract with every binary at the root of the
      // tree. A same-named file elsewhere (an NSIS `$PLUGINSDIR` temp file, a
      // plugin resource) is not the installed binary.
      const wanted = format === "msi" ? msiFileId(binary) : `${binary}.exe`;
      const stem = wanted.replace(/\.exe$/, "");
      const renamed = new RegExp(`^${stem.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}_\\d+(?:\\.exe)?$`);
      const file = files.find((candidate) => candidate.full === path.join(root, wanted));
      if (!file) { violations.push(`missing: ${binary}`); continue; }
      if ([...atRoot].some((name) => renamed.test(name))) { violations.push(`duplicate: ${binary}`); continue; }
      if (file.symlink) violations.push(`symlink: ${binary}`);
      else if (!file.regular) violations.push(`not-regular: ${binary}`);
      else if (file.hardlink) violations.push(`hardlink: ${binary}`);
      else if (file.size === 0) violations.push(`empty: ${binary}`);
      else if (peMachine(file.full) !== PE_MACHINE[arch]) violations.push(`wrong-arch: ${binary}`);
    }
    violations.push(...judgeExtractedSourceMaps(entries, root, { detectWixMapJson: format === "msi" }));
    return violations;
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

/**
 * @typedef {(archive: string, outDir: string, options: { format: "msi" | "nsis", maxBytes: number, budget?: Budget }) => void} Extractor
 */

/**
 * @typedef {{ asset: string, format: "app-tar" | "deb" | "msi" | "nsis", arch: "x64" | "arm64" }} BundleSpec
 */

/**
 * The installers whose contents are opened, derived from the release matrix
 * rather than listed again. The dmg, rpm and AppImage are not opened.
 *
 * @param {string} version
 * @returns {BundleSpec[]}
 */
export function bundleSpecs(version) {
  /** @type {BundleSpec[]} */
  const specs = [];
  for (const [platform, names] of Object.entries(PLATFORM_INSTALLERS)) {
    const arch = platform.endsWith("-arm") || platform.startsWith("macos-") ? "arm64" : "x64";
    for (const asset of names(version)) {
      if (asset.endsWith(".app.tar.gz")) specs.push({ asset, format: "app-tar", arch });
      else if (asset.endsWith(".deb")) specs.push({ asset, format: "deb", arch });
      else if (asset.endsWith(".msi")) specs.push({ asset, format: "msi", arch });
      else if (asset.endsWith("-setup.exe")) specs.push({ asset, format: "nsis", arch });
    }
  }
  return specs;
}

/**
 * @param {string} version
 * @param {number} opened
 */
function coverageSummary(version, opened) {
  const all = expectedInstallerNames(version);
  const openedNames = new Set(bundleSpecs(version).map((spec) => spec.asset));
  const unique = [...new Set(all.filter((name) => !openedNames.has(name)).map((name) => name.slice(name.lastIndexOf(".") + 1)))].sort();
  const list = unique.length > 1 ? `${unique.slice(0, -1).join(", ")} and ${unique[unique.length - 1]}` : unique.join("");
  return `opened ${opened} of ${all.length} installers; ${list} are not opened`;
}

/**
 * @typedef {{ ok: boolean, invalid: boolean, violations: string[], opened: string[], coverage: string }} ContentCheck
 */

/**
 * Opens each bundled installer in `files` (asset name to a local path) and
 * requires every declared binary inside, of the right architecture. Iterates
 * the expected assets, so an installer that was not provided is a violation,
 * not a skipped row. A bundle that cannot be read at all sets `invalid`.
 *
 * `budget` is the overall deadline shared with the downloads: every 7z call
 * draws its timeout from it, and when it runs out the check stops, reports
 * `bundle check budget exhausted after N of M bundles` and is `invalid`.
 *
 * @param {{ version: string, binaries: string[], files: Record<string, string | undefined>, workDir?: string, extract?: Extractor, maxUnpackedBytes?: number, budget?: Budget }} input
 * @returns {ContentCheck}
 */
export function inspectBundleContents({ version, binaries, files, workDir, extract = extractWithSevenZip, maxUnpackedBytes = MAX_UNPACKED_BYTES, budget }) {
  validateBinaries(binaries);
  if (new Set(binaries.map(msiFileId)).size !== binaries.length) throw new Error("two binaries share one MSI file id");
  const root = workDir ?? mkdtempSync(path.join(tmpdir(), "bundle-check-"));
  /** @type {string[]} */
  const violations = [];
  /** @type {string[]} */
  const opened = [];
  let invalid = false;
  try {
    const specs = bundleSpecs(version);
    for (const spec of specs) {
      const file = files[spec.asset];
      if (!file) { violations.push(`missing: ${spec.asset} was not provided for inspection`); continue; }
      try {
        const size = statSync(file).size;
        if (size === 0 || size > MAX_BUNDLE_BYTES) throw new UnreadableBundle(`bundle size ${size} is outside 1..${MAX_BUNDLE_BYTES}`);
        /** @type {string[]} */
        let found;
        if (spec.format === "app-tar" || spec.format === "deb") {
          const archive = readFileSync(file);
          if (spec.format === "deb") {
            const { data: packedData, control: packedControl } = readDebMembers(archive);
            const entries = readTar(gunzipSync(packedData, { maxOutputLength: maxUnpackedBytes }));
            const controlEntries = readTar(gunzipSync(packedControl, { maxOutputLength: Math.min(maxUnpackedBytes, 16 * 1024 * 1024) }));
            const wanted = binaries.map((binary) => `usr/bin/${binary}`);
            found = [
              ...unsafeTarPaths(entries),
              ...unsafeTarPaths(controlEntries),
              ...judgeTarParents(entries, wanted),
              ...judgeTarSourceMaps(entries),
              ...judgeDebControl(controlEntries, version, /** @type {"x64" | "arm64"} */ (spec.arch)),
            ];
            for (const [index, binary] of binaries.entries()) {
              found.push(...judgeTarBinary(entries, wanted[index], binary, judgeElf(/** @type {"x64" | "arm64"} */ (spec.arch))));
            }
          } else {
            const entries = readTar(gunzipSync(archive, { maxOutputLength: maxUnpackedBytes }));
            const wanted = binaries.map((binary) => `Waylode.app/Contents/MacOS/${binary}`);
            found = [
              ...unsafeTarPaths(entries),
              ...judgeTarParents(entries, [...wanted, "Waylode.app/Contents/Info.plist"]),
              ...judgeTarPlist(entries, version, EXPECTED_BUNDLE_IDENTIFIER),
              ...judgeTarSourceMaps(entries),
            ];
            for (const [index, binary] of binaries.entries()) {
              found.push(...judgeTarBinary(entries, wanted[index], binary, judgeArm64MachO));
            }
          }
        } else {
          found = inspectWindowsInstaller(file, spec.format, /** @type {"x64" | "arm64"} */ (spec.arch), binaries, root, extract, maxUnpackedBytes, budget);
        }
        opened.push(spec.asset);
        violations.push(...found.map((violation) => `${spec.asset}: ${violation}`));
      } catch (error) {
        invalid = true;
        if (error instanceof BudgetExhausted) {
          violations.push(`bundle check budget exhausted after ${opened.length} of ${specs.length} bundles`);
          break;
        }
        violations.push(`${spec.asset}: cannot be opened: ${errorMessage(error)}`);
      }
    }
  } finally {
    if (!workDir) rmSync(root, { recursive: true, force: true });
  }
  return { ok: !invalid && violations.length === 0, invalid, violations, opened, coverage: coverageSummary(version, opened.length) };
}

/**
 * Inspects a built macOS `.app` directory on disk: requires `Contents/Info.plist`
 * (and verifies `CFBundleShortVersionString` / `CFBundleIdentifier` when provided),
 * every declared `[[bin]]` as an executable Mach-O under `Contents/MacOS/`, and no
 * `.map` files or `sourceMappingURL` references anywhere inside the bundle.
 *
 * @param {{ appPath: string, binaries: string[], requireArm64?: boolean, maxUnpackedBytes?: number, expectedVersion?: string, expectedIdentifier?: string }} input
 * @returns {{ ok: boolean, invalid: boolean, violations: string[] }}
 */
export function inspectAppBundle({
  appPath,
  binaries,
  requireArm64 = false,
  maxUnpackedBytes = MAX_UNPACKED_BYTES,
  expectedVersion,
  expectedIdentifier,
}) {
  validateBinaries(binaries);
  if (typeof appPath !== "string" || appPath.trim() === "") throw new Error("appPath must be a non-empty string");
  const root = path.resolve(appPath);
  try {
    const rootStat = lstatSync(root);
    if (rootStat.isSymbolicLink() || !rootStat.isDirectory()) {
      throw new UnreadableBundle(`app bundle ${appPath} is not a directory`);
    }
    const entries = walkExtracted(root, "app bundle has too many files");
    checkExtractedBoundsAndLinks(entries, root, maxUnpackedBytes, "app bundle");
    const byRel = new Map(entries.map((entry) => [path.relative(root, entry.full).split(path.sep).join("/"), entry]));
    /** @type {string[]} */
    const violations = [];
    for (const parentRel of ["Contents", "Contents/MacOS"]) {
      const parent = byRel.get(parentRel);
      if (!parent) { violations.push(`missing: ${parentRel}`); continue; }
      if (!parent.dir) {
        const kind = parent.symlink ? "symlink" : parent.hardlink ? "hardlink" : parent.regular ? "file" : "other";
        violations.push(`${kind}-parent: ${parentRel} is not a directory`);
      }
    }
    const plist = byRel.get("Contents/Info.plist");
    if (!plist) violations.push("missing: Contents/Info.plist");
    else if (plist.symlink) violations.push("symlink: Contents/Info.plist");
    else if (plist.hardlink) violations.push("hardlink: Contents/Info.plist");
    else if (!plist.regular) violations.push("not-regular: Contents/Info.plist");
    else if (plist.size === 0) violations.push("empty: Contents/Info.plist");
    else if (expectedVersion !== undefined || expectedIdentifier !== undefined) {
      violations.push(...judgeInfoPlist(readFileSync(plist.full, "utf8"), { expectedVersion, expectedIdentifier }));
    }

    for (const binary of binaries) {
      const entry = byRel.get(`Contents/MacOS/${binary}`);
      if (!entry) violations.push(`missing: ${binary}`);
      else if (entry.symlink) violations.push(`symlink: ${binary}`);
      else if (entry.hardlink) violations.push(`hardlink: ${binary}`);
      else if (!entry.regular) violations.push(`not-regular: ${binary}`);
      else if (entry.size === 0) violations.push(`empty: ${binary}`);
      else if ((entry.mode & 0o111) === 0) violations.push(`not-executable: ${binary}`);
      else {
        const problem = judgeMachOFile(entry.full, entry.size, requireArm64);
        if (problem) violations.push(`${problem}: ${binary}`);
      }
    }
    violations.push(...judgeExtractedSourceMaps(entries, root));
    return { ok: violations.length === 0, invalid: false, violations };
  } catch (error) {
    return { ok: false, invalid: true, violations: [`cannot be opened: ${errorMessage(error)}`] };
  }
}

/**
 * Checks whether a text payload is a well-formed ASCII-armored detached PGP
 * signature block.
 *
 * @param {string} text
 * @returns {boolean}
 */
export function verifyArmoredPgpSignature(text) {
  if (typeof text !== "string") return false;
  const trimmed = text.trim();
  if (!trimmed.startsWith("-----BEGIN PGP SIGNATURE-----")) return false;
  if (!trimmed.endsWith("-----END PGP SIGNATURE-----")) return false;
  const lines = trimmed.split(/\r?\n/);
  return lines.length >= 4 && lines.some((line) => /^[A-Za-z0-9+/=]{16,}$/.test(line.trim()));
}

/**
 * Checks whether a Windows PE executable buffer carries a non-empty
 * Authenticode Certificate Table (DataDirectory[4]) within file bounds.
 *
 * @param {Buffer} buf
 * @returns {boolean}
 */
export function hasPeAuthenticodeSignature(buf) {
  if (!Buffer.isBuffer(buf) || buf.length < 0x100) return false;
  if (buf[0] !== 0x4d || buf[1] !== 0x5a) return false; // "MZ"
  const peOffset = buf.readUInt32LE(0x3c);
  if (peOffset + 24 > buf.length) return false;
  if (buf.subarray(peOffset, peOffset + 4).toString("latin1") !== "PE\0\0") return false;
  const optOffset = peOffset + 24;
  if (optOffset + 2 > buf.length) return false;
  const magic = buf.readUInt16LE(optOffset);
  // PE32 (0x10b): DataDirectory starts at optOffset + 96; PE32+ (0x20b): optOffset + 112.
  const dataDirOffset = magic === 0x10b ? optOffset + 96 : magic === 0x20b ? optOffset + 112 : -1;
  if (dataDirOffset === -1) return false;
  const securityDirOffset = dataDirOffset + 4 * 8; // IMAGE_DIRECTORY_ENTRY_SECURITY = 4
  if (securityDirOffset + 8 > buf.length) return false;
  const certOffset = buf.readUInt32LE(securityDirOffset);
  const certSize = buf.readUInt32LE(securityDirOffset + 4);
  return certOffset > 0 && certSize >= 8 && certOffset + certSize <= buf.length;
}

/**
 * Whether a PE executable's Authenticode Certificate Table slot
 * (DataDirectory[4]) is empty. Any non-zero offset or size counts as a
 * signature attempt, so a truncated or corrupt signature is never mistaken for
 * "unsigned". Returns null when the buffer is not a PE file this can parse.
 *
 * @param {Buffer} buf
 * @returns {boolean | null}
 */
export function peSecurityDirectoryIsEmpty(buf) {
  if (!Buffer.isBuffer(buf) || buf.length < 0x100) return null;
  if (buf[0] !== 0x4d || buf[1] !== 0x5a) return null;
  const peOffset = buf.readUInt32LE(0x3c);
  if (peOffset + 24 > buf.length) return null;
  if (buf.subarray(peOffset, peOffset + 4).toString("latin1") !== "PE\0\0") return null;
  const optOffset = peOffset + 24;
  if (optOffset + 2 > buf.length) return null;
  const magic = buf.readUInt16LE(optOffset);
  const dataDirOffset = magic === 0x10b ? optOffset + 96 : magic === 0x20b ? optOffset + 112 : -1;
  if (dataDirOffset === -1) return null;
  const securityDirOffset = dataDirOffset + 4 * 8;
  if (securityDirOffset + 8 > buf.length) return null;
  return buf.readUInt32LE(securityDirOffset) === 0 && buf.readUInt32LE(securityDirOffset + 4) === 0;
}

const MSI_SIGNATURE_STREAM = Buffer.from("DigitalSignature", "utf16le");

/**
 * Whether an .msi (an OLE compound file) holds a digital-signature stream
 * (`\u0005DigitalSignature` or `\u0005MsiDigitalSignatureEx`). Directory entry
 * names are UTF-16LE, so a byte search for the name finds either stream.
 *
 * @param {Buffer} buf
 * @returns {boolean}
 */
export function msiHasDigitalSignatureStream(buf) {
  return Buffer.isBuffer(buf) && buf.includes(MSI_SIGNATURE_STREAM);
}

/**
 * Verifies OS-level installer assets (`.pkg`, `.asc`) and OS signatures in a
 * staging directory before release upload.
 *
 * @param {{
 *   dir: string,
 *   version: string,
 *   platform?: string,
 *   scope?: "all" | "macos" | "windows" | "linux",
 *   gpgVerify?: boolean,
 *   requireAuthenticode?: boolean,
 *   windowsDeclaredUnsigned?: boolean,
 *   runner?: (cmd: string, args: string[]) => { status: number | null, stdout?: string, stderr?: string },
 * }} options
 * @returns {{ ok: boolean, checked: string[], violations: string[] }}
 */
export function verifyOsSignatures({
  dir,
  version,
  platform = process.platform,
  scope = "all",
  gpgVerify = false,
  requireAuthenticode = false,
  windowsDeclaredUnsigned = false,
  runner = (cmd, args) => {
    const res = spawnSync(cmd, args, { encoding: "utf8", timeout: 60_000 });
    return { status: res.error ? null : res.status, stdout: res.stdout ?? "", stderr: res.stderr ?? "" };
  },
}) {
  if (!existsSync(dir) || !statSync(dir).isDirectory()) {
    return { ok: false, checked: [], violations: [`staging directory does not exist: ${dir}`] };
  }
  if (windowsDeclaredUnsigned && requireAuthenticode) {
    return { ok: false, checked: [], violations: ["--windows-declared-unsigned and --require-authenticode are mutually exclusive"] };
  }
  /** @type {string[]} */
  const checked = [];
  /** @type {string[]} */
  const violations = [];

  const checkMacos = scope === "all" || scope === "macos";
  const checkWindows = scope === "all" || scope === "windows";
  const checkLinux = scope === "all" || scope === "linux";

  if (checkMacos) {
    const macAssets = PLATFORM_INSTALLERS["macos-latest"](version);
    for (const name of macAssets) {
      const full = path.join(dir, name);
      if (!existsSync(full) || !statSync(full).isFile() || statSync(full).size === 0) {
        violations.push(`missing or empty macOS asset: ${name}`);
        continue;
      }
      checked.push(name);
      if (platform === "darwin") {
        if (name.endsWith(".dmg")) {
          const cs = runner("codesign", ["--verify", "--verbose=2", full]);
          if (cs.status !== 0) violations.push(`codesign verify failed for ${name}: ${(cs.stderr ?? "").trim()}`);
          const st = runner("xcrun", ["stapler", "validate", full]);
          if (st.status !== 0) violations.push(`stapler validate failed for ${name}: ${(st.stderr ?? "").trim()}`);
        } else if (name.endsWith(".pkg")) {
          const pk = runner("pkgutil", ["--check-signature", full]);
          if (pk.status !== 0) violations.push(`pkgutil signature check failed for ${name}: ${(pk.stderr ?? "").trim()}`);
          const st = runner("xcrun", ["stapler", "validate", full]);
          if (st.status !== 0) violations.push(`stapler validate failed for ${name}: ${(st.stderr ?? "").trim()}`);
        }
      }
    }
  }

  if (checkWindows) {
    const winAssets = [
      ...PLATFORM_INSTALLERS["windows-latest"](version),
      ...PLATFORM_INSTALLERS["windows-11-arm"](version),
    ];
    for (const name of winAssets) {
      const full = path.join(dir, name);
      if (!existsSync(full) || !statSync(full).isFile() || statSync(full).size === 0) {
        violations.push(`missing or empty Windows asset: ${name}`);
        continue;
      }
      checked.push(name);
      if (windowsDeclaredUnsigned) {
        // Declared unsigned: assert the absence of any signature, on every host, so a
        // broken or partial signature can never pass as "declared unsigned".
        const buf = readFileSync(full);
        if (name.endsWith(".exe")) {
          const empty = peSecurityDirectoryIsEmpty(buf);
          if (empty === null) violations.push(`cannot parse PE headers of ${name} to confirm it is unsigned`);
          else if (!empty) violations.push(`${name} carries an Authenticode signature entry but Windows signing is declared unsigned`);
        } else if (name.endsWith(".msi") && msiHasDigitalSignatureStream(buf)) {
          violations.push(`${name} carries a digital signature stream but Windows signing is declared unsigned`);
        }
      } else if (platform === "win32") {
        const res = runner("signtool.exe", ["verify", "/pa", "/v", full]);
        if (res.status !== 0) violations.push(`Authenticode verification failed for ${name}: ${(res.stderr ?? "").trim()}`);
      } else if (requireAuthenticode && name.endsWith(".exe")) {
        const buf = readFileSync(full);
        if (!hasPeAuthenticodeSignature(buf)) {
          violations.push(`missing PE Authenticode signature table in ${name}`);
        }
      }
    }
  }

  if (checkLinux) {
    for (const installer of gpgSignedInstallerNames(version)) {
      const instPath = path.join(dir, installer);
      const ascName = `${installer}.asc`;
      const ascPath = path.join(dir, ascName);
      if (!existsSync(instPath) || !statSync(instPath).isFile() || statSync(instPath).size === 0) {
        violations.push(`missing or empty Linux installer: ${installer}`);
        continue;
      }
      if (!existsSync(ascPath) || !statSync(ascPath).isFile() || statSync(ascPath).size === 0) {
        violations.push(`missing or empty GPG signature: ${ascName}`);
        continue;
      }
      const ascText = readFileSync(ascPath, "utf8");
      if (!verifyArmoredPgpSignature(ascText)) {
        violations.push(`malformed ASCII-armored PGP signature: ${ascName}`);
        continue;
      }
      if (gpgVerify) {
        const res = runner("gpg", ["--batch", "--verify", ascPath, instPath]);
        if (res.status !== 0) {
          violations.push(`gpg --verify failed for ${ascName}: ${(res.stderr ?? "").trim()}`);
          continue;
        }
      }
      checked.push(ascName);
    }
  }

  return { ok: violations.length === 0, checked: checked.sort(), violations };
}

/**
 * Inspects a headless Linux `.tar.gz` bundle built by a Linux release leg:
 * requires exactly the four {@link HEADLESS_BINARIES} at archive root as
 * regular executable ELF binaries matching the runner's architecture (`x64`
 * for `ubuntu-22.04`, `arm64` for `ubuntu-22.04-arm`), rejects the desktop
 * `waylode` binary and any unexpected entries, unsafe paths, or source maps.
 *
 * @param {{ archivePath: string, platform: string, maxUnpackedBytes?: number }} input
 * @returns {{ ok: boolean, invalid: boolean, violations: string[] }}
 */
export function inspectHeadlessBundle({ archivePath, platform, maxUnpackedBytes = MAX_UNPACKED_BYTES }) {
  if (!Object.hasOwn(PLATFORM_HEADLESS_BUNDLES, platform)) {
    throw new Error(`unknown headless Linux platform ${JSON.stringify(platform)}`);
  }
  if (typeof archivePath !== "string" || archivePath.trim() === "") {
    throw new Error("archivePath must be a non-empty string");
  }
  /** @type {"x64" | "arm64"} */
  const arch = platform.endsWith("-arm") ? "arm64" : "x64";
  try {
    const size = statSync(archivePath).size;
    if (size === 0 || size > MAX_BUNDLE_BYTES) {
      throw new UnreadableBundle(`bundle size ${size} is outside 1..${MAX_BUNDLE_BYTES}`);
    }
    const archive = readFileSync(archivePath);
    const entries = readTar(gunzipSync(archive, { maxOutputLength: maxUnpackedBytes }));
    /** @type {string[]} */
    const violations = [
      ...unsafeTarPaths(entries),
      ...judgeTarParents(entries, [...HEADLESS_BINARIES]),
      ...judgeTarSourceMaps(entries),
    ];
    const allowed = new Set(HEADLESS_BINARIES);
    for (const entry of entries) {
      const normalized = normalizeTarPath(entry.path);
      if (entry.type === "dir" && (normalized === "" || normalized === ".")) continue;
      if (!allowed.has(normalized)) {
        violations.push(`unexpected: ${normalized || entry.path}`);
      }
    }
    for (const binary of HEADLESS_BINARIES) {
      violations.push(...judgeTarBinary(entries, binary, binary, judgeElf(arch)));
    }
    return { ok: violations.length === 0, invalid: false, violations };
  } catch (error) {
    return { ok: false, invalid: true, violations: [`cannot be opened: ${errorMessage(error)}`] };
  }
}

/** @param {string[]} argv */
function parseArgs(argv) {
  /** @type {{ tag: string | null, jsonPath: string | null, bundles: string | null, headlessBundle: string | null, platform: string | null, contents: string | null, app: string | null, arm64: boolean, bundleArgs: string | null, verifySignatures: string | null, scope: "all" | "macos" | "windows" | "linux", gpgVerify: boolean, requireAuthenticode: boolean, windowsDeclaredUnsigned: boolean }} */
  const options = { tag: null, jsonPath: null, bundles: null, headlessBundle: null, platform: null, contents: null, app: null, arm64: false, bundleArgs: null, verifySignatures: null, scope: "all", gpgVerify: false, requireAuthenticode: false, windowsDeclaredUnsigned: false };
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    if (flag === "--arm64") {
      options.arm64 = true;
      continue;
    }
    if (flag === "--gpg-verify") {
      options.gpgVerify = true;
      continue;
    }
    if (flag === "--require-authenticode") {
      options.requireAuthenticode = true;
      continue;
    }
    if (flag === "--windows-declared-unsigned") {
      options.windowsDeclaredUnsigned = true;
      continue;
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith("--")) throw new Error(`${flag} requires a value`);
    if (flag === "--tag") options.tag = value;
    else if (flag === "--json") options.jsonPath = path.resolve(value);
    else if (flag === "--bundles") options.bundles = value;
    else if (flag === "--headless-bundle") options.headlessBundle = path.resolve(value);
    else if (flag === "--platform") options.platform = value;
    else if (flag === "--contents") options.contents = path.resolve(value);
    else if (flag === "--app") options.app = path.resolve(value);
    else if (flag === "--bundle-args") options.bundleArgs = value;
    else if (flag === "--verify-signatures") options.verifySignatures = path.resolve(value);
    else if (flag === "--scope") {
      if (value !== "all" && value !== "macos" && value !== "windows" && value !== "linux") {
        throw new Error(`invalid --scope ${JSON.stringify(value)}; expected all, macos, windows or linux`);
      }
      options.scope = value;
    }
    else throw new Error(`unknown option ${flag}`);
    index += 1;
  }
  if (options.verifySignatures !== null) {
    if (!options.tag) throw new Error("--verify-signatures needs --tag");
    if (options.jsonPath || options.bundles || options.headlessBundle || options.platform || options.contents || options.app || options.bundleArgs) {
      throw new Error("--verify-signatures cannot be combined with --json, --bundles, --headless-bundle, --platform, --contents, --app or --bundle-args");
    }
    return options;
  }
  if (options.bundleArgs !== null) {
    if (options.tag || options.jsonPath || options.bundles || options.headlessBundle || options.platform || options.contents || options.app || options.arm64) {
      throw new Error("--bundle-args cannot be combined with another option");
    }
    return options;
  }
  if (options.app !== null) {
    if (options.tag || options.jsonPath || options.bundles || options.headlessBundle || options.platform || options.contents) {
      throw new Error("--app cannot be combined with --tag, --json, --bundles, --headless-bundle, --platform or --contents");
    }
    return options;
  }
  if (options.arm64) throw new Error("--arm64 requires --app");
  if (options.contents !== null) {
    if (!options.tag) throw new Error("--contents needs --tag");
    if (options.jsonPath || options.bundles || options.headlessBundle || options.platform) throw new Error("--contents cannot be combined with --json, --bundles, --headless-bundle or --platform");
    return options;
  }
  if (options.headlessBundle !== null) {
    if (!options.platform) throw new Error("--headless-bundle and --platform are required together");
    if (options.tag || options.jsonPath || options.bundles) throw new Error("--headless-bundle cannot be combined with --tag, --json or --bundles");
    return options;
  }
  if (options.bundles !== null || options.platform !== null) {
    if (!options.bundles || !options.platform) throw new Error("--bundles and --platform are required together");
    if (options.tag || options.jsonPath) throw new Error("--bundles cannot be combined with --tag or --json");
    return options;
  }
  if (!options.tag) throw new Error("--tag is required");
  if (!options.jsonPath) throw new Error("--json is required");
  return options;
}

/** @param {string[]} [argv] */

/** The version and identifier `tauri build` bundles from `src-tauri/tauri.conf.json`. */
function tauriConfMeta() {
  const config = JSON.parse(readFileSync(path.join(REPO_ROOT, "src-tauri", "tauri.conf.json"), "utf8"));
  if (typeof config.version !== "string" || !config.version) throw new Error("tauri.conf.json has no version");
  if (typeof config.identifier !== "string" || !config.identifier) throw new Error("tauri.conf.json has no identifier");
  return { version: config.version, identifier: config.identifier };
}

function tauriConfVersion() {
  return tauriConfMeta().version;
}

/** Backlog A2: asking for help is not an error, so this exits 0. */
export function usage() {
  return formatUsage({
    name: "check-release-assets",
    summary: "Verify a draft release's assets against the exact per-platform installer manifest.",
    flags: [
      { flag: "--tag <tag>".replace(/^"|"$/g, ""), description: "release tag being verified" },
      { flag: "--json <path>".replace(/^"|"$/g, ""), description: "path to the release JSON from the GitHub API" },
      { flag: "--bundles <json> --platform <label>", description: "instead: check one runner's tauri-action artifactPaths against the installers it must upload, at the src-tauri/tauri.conf.json version" },
      { flag: "--headless-bundle <path> --platform <label>", description: "instead: inspect a headless Linux .tar.gz bundle for exactly the four headless ELF binaries matching <label> (ubuntu-22.04 or ubuntu-22.04-arm) and no GUI binary or source maps" },
      { flag: "--contents <dir> --tag <tag>", description: "instead: open the macOS archive, debs, MSIs and NSIS installers in <dir> and require every src-tauri/Cargo.toml [[bin]] inside with no source maps (needs 7z; the dmg, rpm and AppImage are not opened)" },
      { flag: "--app <path> [--arm64]", description: "instead: inspect a built macOS .app bundle directory on disk for every src-tauri/Cargo.toml [[bin]] and no source maps (with --arm64, each built for Apple silicon alone, as released)" },
      { flag: "--bundle-args <label>", description: "instead: print the extra `tauri build` arguments that release runner needs at the src-tauri/tauri.conf.json version (`--bundles deb,appimage` on a Linux leg building a beta, which ships no rpm; otherwise nothing)" },
      { flag: "--verify-signatures <dir> --tag <tag>", description: "instead: verify macOS .pkg, Linux .asc GPG signatures, and OS-level signatures in <dir> before release upload (optional: --scope all|macos|windows|linux, --gpg-verify, --require-authenticode, or --windows-declared-unsigned to assert no Windows installer carries any Authenticode signature; the two are exclusive)" },
      { flag: "--help, -h".replace(/^"|"$/g, ""), description: "print this message and exit 0" }
    ],
    exits: "0 every expected asset is present · 1 one is missing, lacks a binary or ships source maps · 2 the check could not run",
  });
}

export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  try {
    const options = parseArgs(argv);
    if (options.verifySignatures !== null) {
      const parsedTag = parseTag(options.tag ?? "");
      if (!parsedTag.ok) throw new Error(parsedTag.reason);
      const result = verifyOsSignatures({
        dir: options.verifySignatures,
        version: parsedTag.version,
        scope: options.scope,
        gpgVerify: options.gpgVerify,
        requireAuthenticode: options.requireAuthenticode,
        windowsDeclaredUnsigned: options.windowsDeclaredUnsigned,
      });
      for (const violation of result.violations) console.error(`FAIL: OS signature verification ${violation}`);
      if (!result.ok) return 1;
      console.log(`OK: verified ${result.checked.length} signed release assets for ${options.tag}`);
      return 0;
    }
    if (options.bundleArgs !== null) {
      console.log(bundleArgs(options.bundleArgs, tauriConfVersion()).join(" "));
      return 0;
    }
    if (options.app) {
      const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
      const { version: expectedVersion, identifier: expectedIdentifier } = tauriConfMeta();
      const result = inspectAppBundle({
        appPath: options.app,
        binaries: declaredBinaryNames(cargo),
        requireArm64: options.arm64,
        expectedVersion,
        expectedIdentifier,
      });
      for (const violation of result.violations) console.error(`FAIL: app bundle ${violation}`);
      if (result.invalid) return 2;
      if (!result.ok) return 1;
      console.log(`OK: ${path.basename(options.app)} holds every declared binary and no source maps`);
      return 0;
    }
    if (options.contents) {
      const parsedTag = parseTag(options.tag ?? "");
      if (!parsedTag.ok) throw new Error(parsedTag.reason);
      const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
      /** @type {Record<string, string>} */
      const files = {};
      for (const spec of bundleSpecs(parsedTag.version)) files[spec.asset] = path.join(options.contents, spec.asset);
      const present = Object.fromEntries(Object.entries(files).filter(([, file]) => existsSync(file)));
      const result = inspectBundleContents({ version: parsedTag.version, binaries: declaredBinaryNames(cargo), files: present });
      for (const violation of result.violations) console.error(`FAIL: bundle contents ${violation}`);
      console.log(result.coverage);
      if (result.invalid) return 2;
      if (!result.ok) return 1;
      console.log("OK: every opened bundle holds every declared binary and no source maps");
      return 0;
    }
    if (options.headlessBundle && options.platform) {
      const result = inspectHeadlessBundle({ archivePath: options.headlessBundle, platform: options.platform });
      for (const violation of result.violations) console.error(`FAIL: headless bundle ${violation}`);
      if (result.invalid) return 2;
      if (!result.ok) return 1;
      console.log(`OK: ${path.basename(options.headlessBundle)} holds every headless binary for ${options.platform}`);
      return 0;
    }
    if (options.bundles && options.platform) {
      const result = inspectBundles({ platform: options.platform, version: tauriConfVersion(), paths: JSON.parse(options.bundles) });
      for (const name of result.actual) console.log(`  ${name}`);
      if (!result.ok) {
        for (const violation of result.violations) console.error(`FAIL: ${options.platform} bundle ${violation}`);
        return 1;
      }
      console.log(`OK: ${options.platform} bundled exactly the installers release.yml uploads`);
      return 0;
    }
    const tag = options.tag;
    const jsonPath = options.jsonPath;
    if (!tag || !jsonPath) throw new Error("--tag and --json are required");
    const json = readFileSync(jsonPath, "utf8");
    const result = inspectReleaseAssets({ tag, json });
    if (result.invalid) {
      for (const violation of result.violations) console.error(`FAIL: invalid release asset input: ${violation}`);
      return 2;
    }
    if (!result.ok) {
      for (const violation of result.violations) console.error(`FAIL: release asset manifest ${violation}`);
      return 1;
    }
    console.log(`Release ${tag} assets:`);
    for (const name of result.actual) console.log(`  ${name}`);
    console.log("OK: release asset manifest holds");
    return 0;
  } catch (error) {
    console.error(`FAIL: invalid release asset input: ${errorMessage(error)}`);
    return 2;
  }
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) process.exitCode = main();
