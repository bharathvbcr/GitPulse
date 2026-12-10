#!/usr/bin/env node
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
import { isPrerelease, parseTag } from "./check-release-version.mjs";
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
 * These are the installers emitted by the current five-runner matrix: twelve
 * for a stable release, ten for a beta (no rpm, see {@link rpmFor}). macOS
 * universal DMG and app archive; Linux RPM/AppImage/deb on x86_64 and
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
  "macos-latest": (version) => [`Waylode_${version}_universal.dmg`, `Waylode_${version}_universal.app.tar.gz`],
  "ubuntu-22.04": (version) => [
    ...rpmFor(version, `Waylode-${version}-1.x86_64.rpm`), `Waylode_${version}_amd64.AppImage`, `Waylode_${version}_amd64.deb`,
  ],
  "ubuntu-22.04-arm": (version) => [
    ...rpmFor(version, `Waylode-${version}-1.aarch64.rpm`), `Waylode_${version}_aarch64.AppImage`, `Waylode_${version}_arm64.deb`,
  ],
  "windows-latest": (version) => [`Waylode_${version}_x64-setup.exe`, `Waylode_${version}_x64_en-US.msi`],
  "windows-11-arm": (version) => [`Waylode_${version}_arm64-setup.exe`, `Waylode_${version}_arm64_en-US.msi`],
});

/**
 * Extra `tauri build` arguments for one release runner at `version`: on a
 * Linux leg building a beta, `--bundles deb,appimage`, so the bundler skips
 * the rpm it cannot build (see {@link rpmFor}); on a stable Linux leg,
 * `--bundles deb,appimage,rpm` so all three Linux formats are explicitly
 * built; otherwise none. release.yml and ci.yml's arm-bundle job read this
 * through `--bundle-args`, so the targets bundled and the names
 * {@link PLATFORM_INSTALLERS} expects come from one rule.
 *
 * @param {string} platform
 * @param {string} version
 * @returns {string[]}
 */
export function bundleArgs(platform, version) {
  if (!Object.hasOwn(PLATFORM_INSTALLERS, platform)) throw new Error(`unknown release platform ${JSON.stringify(platform)}`);
  if (platform.startsWith("ubuntu-")) {
    return ["--bundles", isPrerelease(version) ? "deb,appimage" : "deb,appimage,rpm"];
  }
  return [];
}

/**
 * @param {string} version
 * @returns {string[]}
 */
export function expectedInstallerNames(version) {
  return Object.values(PLATFORM_INSTALLERS).flatMap((names) => names(version)).sort();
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
 * build tree (Cargo, npm, Go, Actions) and a CycloneDX SBOM of the Rust graph.
 *
 * @param {string} version
 */
export function supplementNames(version) {
  return {
    checksums: `Waylode_${version}_SHA256SUMS.txt`,
    spdx: `Waylode_${version}_sbom.spdx.json`,
    cargo: `Waylode_${version}_sbom.cargo.cdx.json`,
  };
}

/**
 * The complete published set: every installer plus every supplement.
 *
 * @param {string} version
 * @returns {string[]}
 */
export function expectedAssetNames(version) {
  return [...expectedInstallerNames(version), ...Object.values(supplementNames(version))].sort();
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
/** A universal app with five fat binaries unpacks to roughly 150 MB; this is a gzip-bomb ceiling, not a target. */
const MAX_UNPACKED_BYTES = 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES = 100_000;
const EXTRACT_TIMEOUT_MS = 120_000;

const MACHO_FAT_MAGIC = 0xcafebabe;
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
 * Validates a universal fat Mach-O header and slice bounds against the file size.
 *
 * @param {Buffer} header
 * @param {number} totalSize
 * @returns {string | null}
 */
function judgeUniversalMachOHeader(header, totalSize) {
  if (header.length < 8 || header.readUInt32BE(0) !== MACHO_FAT_MAGIC) return "wrong-arch";
  const count = header.readUInt32BE(4);
  const headerEnd = 8 + count * 20;
  if (count === 0 || count > 8 || headerEnd > header.length || headerEnd > totalSize) return "wrong-arch";
  const cpus = [];
  for (let index = 0; index < count; index += 1) {
    const at = 8 + index * 20;
    const offset = header.readUInt32BE(at + 8);
    const size = header.readUInt32BE(at + 12);
    if (size === 0 || offset < headerEnd || offset + size > totalSize) return "wrong-arch";
    cpus.push(header.readUInt32BE(at));
  }
  const unique = new Set(cpus);
  return unique.size === 2 && unique.has(MACHO_CPU_ARM64) && unique.has(MACHO_CPU_X86_64) && cpus.length === 2 ? null : "wrong-arch";
}

/**
 * A universal Mach-O must carry exactly an arm64 and an x86_64 slice, each
 * inside the file and past the fat header.
 *
 * @param {TarEntry} entry
 */
function judgeUniversalMachO(entry) {
  return judgeUniversalMachOHeader(entry.data, entry.data.length);
}

/**
 * Checks a Mach-O executable on disk without reading the whole binary into memory.
 * When `requireUniversal` is true, requires a fat arm64+x86_64 header; otherwise
 * also accepts a thin 64-bit arm64 or x86_64 `MH_EXECUTE` slice for local builds.
 *
 * @param {string} filePath
 * @param {number} fileSize
 * @param {boolean} requireUniversal
 * @returns {string | null}
 */
function judgeMachOFile(filePath, fileSize, requireUniversal) {
  const fd = openSync(filePath, "r");
  try {
    const head = Buffer.alloc(Math.min(fileSize, 4096));
    const bytesRead = readSync(fd, head, 0, head.length, 0);
    const sample = head.subarray(0, bytesRead);
    if (sample.length >= 8 && sample.readUInt32BE(0) === MACHO_FAT_MAGIC) {
      return judgeUniversalMachOHeader(sample, fileSize);
    }
    if (
      !requireUniversal
      && sample.length >= 16
      && sample.readUInt32LE(0) === MACHO_MAGIC_64
      && (sample.readUInt32LE(4) === MACHO_CPU_ARM64 || sample.readUInt32LE(4) === MACHO_CPU_X86_64)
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
 * Checks an ELF executable on disk without loading the whole binary into memory.
 *
 * @param {string} filePath
 * @param {"x64" | "arm64"} arch
 * @returns {string | null}
 */
function judgeElfFile(filePath, arch) {
  const fd = openSync(filePath, "r");
  try {
    const head = Buffer.alloc(20);
    const bytesRead = readSync(fd, head, 0, 20, 0);
    const ok = bytesRead >= 20 && head.readUInt32BE(0) === 0x7f454c46 && head[4] === 2 && head[5] === 1 &&
      head.readUInt16LE(18) === ELF_MACHINE[arch];
    return ok ? null : "wrong-arch";
  } finally {
    closeSync(fd);
  }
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
  const sevenZipBin = process.platform === "win32" && existsSync("C:\\Program Files\\7-Zip\\7z.exe")
    ? "C:\\Program Files\\7-Zip\\7z.exe"
    : "7z";
  /** @param {string[]} args @param {import("node:child_process").SpawnSyncOptionsWithStringEncoding} spawnOptions */
  const sevenZip = (args, spawnOptions) => {
    const timeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
    const result = spawnSync(sevenZipBin, args, { ...spawnOptions, env: credentialFreeEnv(process.env), timeout });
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
 * Extracts a Linux `.rpm` package using `rpm2cpio` and `cpio`, checking the
 * cpio listing for path traversal (`..`) before extracting into `outDir`.
 *
 * @param {string} archive
 * @param {string} outDir
 * @param {{ maxBytes?: number, budget?: Budget }} [options]
 */
export function extractRpmWithCpio(archive, outDir, { maxBytes = MAX_UNPACKED_BYTES, budget } = {}) {
  const cpioDir = mkdtempSync(path.join(tmpdir(), "waylode-rpm-cpio-"));
  const cpioPath = path.join(cpioDir, "payload.cpio");
  try {
    const rpmTimeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
    const outFd = openSync(cpioPath, "wx", 0o600);
    let rpmRes;
    try {
      rpmRes = spawnSync("rpm2cpio", [archive], {
        stdio: ["ignore", outFd, "pipe"],
        encoding: "utf8",
        env: credentialFreeEnv(process.env),
        timeout: rpmTimeout,
        maxBuffer: 1024 * 1024,
      });
    } finally {
      closeSync(outFd);
    }
    if (rpmRes.error) {
      if (rpmTimeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (rpmRes.error).code === "ETIMEDOUT") throw new BudgetExhausted();
      throw new UnreadableBundle(`rpm2cpio could not run: ${rpmRes.error.message}`);
    }
    if (rpmRes.status !== 0) {
      throw new UnreadableBundle(`rpm2cpio exited ${rpmRes.status}: ${(rpmRes.stderr ?? "").trim().slice(0, 300)}`);
    }
    const cpioSize = statSync(cpioPath).size;
    if (cpioSize === 0 || cpioSize > maxBytes) {
      throw new UnreadableBundle(`rpm cpio payload size ${cpioSize} is outside 1..${maxBytes}`);
    }

    const listTimeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
    const listFd = openSync(cpioPath, "r");
    let listRes;
    try {
      listRes = spawnSync("cpio", ["-t", "--quiet"], {
        stdio: [listFd, "pipe", "pipe"],
        encoding: "utf8",
        env: credentialFreeEnv(process.env),
        timeout: listTimeout,
        maxBuffer: 16 * 1024 * 1024,
      });
    } finally {
      closeSync(listFd);
    }
    if (listRes.error) {
      if (listTimeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (listRes.error).code === "ETIMEDOUT") throw new BudgetExhausted();
      throw new UnreadableBundle(`cpio could not run: ${listRes.error.message}`);
    }
    if (listRes.status !== 0) {
      throw new UnreadableBundle(`cpio -t exited ${listRes.status}: ${(listRes.stderr ?? "").trim().slice(0, 300)}`);
    }
    const listedPaths = (listRes.stdout ?? "").split(/\r?\n/).filter((line) => line.length > 0);
    if (listedPaths.length === 0) throw new UnreadableBundle("rpm cpio listing has no entries");
    if (listedPaths.length > MAX_ARCHIVE_ENTRIES) throw new UnreadableBundle("rpm lists too many files");
    for (const entryPath of listedPaths) {
      if (entryPath.split(/[\\/]/).includes("..")) {
        throw new UnreadableBundle(`rpm holds a path that leaves the output directory: ${entryPath}`);
      }
    }

    const extractTimeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
    const inFd = openSync(cpioPath, "r");
    let extractRes;
    try {
      extractRes = spawnSync("cpio", ["-idmu", "--quiet", "--no-absolute-filenames"], {
        cwd: outDir,
        stdio: [inFd, "ignore", "pipe"],
        encoding: "utf8",
        env: credentialFreeEnv(process.env),
        timeout: extractTimeout,
        maxBuffer: 1024 * 1024,
      });
    } finally {
      closeSync(inFd);
    }
    if (extractRes.error) {
      if (extractTimeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (extractRes.error).code === "ETIMEDOUT") throw new BudgetExhausted();
      throw new UnreadableBundle(`cpio could not run: ${extractRes.error.message}`);
    }
    if (extractRes.status !== 0) {
      throw new UnreadableBundle(`cpio exited ${extractRes.status}: ${(extractRes.stderr ?? "").trim().slice(0, 300)}`);
    }
  } finally {
    rmSync(cpioDir, { recursive: true, force: true });
  }
}

/**
 * Extracts a Linux `.AppImage` natively without FUSE by invoking
 * `--appimage-extract` with `APPIMAGE_EXTRACT_AND_RUN=1` in `outDir`.
 * Returns the extracted `squashfs-root` directory path.
 *
 * @param {string} archive
 * @param {string} outDir
 * @param {{ budget?: Budget }} [options]
 * @returns {string}
 */
export function extractAppImageNative(archive, outDir, { budget } = {}) {
  const resolved = path.resolve(archive);
  const timeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
  const result = spawnSync(resolved, ["--appimage-extract"], {
    cwd: outDir,
    stdio: ["ignore", "ignore", "pipe"],
    encoding: "utf8",
    env: { ...credentialFreeEnv(process.env), APPIMAGE_EXTRACT_AND_RUN: "1" },
    timeout,
    maxBuffer: 1024 * 1024,
  });
  if (result.error) {
    if (timeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (result.error).code === "ETIMEDOUT") throw new BudgetExhausted();
    throw new UnreadableBundle(`AppImage --appimage-extract could not run: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new UnreadableBundle(`AppImage --appimage-extract exited ${result.status}: ${(result.stderr ?? "").trim().slice(0, 300)}`);
  }
  const squashfsRoot = path.join(outDir, "squashfs-root");
  if (!existsSync(squashfsRoot)) {
    throw new UnreadableBundle("AppImage --appimage-extract produced no squashfs-root directory");
  }
  return squashfsRoot;
}

/**
 * Inspects an extracted Linux root directory (from `.rpm` or `.AppImage`) for
 * every declared binary under `usr/bin/`, matching ELF architecture, and no
 * source maps.
 *
 * @param {string} extractedRoot
 * @param {"x64" | "arm64"} arch
 * @param {string[]} binaries
 * @param {number} maxBytes
 * @param {string} subject
 * @returns {string[]}
 */
function inspectLinuxExtractedRoot(extractedRoot, arch, binaries, maxBytes, subject) {
  const root = path.resolve(extractedRoot);
  const rootStat = lstatSync(root);
  if (rootStat.isSymbolicLink() || !rootStat.isDirectory()) {
    throw new UnreadableBundle(`${subject} root is not a directory`);
  }
  const entries = walkExtracted(root, `${subject} unpacks to too many files`);
  checkExtractedBoundsAndLinks(entries, root, maxBytes, subject);
  const byRel = new Map(entries.map((entry) => [path.relative(root, entry.full).split(path.sep).join("/"), entry]));
  /** @type {string[]} */
  const violations = [];
  for (const parentRel of ["usr", "usr/bin"]) {
    const parent = byRel.get(parentRel);
    if (!parent) { violations.push(`missing: ${parentRel}`); continue; }
    if (!parent.dir) {
      const kind = parent.symlink ? "symlink" : parent.hardlink ? "hardlink" : parent.regular ? "file" : "other";
      violations.push(`${kind}-parent: ${parentRel} is not a directory`);
    }
  }
  for (const binary of binaries) {
    const entry = byRel.get(`usr/bin/${binary}`);
    if (!entry) violations.push(`missing: ${binary}`);
    else if (entry.symlink) violations.push(`symlink: ${binary}`);
    else if (entry.hardlink) violations.push(`hardlink: ${binary}`);
    else if (!entry.regular) violations.push(`not-regular: ${binary}`);
    else if (entry.size === 0) violations.push(`empty: ${binary}`);
    else if ((entry.mode & 0o111) === 0) violations.push(`not-executable: ${binary}`);
    else {
      const problem = judgeElfFile(entry.full, arch);
      if (problem) violations.push(`${problem}: ${binary}`);
    }
  }
  violations.push(...judgeExtractedSourceMaps(entries, root));
  return violations;
}

/**
 * Inspects a `.deb` package on disk.
 *
 * @param {string} file
 * @param {string} version
 * @param {"x64" | "arm64"} arch
 * @param {string[]} binaries
 * @param {number} maxUnpackedBytes
 * @returns {string[]}
 */
function inspectDebInstaller(file, version, arch, binaries, maxUnpackedBytes) {
  const archive = readFileSync(file);
  const { data: packedData, control: packedControl } = readDebMembers(archive);
  const entries = readTar(gunzipSync(packedData, { maxOutputLength: maxUnpackedBytes }));
  const controlEntries = readTar(gunzipSync(packedControl, { maxOutputLength: Math.min(maxUnpackedBytes, 16 * 1024 * 1024) }));
  const wanted = binaries.map((binary) => `usr/bin/${binary}`);
  const found = [
    ...unsafeTarPaths(entries),
    ...unsafeTarPaths(controlEntries),
    ...judgeTarParents(entries, wanted),
    ...judgeTarSourceMaps(entries),
    ...judgeDebControl(controlEntries, version, arch),
  ];
  for (const [index, binary] of binaries.entries()) {
    found.push(...judgeTarBinary(entries, wanted[index], binary, judgeElf(arch)));
  }
  return found;
}

/**
 * @typedef {(archive: string, outDir: string, options: { maxBytes: number, budget?: Budget }) => void} RpmExtractor
 * @typedef {(archive: string, outDir: string, options: { budget?: Budget }) => string} AppImageExtractor
 * @typedef {(appPath: string, options?: { budget?: Budget }) => string | null} CodesignVerifier
 * @typedef {(dmgPath: string, mountPoint: string, options?: { budget?: Budget }) => void} DmgMounter
 * @typedef {(mountPoint: string) => void} DmgUnmounter
 */

/**
 * Verifies a macOS `.app` bundle's signature using `codesign --verify --deep --strict`.
 *
 * @type {CodesignVerifier}
 */
export function verifyAppSignature(appPath, { budget } = {}) {
  const timeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
  const result = spawnSync("codesign", ["--verify", "--deep", "--strict", appPath], {
    encoding: "utf8",
    env: credentialFreeEnv(process.env),
    timeout,
    maxBuffer: 1024 * 1024,
  });
  if (result.error) {
    if (timeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (result.error).code === "ETIMEDOUT") throw new BudgetExhausted();
    throw new UnreadableBundle(`codesign could not run: ${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = (result.stderr || result.stdout || "").trim().slice(0, 300);
    return `codesign-verify: ${detail || `codesign exited ${result.status}`}`;
  }
  return null;
}

/**
 * Mounts a macOS `.dmg` read-only at `mountPoint` via `hdiutil attach`.
 *
 * @type {DmgMounter}
 */
export function mountDmgWithHdiutil(dmgPath, mountPoint, { budget } = {}) {
  const timeout = budget ? budget.callTimeout(EXTRACT_TIMEOUT_MS) : EXTRACT_TIMEOUT_MS;
  const result = spawnSync("hdiutil", ["attach", dmgPath, "-readonly", "-nobrowse", "-mountpoint", mountPoint], {
    encoding: "utf8",
    env: credentialFreeEnv(process.env),
    timeout,
    maxBuffer: 1024 * 1024,
  });
  if (result.error) {
    if (timeout < EXTRACT_TIMEOUT_MS && /** @type {NodeJS.ErrnoException} */ (result.error).code === "ETIMEDOUT") throw new BudgetExhausted();
    throw new UnreadableBundle(`hdiutil attach could not run: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new UnreadableBundle(`hdiutil attach exited ${result.status}: ${(result.stderr || result.stdout || "").trim().slice(0, 300)}`);
  }
}

/**
 * Detaches a mounted macOS `.dmg` volume, falling back to `-force`.
 *
 * @type {DmgUnmounter}
 */
export function unmountDmgWithHdiutil(mountPoint) {
  const first = spawnSync("hdiutil", ["detach", mountPoint, "-quiet"], {
    encoding: "utf8",
    env: credentialFreeEnv(process.env),
    timeout: 30_000,
  });
  if (!first.error && first.status === 0) return;
  spawnSync("hdiutil", ["detach", mountPoint, "-force", "-quiet"], {
    encoding: "utf8",
    env: credentialFreeEnv(process.env),
    timeout: 30_000,
  });
}

/**
 * Inspects a Linux `.rpm` installer by extracting via `rpm2cpio` + `cpio`.
 *
 * @param {string} archive
 * @param {"x64" | "arm64"} arch
 * @param {string[]} binaries
 * @param {string} workDir
 * @param {RpmExtractor} extractRpm
 * @param {number} maxBytes
 * @param {Budget | undefined} budget
 * @returns {string[]}
 */
function inspectRpmInstaller(archive, arch, binaries, workDir, extractRpm, maxBytes, budget) {
  const outDir = mkdtempSync(path.join(workDir, "rpm-"));
  try {
    extractRpm(archive, outDir, { maxBytes, budget });
    return inspectLinuxExtractedRoot(outDir, arch, binaries, maxBytes, "rpm extraction");
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

/**
 * Inspects a Linux `.AppImage` installer by extracting natively via `--appimage-extract`.
 *
 * @param {string} archive
 * @param {"x64" | "arm64"} arch
 * @param {string[]} binaries
 * @param {string} workDir
 * @param {AppImageExtractor} extractAppImage
 * @param {number} maxBytes
 * @param {Budget | undefined} budget
 * @returns {string[]}
 */
function inspectAppImageInstaller(archive, arch, binaries, workDir, extractAppImage, maxBytes, budget) {
  const outDir = mkdtempSync(path.join(workDir, "appimage-"));
  try {
    const extractedRoot = extractAppImage(archive, outDir, { budget });
    return inspectLinuxExtractedRoot(extractedRoot, arch, binaries, maxBytes, "AppImage extraction");
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

/**
 * Inspects a macOS `.dmg` installer by mounting it read-only, inspecting
 * `Waylode.app` inside (including `codesign --verify --deep --strict`), and
 * always detaching the volume in `finally`.
 *
 * @param {string} archive
 * @param {{ version: string, expectedIdentifier: string, binaries: string[], workDir: string, mountDmg: DmgMounter, unmountDmg: DmgUnmounter, verifyCodesign: CodesignVerifier, maxUnpackedBytes: number, budget?: Budget }} options
 * @returns {string[]}
 */
function inspectDmgInstaller(archive, {
  version,
  expectedIdentifier,
  binaries,
  workDir,
  mountDmg,
  unmountDmg,
  verifyCodesign,
  maxUnpackedBytes,
  budget,
}) {
  const mountPoint = mkdtempSync(path.join(workDir, "dmg-mount-"));
  let mounted = false;
  try {
    mountDmg(archive, mountPoint, { budget });
    mounted = true;
    const appInDmg = path.join(mountPoint, "Waylode.app");
    const result = inspectAppBundle({
      appPath: appInDmg,
      binaries,
      universal: true,
      maxUnpackedBytes,
      expectedVersion: version,
      expectedIdentifier,
      verifySignature: true,
      verifyCodesign,
      budget,
    });
    if (result.invalid) throw new UnreadableBundle(result.violations.join("; "));
    return result.violations;
  } finally {
    if (mounted) {
      try { unmountDmg(mountPoint); } catch { /* best-effort detach */ }
    }
    rmSync(mountPoint, { recursive: true, force: true });
  }
}

/**
 * @typedef {(archive: string, outDir: string, options: { format: "msi" | "nsis", maxBytes: number, budget?: Budget }) => void} Extractor
 */

/**
 * @typedef {{ asset: string, format: "app-tar" | "deb" | "msi" | "nsis", arch: "universal" | "x64" | "arm64" }} BundleSpec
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
    const arch = platform.endsWith("-arm") ? "arm64" : platform.startsWith("macos-") ? "universal" : "x64";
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
          if (spec.format === "deb") {
            found = inspectDebInstaller(file, version, /** @type {"x64" | "arm64"} */ (spec.arch), binaries, maxUnpackedBytes);
          } else {
            const archive = readFileSync(file);
            const entries = readTar(gunzipSync(archive, { maxOutputLength: maxUnpackedBytes }));
            const wanted = binaries.map((binary) => `Waylode.app/Contents/MacOS/${binary}`);
            found = [
              ...unsafeTarPaths(entries),
              ...judgeTarParents(entries, [...wanted, "Waylode.app/Contents/Info.plist"]),
              ...judgeTarPlist(entries, version, EXPECTED_BUNDLE_IDENTIFIER),
              ...judgeTarSourceMaps(entries),
            ];
            for (const [index, binary] of binaries.entries()) {
              found.push(...judgeTarBinary(entries, wanted[index], binary, judgeUniversalMachO));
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
 * every declared `[[bin]]` as an executable Mach-O under `Contents/MacOS/`, no
 * `.map` files or `sourceMappingURL` references anywhere inside the bundle, and
 * optionally runs `codesign --verify --deep --strict`.
 *
 * @param {{ appPath: string, binaries: string[], universal?: boolean, maxUnpackedBytes?: number, expectedVersion?: string, expectedIdentifier?: string, verifySignature?: boolean, verifyCodesign?: CodesignVerifier, budget?: Budget }} input
 * @returns {{ ok: boolean, invalid: boolean, violations: string[] }}
 */
export function inspectAppBundle({
  appPath,
  binaries,
  universal = false,
  maxUnpackedBytes = MAX_UNPACKED_BYTES,
  expectedVersion,
  expectedIdentifier,
  verifySignature = false,
  verifyCodesign = verifyAppSignature,
  budget,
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
        const problem = judgeMachOFile(entry.full, entry.size, universal);
        if (problem) violations.push(`${problem}: ${binary}`);
      }
    }
    violations.push(...judgeExtractedSourceMaps(entries, root));
    if (verifySignature) {
      const sigProblem = verifyCodesign(root, { budget });
      if (sigProblem) violations.push(sigProblem);
    }
    return { ok: violations.length === 0, invalid: false, violations };
  } catch (error) {
    return { ok: false, invalid: true, violations: [`cannot be opened: ${errorMessage(error)}`] };
  }
}

/**
 * Inspects every locally built installer for one release runner before staging
 * or upload:
 * - Linux (`ubuntu-22.04`, `ubuntu-22.04-arm`): `.deb`, `.AppImage`, and `.rpm` (on stable)
 * - Windows (`windows-latest`, `windows-11-arm`): `.msi` and `-setup.exe`
 * - macOS (`macos-latest`): `Waylode.app` and the mounted `.dmg` with `codesign --verify --deep --strict`
 *
 * @param {{ platform: string, version: string, binaries: string[], paths?: unknown, appPath?: string, expectedIdentifier?: string, workDir?: string, extract?: Extractor, extractRpm?: RpmExtractor, extractAppImage?: AppImageExtractor, mountDmg?: DmgMounter, unmountDmg?: DmgUnmounter, verifyCodesign?: CodesignVerifier, maxUnpackedBytes?: number, budget?: Budget }} input
 * @returns {{ ok: boolean, invalid: boolean, violations: string[], inspected: string[] }}
 */
export function inspectLocalPlatformInstallers({
  platform,
  version,
  binaries,
  paths,
  appPath,
  expectedIdentifier = EXPECTED_BUNDLE_IDENTIFIER,
  workDir,
  extract = extractWithSevenZip,
  extractRpm = extractRpmWithCpio,
  extractAppImage = extractAppImageNative,
  mountDmg = mountDmgWithHdiutil,
  unmountDmg = unmountDmgWithHdiutil,
  verifyCodesign = verifyAppSignature,
  maxUnpackedBytes = MAX_UNPACKED_BYTES,
  budget,
}) {
  if (!Object.hasOwn(PLATFORM_INSTALLERS, platform)) throw new Error(`unknown release platform ${JSON.stringify(platform)}`);
  validateBinaries(binaries);
  if (new Set(binaries.map(msiFileId)).size !== binaries.length) throw new Error("two binaries share one MSI file id");

  const root = workDir ?? mkdtempSync(path.join(tmpdir(), "local-bundle-check-"));
  /** @type {string[]} */
  const violations = [];
  /** @type {string[]} */
  const inspected = [];
  let invalid = false;

  try {
    if (platform.startsWith("macos-")) {
      const pathList = Array.isArray(paths) ? paths.filter((entry) => typeof entry === "string" && entry !== "") : [];
      const resolvedApp = appPath ?? pathList.find((entry) => entry.replace(/\\/g, "/").endsWith(".app"));
      const expectedDmg = `Waylode_${version}_universal.dmg`;
      const resolvedDmg = pathList.find((entry) => path.basename(entry.replace(/\\/g, "/")) === expectedDmg);
      if (!resolvedApp) {
        violations.push("missing: Waylode.app was not provided for inspection");
      } else {
        const appResult = inspectAppBundle({
          appPath: resolvedApp,
          binaries,
          universal: true,
          maxUnpackedBytes,
          expectedVersion: version,
          expectedIdentifier,
          verifySignature: true,
          verifyCodesign,
          budget,
        });
        if (appResult.invalid) {
          invalid = true;
          violations.push(...appResult.violations.map((v) => `Waylode.app: ${v}`));
        } else {
          inspected.push("Waylode.app");
          violations.push(...appResult.violations.map((v) => `Waylode.app: ${v}`));
        }
      }
      if (!resolvedDmg) {
        violations.push(`missing: ${expectedDmg} was not provided for inspection`);
      } else {
        try {
          const size = statSync(resolvedDmg).size;
          if (size === 0 || size > MAX_BUNDLE_BYTES) throw new UnreadableBundle(`bundle size ${size} is outside 1..${MAX_BUNDLE_BYTES}`);
          const found = inspectDmgInstaller(resolvedDmg, {
            version,
            expectedIdentifier,
            binaries,
            workDir: root,
            mountDmg,
            unmountDmg,
            verifyCodesign,
            maxUnpackedBytes,
            budget,
          });
          inspected.push(expectedDmg);
          violations.push(...found.map((v) => `${expectedDmg}: ${v}`));
        } catch (error) {
          invalid = true;
          violations.push(`${expectedDmg}: cannot be opened: ${errorMessage(error)}`);
        }
      }
      return { ok: !invalid && violations.length === 0, invalid, violations, inspected };
    }

    const manifestCheck = inspectBundles({ platform, version, paths });
    if (!manifestCheck.ok) {
      return { ok: false, invalid: false, violations: manifestCheck.violations, inspected };
    }

    const installerRe = /\.(?:rpm|deb|AppImage|msi|exe)$/;
    /** @type {Map<string, string>} */
    const byName = new Map();
    for (const rawPath of /** @type {string[]} */ (paths)) {
      const name = path.basename(rawPath.replace(/\\/g, "/"));
      if (installerRe.test(name)) byName.set(name, rawPath);
    }

    /** @type {"x64" | "arm64"} */
    const arch = platform.endsWith("-arm") ? "arm64" : "x64";
    for (const asset of manifestCheck.expected) {
      const file = byName.get(asset);
      if (!file) { violations.push(`missing: ${asset} was not provided for inspection`); continue; }
      try {
        const size = statSync(file).size;
        if (size === 0 || size > MAX_BUNDLE_BYTES) throw new UnreadableBundle(`bundle size ${size} is outside 1..${MAX_BUNDLE_BYTES}`);
        /** @type {string[]} */
        let found;
        if (asset.endsWith(".deb")) {
          found = inspectDebInstaller(file, version, arch, binaries, maxUnpackedBytes);
        } else if (asset.endsWith(".rpm")) {
          found = inspectRpmInstaller(file, arch, binaries, root, extractRpm, maxUnpackedBytes, budget);
        } else if (asset.endsWith(".AppImage")) {
          found = inspectAppImageInstaller(file, arch, binaries, root, extractAppImage, maxUnpackedBytes, budget);
        } else if (asset.endsWith(".msi")) {
          found = inspectWindowsInstaller(file, "msi", arch, binaries, root, extract, maxUnpackedBytes, budget);
        } else if (asset.endsWith("-setup.exe")) {
          found = inspectWindowsInstaller(file, "nsis", arch, binaries, root, extract, maxUnpackedBytes, budget);
        } else {
          throw new UnreadableBundle(`unsupported installer format: ${asset}`);
        }
        inspected.push(asset);
        violations.push(...found.map((v) => `${asset}: ${v}`));
      } catch (error) {
        invalid = true;
        if (error instanceof BudgetExhausted) {
          violations.push(`bundle check budget exhausted after ${inspected.length} of ${manifestCheck.expected.length} bundles`);
          break;
        }
        violations.push(`${asset}: cannot be opened: ${errorMessage(error)}`);
      }
    }
    return { ok: !invalid && violations.length === 0, invalid, violations, inspected };
  } finally {
    if (!workDir) rmSync(root, { recursive: true, force: true });
  }
}

/** @param {string[]} argv */
function parseArgs(argv) {
  /** @type {{ tag: string | null, jsonPath: string | null, bundles: string | null, inspectLocal: string | null, platform: string | null, contents: string | null, app: string | null, universal: boolean, verifySignature: boolean, bundleArgs: string | null }} */
  const options = { tag: null, jsonPath: null, bundles: null, inspectLocal: null, platform: null, contents: null, app: null, universal: false, verifySignature: false, bundleArgs: null };
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    if (flag === "--universal") {
      options.universal = true;
      continue;
    }
    if (flag === "--verify-signature") {
      options.verifySignature = true;
      continue;
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith("--")) throw new Error(`${flag} requires a value`);
    if (flag === "--tag") options.tag = value;
    else if (flag === "--json") options.jsonPath = path.resolve(value);
    else if (flag === "--bundles") options.bundles = value;
    else if (flag === "--inspect-local") options.inspectLocal = value;
    else if (flag === "--platform") options.platform = value;
    else if (flag === "--contents") options.contents = path.resolve(value);
    else if (flag === "--app") options.app = path.resolve(value);
    else if (flag === "--bundle-args") options.bundleArgs = value;
    else throw new Error(`unknown option ${flag}`);
    index += 1;
  }
  if (options.bundleArgs !== null) {
    if (options.tag || options.jsonPath || options.bundles || options.inspectLocal || options.platform || options.contents || options.app || options.universal || options.verifySignature) {
      throw new Error("--bundle-args cannot be combined with another option");
    }
    return options;
  }
  if (options.app !== null) {
    if (options.tag || options.jsonPath || options.bundles || options.inspectLocal || options.platform || options.contents) {
      throw new Error("--app cannot be combined with --tag, --json, --bundles, --inspect-local, --platform or --contents");
    }
    return options;
  }
  if (options.universal) throw new Error("--universal requires --app");
  if (options.verifySignature) throw new Error("--verify-signature requires --app");
  if (options.contents !== null) {
    if (!options.tag) throw new Error("--contents needs --tag");
    if (options.jsonPath || options.bundles || options.inspectLocal || options.platform) throw new Error("--contents cannot be combined with --json, --bundles, --inspect-local or --platform");
    return options;
  }
  if (options.inspectLocal !== null) {
    if (!options.platform) throw new Error("--inspect-local and --platform are required together");
    if (options.tag || options.jsonPath || options.bundles) throw new Error("--inspect-local cannot be combined with --tag, --json or --bundles");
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
      { flag: "--inspect-local <json> --platform <label>", description: "instead: natively inspect every installer produced by one runner (.deb/.AppImage/.rpm on Linux, .msi/-setup.exe on Windows, Waylode.app+.dmg on macOS)" },
      { flag: "--contents <dir> --tag <tag>", description: "instead: open the macOS archive, debs, MSIs and NSIS installers in <dir> and require every src-tauri/Cargo.toml [[bin]] inside with no source maps (needs 7z; the dmg, rpm and AppImage are not opened)" },
      { flag: "--app <path> [--universal] [--verify-signature]", description: "instead: inspect a built macOS .app bundle directory on disk for every src-tauri/Cargo.toml [[bin]], no source maps, and optionally codesign --verify --deep --strict" },
      { flag: "--bundle-args <label>", description: "instead: print the extra `tauri build` arguments that release runner needs at the src-tauri/tauri.conf.json version (`--bundles deb,appimage` on beta Linux legs, `--bundles deb,appimage,rpm` on stable Linux legs; otherwise nothing)" },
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
        universal: options.universal,
        expectedVersion,
        expectedIdentifier,
        verifySignature: options.verifySignature,
      });
      for (const violation of result.violations) console.error(`FAIL: app bundle ${violation}`);
      if (result.invalid) return 2;
      if (!result.ok) return 1;
      console.log(`OK: ${path.basename(options.app)} holds every declared binary and no source maps`);
      return 0;
    }
    if (options.inspectLocal && options.platform) {
      const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
      const { version, identifier } = tauriConfMeta();
      const result = inspectLocalPlatformInstallers({
        platform: options.platform,
        version,
        binaries: declaredBinaryNames(cargo),
        paths: JSON.parse(options.inspectLocal),
        expectedIdentifier: identifier,
      });
      for (const name of result.inspected) console.log(`  inspected: ${name}`);
      for (const violation of result.violations) console.error(`FAIL: ${options.platform} installer ${violation}`);
      if (result.invalid) return 2;
      if (!result.ok) return 1;
      console.log(`OK: ${options.platform} inspected ${result.inspected.length} installer(s) with every declared binary and no source maps`);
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
